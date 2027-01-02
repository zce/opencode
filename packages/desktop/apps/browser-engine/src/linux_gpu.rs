//! Windowless CEF renders on the session's GPU, through the display backend's buffer allocator.
//!
//! On Wayland the engine uses native Wayland Ozone with ANGLE GL (Ozone/Wayland does not support
//! Vulkan compositing) and disables Chromium's `WaylandFractionalScaleV1` feature: OSR views have
//! no native window, so per-window Wayland scaling would replace the embedder's
//! `device_scale_factor` from `CefRenderHandler::GetScreenInfo()` with 1.0, rendering at DIP instead
//! of device pixels. Rune handles Wayland fractional scaling for the host surface; CEF renders at
//! the screen info it supplies. Wayland defaults to BGRA dmabufs; CEF's native shared-texture
//! dmabuf path is opt-in via `OPENCODE_BROWSER_WAYLAND_SHARED_TEXTURE=1` until Linux accelerated
//! popup frames are composited. On X11, X11 Ozone keeps ANGLE Vulkan and its dmabuf / BGRA
//! `OnPaint` fallback.
//!
//! On Linux VMs, WSLg, and GPUs lacking hardware Vulkan (or software-only Vulkan ICDs such as
//! lavapipe/llvmpipe/SwiftShader), forcing `--use-angle=vulkan --disable-software-rasterizer`
//! breaks rendering completely. Before CEF starts, we probe `libvulkan.so.1` for a real hardware
//! Vulkan GPU (honoring explicit user environment overrides): systems with hardware Vulkan keep
//! ANGLE Vulkan + dmabuf, while non-Vulkan systems fall back cleanly to ANGLE OpenGL / SwiftShader
//! software rendering without `--disable-software-rasterizer`.
use std::ffi::CStr;
use std::sync::{Arc, OnceLock};

use cef::{CommandLine, ImplCommandLine};

use crate::dmabuf_frames::{Gpu, Transport};

/// The Ozone platform, chosen once before CEF starts.
#[derive(Clone, Copy, Debug)]
enum Ozone {
    X11,
    Wayland,
    /// No display answers: only the repo's headless tooling runs the engine like this (the app
    /// needs a display), and its pages paint on the CPU path.
    Headless,
}

/// Chromium's graphics/compositing backend on Linux, chosen once before CEF initializes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GpuBackend {
    /// Confirmed hardware Vulkan physical device -> ANGLE Vulkan + WebGPU/Vulkan features.
    AngleVulkan,
    /// Non-Vulkan GPU, Linux VM, or WSLg -> ANGLE OpenGL (no forced Vulkan, no disable-software-rasterizer).
    AngleGl,
    /// Settled CPU / software OSR or headless ozone -> supported CEF software compositing for
    /// DOM/Canvas2D (`--disable-gpu` + `--disable-gpu-compositing`), never forcing ANGLE/Vulkan
    /// or unsafe SwiftShader.
    SoftwareCompositing,
    /// Explicit operator override `OPENCODE_BROWSER_LINUX_GPU=swiftshader` only (never automatic).
    ExplicitSwiftShader,
}

static OZONE: OnceLock<Ozone> = OnceLock::new();
static RENDER_NODE: OnceLock<String> = OnceLock::new();
static GPU_BACKEND: OnceLock<GpuBackend> = OnceLock::new();
static LAUNCH_MODE: OnceLock<crate::startup::LaunchMode> = OnceLock::new();

const VULKAN_OVERRIDES: [&str; 5] = [
    "MESA_VK_DEVICE_SELECT",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "DRI_PRIME",
];

fn set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|s| !s.is_empty())
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn dmabuf_disabled() -> bool {
    std::env::var_os("OPENCODE_BROWSER_DISABLE_DMABUF").is_some_and(|v| v == "1")
}

/// Opt-in for native Wayland CEF shared textures. Linux `on_accelerated_paint` drops popup
/// frames today, so keep the tested BGRA dmabuf path as the Wayland default.
fn wayland_shared_texture_enabled() -> bool {
    env_truthy("OPENCODE_BROWSER_WAYLAND_SHARED_TEXTURE")
}

/// Honors explicit `OPENCODE_BROWSER_LINUX_GPU` (`vulkan`, `gl`/`opengl`, `software`/`cpu`, `swiftshader`).
fn explicit_gpu_override() -> Option<GpuBackend> {
    let raw = std::env::var("OPENCODE_BROWSER_LINUX_GPU").ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "vulkan" => Some(GpuBackend::AngleVulkan),
        "gl" | "opengl" => Some(GpuBackend::AngleGl),
        "software" | "cpu" => Some(GpuBackend::SoftwareCompositing),
        "swiftshader" => Some(GpuBackend::ExplicitSwiftShader),
        _ => None,
    }
}

fn is_wsl() -> bool {
    set("WSL_DISTRO_NAME")
        || set("WSL_INTEROP")
        || std::fs::read_to_string("/proc/version")
            .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
}

fn is_hardware_vulkan_device(device_type: i32, name: &str) -> bool {
    // VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU = 1, VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU = 2.
    // Rejects OTHER (0), VIRTUAL_GPU (3), and CPU (4: lavapipe/llvmpipe/SwiftShader).
    if device_type != 1 && device_type != 2 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !["llvmpipe", "lavapipe", "swiftshader", "softpipe", "microsoft direct3d12", "dozen"]
        .iter()
        .any(|sw| lower.contains(sw))
}

/// Probes `libvulkan.so.1` via `dlopen` for at least one real hardware Vulkan physical device.
/// Rejects missing loader/ICDs, 0 devices, CPU/software ICDs (lavapipe/llvmpipe/SwiftShader),
/// and virtual/emulated adapters cleanly without adding any link-time Vulkan dependency.
#[allow(unsafe_code)]
fn has_hardware_vulkan() -> bool {
    const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: i32 = 1;
    const VK_SUCCESS: i32 = 0;
    const VK_INCOMPLETE: i32 = 5;
    const MAX_DEVICES: u32 = 32;

    #[repr(C)]
    struct VkInstanceCreateInfo {
        s_type: i32,
        p_next: *const libc::c_void,
        flags: u32,
        p_application_info: *const libc::c_void,
        enabled_layer_count: u32,
        pp_enabled_layer_names: *const *const libc::c_char,
        enabled_extension_count: u32,
        pp_enabled_extension_names: *const *const libc::c_char,
    }

    // Exact Vulkan 1.0 `VkPhysicalDeviceProperties` prefix (offsets 0..292) followed by generous
    // 8-byte-aligned tail padding covering `VkPhysicalDeviceLimits` + `VkPhysicalDeviceSparseProperties`
    // (total 1320 bytes > 824 bytes on 64-bit Linux).
    #[repr(C, align(8))]
    struct VkPhysicalDevicePropertiesBuf {
        api_version: u32,
        driver_version: u32,
        vendor_id: u32,
        device_id: u32,
        device_type: i32,
        device_name: [libc::c_char; 256],
        pipeline_cache_uuid: [u8; 16],
        _tail: [u64; 128],
    }

    type CreateInstanceFn =
        unsafe extern "system" fn(*const VkInstanceCreateInfo, *const libc::c_void, *mut *mut libc::c_void) -> i32;
    type DestroyInstanceFn = unsafe extern "system" fn(*mut libc::c_void, *const libc::c_void);
    type EnumPhysDevicesFn =
        unsafe extern "system" fn(*mut libc::c_void, *mut u32, *mut *mut libc::c_void) -> i32;
    type GetPhysPropsFn = unsafe extern "system" fn(*mut libc::c_void, *mut VkPhysicalDevicePropertiesBuf);

    struct InstanceGuard {
        instance: *mut libc::c_void,
        destroy: DestroyInstanceFn,
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if !self.instance.is_null() {
                // SAFETY: `self.instance` was created by `vkCreateInstance` from the still-loaded
                // `libvulkan.so.1` and has not been destroyed yet.
                unsafe { (self.destroy)(self.instance, std::ptr::null()) };
            }
        }
    }

    // SAFETY: dlopen/dlsym of `libvulkan.so.1`'s stable Vulkan 1.0 C ABI; the library stays open
    // (Vulkan ICDs register process-lifetime state), and the created `VkInstance` is always
    // destroyed by `InstanceGuard` before returning.
    unsafe {
        let lib = libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return false;
        }
        let (create_p, destroy_p, enum_p, props_p) = (
            libc::dlsym(lib, c"vkCreateInstance".as_ptr()),
            libc::dlsym(lib, c"vkDestroyInstance".as_ptr()),
            libc::dlsym(lib, c"vkEnumeratePhysicalDevices".as_ptr()),
            libc::dlsym(lib, c"vkGetPhysicalDeviceProperties".as_ptr()),
        );
        if create_p.is_null() || destroy_p.is_null() || enum_p.is_null() || props_p.is_null() {
            return false;
        }
        let create_instance: CreateInstanceFn = std::mem::transmute(create_p);
        let destroy_instance: DestroyInstanceFn = std::mem::transmute(destroy_p);
        let enum_devices: EnumPhysDevicesFn = std::mem::transmute(enum_p);
        let get_props: GetPhysPropsFn = std::mem::transmute(props_p);

        let info = VkInstanceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            p_application_info: std::ptr::null(),
            enabled_layer_count: 0,
            pp_enabled_layer_names: std::ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: std::ptr::null(),
        };
        let mut instance: *mut libc::c_void = std::ptr::null_mut();
        if create_instance(&info, std::ptr::null(), &mut instance) != VK_SUCCESS || instance.is_null() {
            return false;
        }
        let _guard = InstanceGuard { instance, destroy: destroy_instance };

        let mut count = 0u32;
        if enum_devices(instance, &mut count, std::ptr::null_mut()) != VK_SUCCESS || count == 0 {
            return false;
        }
        let mut count = count.min(MAX_DEVICES);
        let mut devices = vec![std::ptr::null_mut(); count as usize];
        let res = enum_devices(instance, &mut count, devices.as_mut_ptr());
        if res != VK_SUCCESS && res != VK_INCOMPLETE {
            return false;
        }
        for &dev in &devices[..(count as usize).min(devices.len())] {
            if dev.is_null() {
                continue;
            }
            let mut props: VkPhysicalDevicePropertiesBuf = std::mem::zeroed();
            get_props(dev, &mut props);
            let name_bytes: &[u8] =
                std::slice::from_raw_parts(props.device_name.as_ptr().cast::<u8>(), props.device_name.len());
            let name = CStr::from_bytes_until_nul(name_bytes)
                .ok()
                .and_then(|s| s.to_str().ok())
                .unwrap_or("");
            if is_hardware_vulkan_device(props.device_type, name) {
                return true;
            }
        }
        false
    }
}

fn detect_gpu_backend() -> GpuBackend {
    // Host-negotiated `--cpu-frames` / settled software launch mode always takes precedence over
    // ambient GPU environment overrides so ANGLE/Vulkan is never forced on CPU sessions.
    if LAUNCH_MODE.get().is_some_and(|m| m.is_software()) {
        return GpuBackend::SoftwareCompositing;
    }
    if let Some(forced) = explicit_gpu_override() {
        if matches!(ozone(), Ozone::Wayland) && forced == GpuBackend::AngleVulkan {
            eprintln!("browser engine: ANGLE Vulkan is not supported on Ozone/Wayland; using ANGLE GL");
            return GpuBackend::AngleGl;
        }
        return forced;
    }
    if matches!(ozone(), Ozone::Headless) || env_truthy("LIBGL_ALWAYS_SOFTWARE") {
        return GpuBackend::SoftwareCompositing;
    }
    // Ozone/Wayland rejects ANGLE Vulkan compositing; use ANGLE GL for the Wayland path.
    if matches!(ozone(), Ozone::Wayland) {
        return GpuBackend::AngleGl;
    }
    if env_truthy("OPENCODE_BROWSER_DISABLE_VULKAN") {
        return GpuBackend::AngleGl;
    }
    let has_vk_override = VULKAN_OVERRIDES[..4].iter().any(|name| set(name));
    if is_wsl() && !has_vk_override {
        return GpuBackend::AngleGl;
    }
    if has_hardware_vulkan() {
        GpuBackend::AngleVulkan
    } else {
        GpuBackend::AngleGl
    }
}

fn gpu_backend() -> GpuBackend {
    *GPU_BACKEND.get_or_init(detect_gpu_backend)
}

/// Reads PCI `(vendor, device)` IDs for a DRM render node (`/dev/dri/renderD128`) from sysfs.
fn render_node_pci_ids(node: &str) -> Option<(u32, u32)> {
    let name = std::path::Path::new(node).file_name()?.to_str()?;
    if !name.starts_with("renderD") || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let read_hex = |attr: &str| -> Option<u32> {
        let raw = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/{attr}")).ok()?;
        let trimmed = raw.trim();
        let hex = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
        u32::from_str_radix(hex, 16).ok()
    };
    Some((read_hex("vendor")?, read_hex("device")?))
}

/// Pins Mesa's Vulkan device-selection layer to the PCI device backing `node` so Chromium's
/// ANGLE Vulkan subprocess uses the same GPU as Rune and `dmabuf_frames` on hybrid-GPU laptops
/// (unless the user explicitly configured a Vulkan/DRI device override or disabled Vulkan).
///
/// Must be called while the process is still single-threaded, before spawning worker or CEF threads.
#[allow(unsafe_code)]
pub fn pin_vulkan_device(node: &str) {
    let forced = explicit_gpu_override();
    if LAUNCH_MODE.get().is_some_and(|m| m.is_software())
        || matches!(ozone(), Ozone::Wayland)
        || matches!(forced, Some(GpuBackend::AngleGl | GpuBackend::SoftwareCompositing | GpuBackend::ExplicitSwiftShader))
        || env_truthy("LIBGL_ALWAYS_SOFTWARE")
        || env_truthy("OPENCODE_BROWSER_DISABLE_VULKAN")
        || (forced != Some(GpuBackend::AngleVulkan) && is_wsl())
    {
        return;
    }
    if VULKAN_OVERRIDES.iter().any(|name| set(name)) {
        return;
    }
    let Some((vendor, device)) = render_node_pci_ids(node) else {
        return;
    };
    let select = format!("{vendor:04x}:{device:04x}!");
    // SAFETY: called single-threaded in `run_browser` before any worker or CEF thread is spawned.
    unsafe {
        std::env::set_var("MESA_VK_DEVICE_SELECT", &select);
    }
    if std::env::var_os("OPENCODE_BROWSER_ENGINE_TRACE").is_some_and(|v| !v.is_empty() && v != "0") {
        eprintln!("browser engine: pinning Chromium Vulkan to {node} (MESA_VK_DEVICE_SELECT={select})");
    }
}

/// Whether the X server `DISPLAY` names accepts a connection (libxcb, loaded only to ask).
#[allow(unsafe_code)]
fn x_answers() -> bool {
    if !set("DISPLAY") {
        return false;
    }
    // SAFETY: dlopen/dlsym of libxcb's stable C API; the connection is closed before returning
    // and the library stays loaded (xcb keeps per-process state).
    unsafe {
        let lib = libc::dlopen(c"libxcb.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return false;
        }
        let (connect, has_error, disconnect) = (
            libc::dlsym(lib, c"xcb_connect".as_ptr()),
            libc::dlsym(lib, c"xcb_connection_has_error".as_ptr()),
            libc::dlsym(lib, c"xcb_disconnect".as_ptr()),
        );
        if connect.is_null() || has_error.is_null() || disconnect.is_null() {
            return false;
        }
        let connect: unsafe extern "C" fn(*const libc::c_char, *mut i32) -> *mut libc::c_void = std::mem::transmute(connect);
        let has_error: unsafe extern "C" fn(*mut libc::c_void) -> i32 = std::mem::transmute(has_error);
        let disconnect: unsafe extern "C" fn(*mut libc::c_void) = std::mem::transmute(disconnect);
        let connection = connect(std::ptr::null(), std::ptr::null_mut());
        let ok = !connection.is_null() && has_error(connection) == 0;
        if !connection.is_null() {
            disconnect(connection);
        }
        ok
    }
}

fn backend_hint_is(backend: &str) -> bool {
    ["RUNE_UNIX_BACKEND", "WINIT_UNIX_BACKEND"].iter().find_map(|name| {
        std::env::var_os(name).filter(|value| !value.is_empty())
    }).is_some_and(|value| value.to_string_lossy().trim().eq_ignore_ascii_case(backend))
}

/// Actually connects to the Wayland socket (or checks the launcher-passed socket fd), matching
/// `x_answers()` so a stale `WAYLAND_DISPLAY` cannot hide a working X11 server.
fn wayland_answers() -> bool {
    if let Some(fd) = std::env::var_os("WAYLAND_SOCKET").filter(|value| !value.is_empty()) {
        return fd.to_string_lossy().trim().parse::<i32>().ok().is_some_and(|fd| {
            fd >= 0 && std::path::Path::new(&format!("/proc/self/fd/{fd}")).exists()
        });
    }
    let Some(display) = std::env::var_os("WAYLAND_DISPLAY").filter(|value| !value.is_empty()) else {
        return false;
    };
    let display = std::path::PathBuf::from(display);
    let path = if display.is_absolute() {
        display
    } else {
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) else {
            return false;
        };
        std::path::PathBuf::from(runtime).join(display)
    };
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Chooses the platform; returns the render node for linear dmabuf transport whenever the app
/// imports dmabufs (`--dmabuf-device`), negotiated software OSR is inactive, and a display backend
/// (X11 or Wayland) answers.
pub fn plan(node: Option<String>, launch_mode: crate::startup::LaunchMode) -> Option<String> {
    let _ = LAUNCH_MODE.set(launch_mode);
    let forced = std::env::var("OPENCODE_BROWSER_OZONE_PLATFORM").ok();
    let x = x_answers();
    let wayland = wayland_answers();
    let backend_x11 = backend_hint_is("x11");
    let backend_wayland = backend_hint_is("wayland");
    let forced_vulkan = explicit_gpu_override() == Some(GpuBackend::AngleVulkan);
    let prefer_wayland = wayland && !backend_x11 && (backend_wayland || !forced_vulkan || !x);
    let ozone = match forced.as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("wayland") && wayland => Ozone::Wayland,
        Some(v) if v.eq_ignore_ascii_case("x11") && x => Ozone::X11,
        _ if backend_x11 && x => Ozone::X11,
        _ if backend_wayland && wayland => Ozone::Wayland,
        _ if prefer_wayland => Ozone::Wayland,
        _ if x => Ozone::X11,
        _ if wayland => Ozone::Wayland,
        _ => {
            eprintln!(
                "browser engine: no display answers (WAYLAND_DISPLAY unset, DISPLAY {}); headless ozone",
                if set("DISPLAY") { "doesn't answer" } else { "unset" }
            );
            Ozone::Headless
        }
    };
    let _ = OZONE.set(ozone);
    if launch_mode.is_software()
        || dmabuf_disabled()
        || matches!(explicit_gpu_override(), Some(GpuBackend::SoftwareCompositing | GpuBackend::ExplicitSwiftShader))
        || env_truthy("LIBGL_ALWAYS_SOFTWARE")
    {
        return None;
    }
    let chosen = node.filter(|_| matches!(ozone, Ozone::X11 | Ozone::Wayland));
    if let Some(ref render_node) = chosen {
        drop(RENDER_NODE.set(render_node.clone()));
    }
    chosen
}

fn ozone() -> Ozone {
    OZONE.get().copied().unwrap_or(Ozone::Headless)
}

/// Whether CEF is configured with native Wayland Ozone.
pub fn is_wayland() -> bool {
    matches!(ozone(), Ozone::Wayland)
}

/// Whether the host app runs on Wayland and CEF's native clipboard cannot reach the Wayland
/// host clipboard (X11 Ozone under XWayland, or native Wayland Ozone OSR clipboard limitations),
/// matching `browser_pane::client::host_is_wayland()` (#1308, #2711).
pub fn uses_host_clipboard() -> bool {
    if !matches!(ozone(), Ozone::X11 | Ozone::Wayland) {
        return false;
    }
    if backend_hint_is("x11") {
        return false;
    }
    set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET")
}

/// The transport the engine starts with, from its EGL context's start.
pub fn transport(gpu: Option<Result<Arc<Gpu>, String>>) -> Transport {
    let ozone = ozone();
    let backend = gpu_backend();
    let fps = crate::input_fps::default_fps();
    if backend == GpuBackend::SoftwareCompositing {
        eprintln!("browser engine: ozone={ozone:?} gpu={backend:?} transport=bgra fps={fps}");
        return Transport::Bgra;
    }
    match (ozone, backend, gpu) {
        (Ozone::X11, GpuBackend::AngleVulkan, Some(Ok(gpu))) => {
            eprintln!("browser engine: ozone={ozone:?} gpu={backend:?} transport=dmabuf fps={fps} ({})", gpu.node);
            Transport::Dmabuf(gpu)
        }
        (Ozone::Wayland, GpuBackend::AngleGl, Some(Ok(gpu))) if wayland_shared_texture_enabled() => {
            eprintln!("browser engine: ozone={ozone:?} gpu={backend:?} transport=dmabuf fps={fps} ({})", gpu.node);
            Transport::Dmabuf(gpu)
        }
        (Ozone::X11 | Ozone::Wayland, _, Some(Ok(gpu))) => {
            eprintln!("browser engine: ozone={ozone:?} gpu={backend:?} transport=bgra-dmabuf fps={fps} ({})", gpu.node);
            Transport::BgraDmabuf(gpu)
        }
        (_, _, Some(Err(reason))) => {
            eprintln!("browser engine: ozone={ozone:?} gpu={backend:?} transport=bgra fps={fps} ({reason})");
            Transport::Bgra
        }
        (_, _, None) | (Ozone::Headless, _, Some(Ok(_))) => {
            eprintln!("browser engine: ozone={ozone:?} gpu={backend:?} transport=bgra fps={fps}");
            Transport::Bgra
        }
    }
}

pub fn configure(cmd: &mut CommandLine, software_compositing: bool) {
    let platform = match ozone() {
        Ozone::X11 => "x11",
        Ozone::Wayland => "wayland",
        Ozone::Headless => "headless",
    };
    cmd.append_switch_with_value(Some(&"ozone-platform".into()), Some(&platform.into()));
    let value = |key: &str, val: &str| cmd.append_switch_with_value(Some(&key.into()), Some(&val.into()));
    let backend = if software_compositing {
        GpuBackend::SoftwareCompositing
    } else {
        gpu_backend()
    };
    match backend {
        GpuBackend::AngleVulkan => {
            if let Some(node) = RENDER_NODE.get() {
                value("render-node-override", node);
            }
            value("use-gl", "angle");
            value("use-angle", "vulkan");
            // ANGLE and the compositor share one Vulkan device: with two, X11's WebGL canvases reached
            // the frame black (WebGPU's were fine); without Vulkan, WebGPU has no adapter.
            value("enable-features", "Vulkan,WebGPUService,VulkanFromANGLE,DefaultANGLEVulkan");
            cmd.append_switch(Some(&"disable-software-rasterizer".into()));
        }
        GpuBackend::AngleGl => {
            if let Some(node) = RENDER_NODE.get() {
                value("render-node-override", node);
            }
            value("use-gl", "angle");
            value("use-angle", "gl");
        }
        GpuBackend::SoftwareCompositing => {
            // Supported CEF software compositing for DOM/Canvas2D: no forced ANGLE/Vulkan,
            // no `--disable-software-rasterizer`, no unsafe SwiftShader/WebGL, sandbox intact.
            cmd.append_switch(Some(&"disable-gpu".into()));
            cmd.append_switch(Some(&"disable-gpu-compositing".into()));
        }
        GpuBackend::ExplicitSwiftShader => {
            value("use-gl", "angle");
            value("use-angle", "swiftshader");
        }
    }
}
