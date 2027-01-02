#!/usr/bin/env bash
# Runs inside the disposable Fedora container; stdout is reserved for the RPM.
set -euo pipefail
exec 3>&1 >&2

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd -P)
cd "$root"
fedora=apps/desktop/packaging/fedora
rev=$(sed -nE 's/^rune = .*rev = "([0-9a-f]{40})".*/\1/p' Cargo.toml)
[[ $rev =~ ^[0-9a-f]{40}$ ]] || { echo "Could not read the Rune rev from packages/desktop/Cargo.toml." >&2; exit 2; }
: "${OPENCODE_RUNE_VERSION:?OPENCODE_RUNE_VERSION is required}"
[[ $OPENCODE_RUNE_VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+-zce\.[0-9]+$ ]] || { echo "OPENCODE_RUNE_VERSION must look like 2.5.1-zce.1." >&2; exit 2; }

# Allow a faster mirror without changing the container image's package signature checks.
repo_args=()
if [[ -n ${OPENCODE_FEDORA_MIRROR:-} ]]; then
  mirror=${OPENCODE_FEDORA_MIRROR%/}
  [[ $mirror == https://* ]] || { echo "OPENCODE_FEDORA_MIRROR must use HTTPS." >&2; exit 2; }
  repo_args=(
    --setopt=fedora.metalink= "--setopt=fedora.baseurl=$mirror/releases/45/Everything/\$basearch/os/"
    --setopt=updates.metalink= "--setopt=updates.baseurl=$mirror/updates/45/Everything/\$basearch/"
  )
fi
dnf -qy --disablerepo=fedora-cisco-openh264 --setopt=install_weak_deps=False \
  --setopt=timeout=30 --setopt=retries=2 "${repo_args[@]}" install \
  git-core gcc-c++ clang lld make cmake pkgconf-pkg-config nasm binutils xz jq curl tar gzip \
  fontconfig-devel libxkbcommon-devel wayland-devel libX11-devel libxcb-devel \
  dbus-devel systemd-devel openssl-devel alsa-lib-devel rpm-build desktop-file-utils python3-pillow

machine=$(uname -m)
case $machine in
  x86_64) arch=x64 ;;
  aarch64) arch=arm64 ;;
  *) echo "Unsupported architecture: $machine" >&2; exit 1 ;;
esac
work=$(mktemp -d)
fetch() { curl -fsSL --retry 2 --connect-timeout 15 --max-time 120 "$@"; }

toolchain=$(sed -nE 's/^channel = "([^"]+)"/\1/p' rust-toolchain.toml)
fetch "https://static.rust-lang.org/rustup/dist/$machine-unknown-linux-gnu/rustup-init" -o "$work/rustup-init"
chmod +x "$work/rustup-init"
(cd "$work"; ./rustup-init -y --no-modify-path --profile minimal --default-toolchain "$toolchain")
export PATH="$HOME/.cargo/bin:$PATH" RUSTUP_TOOLCHAIN="$toolchain"

rune=$work/rune
mkdir "$rune"
fetch "https://codeload.github.com/anomalyco/rune/tar.gz/$rev" | tar -xz --strip-components=1 -C "$rune"
# The pinned Rune revision carries the Wayland CSD frame (#7948); the RPM applies no Rune patches.
# Redirect all Rune crates and vendored patches to the same tree in this container.
# The locked versions are unchanged; only the Rune package source identifiers change.
while read -r name; do
  package=$(sed -n "/^$name = /s/.*package = \"\([^\"]*\)\".*/\1/p" Cargo.toml)
  if [ -z "$package" ]; then package=$name; fi
  case $package in
    rune-theme-opencode) path=themes/opencode ;;
    naga|wgpu|wgpu-hal) path=vendor/$package ;;
    *) path=crates/$package ;;
  esac
  test -f "$rune/$path/Cargo.toml"
  sed -i "/^$name = /s@git = \"https://github.com/anomalyco/rune\", rev = \"$rev\"@path = \"$rune/$path\"@" Cargo.toml
done < <(sed -n '/git = "https:\/\/github.com\/anomalyco\/rune"/s/ .*//p' Cargo.toml)
sed -i '/^source = "git+https:\/\/github.com\/anomalyco\/rune?/d' Cargo.lock

# Use the same published browser and office engines as the official Linux build of this source.
# Pick the first channel whose feed contains the pinned engine revision; dev and latest can diverge.
# CUSTOM_BROWSER_ENGINE_SOURCE/SHA256 override only the browser wrapper while keeping the official
# CEF and office pins from the channel feed (the custom combined archive carries the official CEF).
resolve_pins() {
  if [[ -n ${CUSTOM_BROWSER_ENGINE_SOURCE:-} ]]; then
    RESOLVE_BROWSER=false OPENCODE_CHANNEL="$1" bash ../../.github/release/engine-feed.sh --resolve-linux-pins "$arch"
  else
    OPENCODE_CHANNEL="$1" bash ../../.github/release/engine-feed.sh --resolve-linux-pins "$arch"
  fi
}
engine_channel=${OPENCODE_ENGINE_CHANNEL:-}
engine=
if [[ -n $engine_channel ]]; then
  if [[ $engine_channel != dev && $engine_channel != latest ]]; then
    echo "OPENCODE_ENGINE_CHANNEL must be dev or latest." >&2
    exit 1
  fi
  engine=$(resolve_pins "$engine_channel")
else
  for candidate in dev latest; do
    if engine=$(resolve_pins "$candidate" 2>/dev/null); then
      engine_channel=$candidate
      break
    fi
  done
fi
if [[ -z $engine_channel ]]; then
  echo "No published engine pins for the pinned engine revision on dev or latest; refusing to build an RPM with the browser disabled." >&2
  exit 1
fi
export OPENCODE_CHANNEL=$engine_channel
pin=$(sed -n 's/^browser_wrapper_sha256=//p' <<< "$engine")
if [[ -n ${CUSTOM_BROWSER_ENGINE_SOURCE:-} ]]; then
  pin=${CUSTOM_BROWSER_ENGINE_SHA256:-}
fi
cef_pin=$(sed -n 's/^browser_cef_sha256=//p' <<< "$engine")
office_pin=$(sed -n 's/^office_sha256=//p' <<< "$engine")
if [[ ! $pin =~ ^[0-9a-f]{64}$ ]]; then
  echo "No published browser engine wrapper for linux-$arch; refusing to build an RPM with the browser disabled." >&2
  exit 1
fi
if [[ ! $cef_pin =~ ^[0-9a-f]{64}$ ]]; then
  echo "No published CEF runtime for linux-$arch; refusing to build an RPM with the browser disabled." >&2
  exit 1
fi
if [[ ! $office_pin =~ ^[0-9a-f]{64}$ ]]; then
  echo "No published office engine for linux-$arch; refusing to build an RPM without Office previews." >&2
  exit 1
fi
cef=$(grep -A1 '^name = "cef-dll-sys"$' apps/browser-engine/Cargo.lock |
  sed -n 's/^version = "[^"]*+\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
revision=$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' crates/browser-pane/src/installer.rs)
export OPENCODE_BROWSER_ENGINE_TRUST="sha256:$pin"
export OPENCODE_BROWSER_CEF_TRUST="sha256:$cef_pin"
export OPENCODE_OFFICE_ENGINE_TRUST="sha256:$office_pin"
browser_source=${CUSTOM_BROWSER_ENGINE_SOURCE:-https://opencode.ai/update/api/$engine_channel/browser-engine/opencode}
export OPENCODE_BROWSER_ENGINE_SOURCE="$browser_source"
export OPENCODE_OFFICE_ENGINE_SOURCE="https://opencode.ai/update/api/$engine_channel/office-engine/opencode"
unset OPENCODE_RUNE_BUNDLE_ID OPENCODE_RUNE_WINDOW_TITLE OPENCODE_RUNE_URL_SCHEME
export OPENCODE_RUNE_BUILD_CHANNEL=stable
export OPENCODE_RUNE_APP_DIR=opencode-desktop
bash apps/desktop/scripts/set-crate-version.sh "$PWD" "$OPENCODE_RUNE_VERSION"

icon_dir=$work/icons
python3 "$fedora/render-icons.py" apps/desktop/assets/icon-prod/art-512.png "$icon_dir"

RUSTFLAGS="-C link-arg=-fuse-ld=lld" cargo build --locked -p opencode-desktop --profile release-quick
# Packaged Linux builds externalize non-English locales beside the binary; stage them into the RPM.
i18n_dir=target/release-quick/i18n
[[ -d $i18n_dir ]]
compgen -G "$i18n_dir/*.txt" >/dev/null
compgen -G "$i18n_dir/*.spans" >/dev/null
pkg_version=${OPENCODE_RUNE_VERSION/-/\~}
pkg_version=${pkg_version//-/.}
rpmbuild -bb --define "_topdir $work/rpm" --define "desktop_src $PWD" \
  --define "opencode_version $pkg_version" --define "icon_dir $icon_dir" \
  --define 'debug_package %{nil}' "$fedora/opencode.spec"

shopt -s nullglob
packages=("$work/rpm/RPMS/$machine/"*.rpm)
[[ ${#packages[@]} == 1 ]]
rpm -qp --list "${packages[0]}" | grep -Fx /usr/bin/opencode
# This local package has no signing key; still verify its header and payload digests.
rpmkeys --define '_pkgverify_level digest' --checksig "${packages[0]}"
mkdir "$work/extracted"
rpm2archive - < "${packages[0]}" | tar -xz -C "$work/extracted"
[[ $("$work/extracted/usr/bin/opencode" --version) == "opencode-rune $OPENCODE_RUNE_VERSION (stable)" ]]
if [[ -n ${OPENCODE_FEDORA_OUT:-} ]]; then
  mkdir -p "$OPENCODE_FEDORA_OUT"
  {
    echo "version=$OPENCODE_RUNE_VERSION"
    echo "rune_rev=$rev"
    echo "engine_channel=$engine_channel"
    echo "engine=$cef-$revision"
    echo "browser_wrapper_sha256=$pin"
    echo "browser_cef_sha256=$cef_pin"
    echo "office_sha256=$office_pin"
  } > "$OPENCODE_FEDORA_OUT/build-info.env"
fi
cat "${packages[0]}" >&3