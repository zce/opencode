#!/usr/bin/env bash
# Runs inside the disposable Fedora container; builds the custom combined browser engine wrapper.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd -P)
cd "$root"
: "${OPENCODE_FEDORA_ENGINE_OUT:?OPENCODE_FEDORA_ENGINE_OUT is required}"

# Allow a faster mirror without changing the container image's package signature checks.
repo_args=()
if [[ -n ${OPENCODE_FEDORA_MIRROR:-} ]]; then
  mirror=${OPENCODE_FEDORA_MIRROR%/}
  [[ $mirror == https://* ]] || { echo "OPENCODE_FEDORA_MIRROR must use HTTPS." >&2; exit 2; }
  repo_args=(
    --setopt=fedora.metalink= "--setopt=fedora.baseurl=$mirror/releases/45/Everything/\$basearch/os/"
    --setopt=updates.metalink= "--setopt=updates.baseurl=$mirror/updates/45/Everything/\$basearch/os/"
  )
fi
dnf -qy --disablerepo=fedora-cisco-openh264 --setopt=install_weak_deps=False \
  --setopt=timeout=30 --setopt=retries=2 "${repo_args[@]}" install \
  curl gcc gcc-c++ clang lld make cmake pkgconf-pkg-config xz tar bzip2 jq python3 binutils zstd git-core \
  nspr nss atk at-spi2-atk cups-libs libdrm dbus-libs libxkbcommon libXcomposite libXdamage libXfixes libXrandr \
  mesa-libgbm pango cairo alsa-lib

machine=$(uname -m)
[[ $machine == x86_64 ]] || { echo "build-engine.sh supports x86_64 only (got $machine)." >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
toolchain=$(sed -nE 's/^channel = "([^"]+)"/\1/p' rust-toolchain.toml)
curl -fsSL --retry 2 --connect-timeout 15 --max-time 120 \
  "https://static.rust-lang.org/rustup/dist/$machine-unknown-linux-gnu/rustup-init" -o "$work/rustup-init"
chmod +x "$work/rustup-init"
(cd "$work"; ./rustup-init -y --no-modify-path --profile minimal --default-toolchain "$toolchain")
export PATH="$HOME/.cargo/bin:$PATH" RUSTUP_TOOLCHAIN="$toolchain"
export CARGO_TARGET_DIR=/tmp/target

out=$(cd "$OPENCODE_FEDORA_ENGINE_OUT" && pwd -P)
cd "$root/apps/browser-engine"
bash scripts/package-linux.sh --arch x64 "$out"
