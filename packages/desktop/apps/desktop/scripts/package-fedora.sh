#!/usr/bin/env bash
# Build and export one Fedora RPM without mounting the checkout into the container.
set -euo pipefail

if [[ $# != 2 || ! $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+-zce\.[0-9]+$ ]]; then
  echo "usage: package-fedora.sh VERSION OUTPUT-DIRECTORY (VERSION is X.Y.Z-zce.N)" >&2
  exit 2
fi
version=$1
mkdir -p -- "$2"
out=$(realpath -- "$2")
rpm="$out/opencode-$version-1.$(uname -m).rpm"
if [[ -e $rpm || -L $rpm ]]; then
  echo "Refusing to overwrite $rpm" >&2
  exit 1
fi
partial=$(mktemp "$out/.opencode-rpm.XXXXXXXX")
trap 'rm -f -- "$partial"' EXIT

cd -- "$(dirname -- "$0")/../../../.."
fedora=packages/desktop/apps/desktop/packaging/fedora
# Include the recipe even before it's tracked, but not unrelated untracked files.
{
  git ls-files -z -- packages/desktop .github/release
  printf '%s\0' "$fedora"/{build.sh,render-icons.py,ai.opencode.desktop.desktop,opencode-desktop.desktop,opencode.spec}
} | tar --null -T - -cf - |
  podman run --rm --init --pull=missing -i \
    -e OPENCODE_RUNE_VERSION="$version" -e OPENCODE_FEDORA_MIRROR -e OPENCODE_ENGINE_CHANNEL \
    registry.fedoraproject.org/fedora:45 \
    bash -euc 'mkdir /build; cd /build; tar -xf -; exec bash "$1/build.sh"' -- "$fedora" > "$partial"

# Publish only a finished RPM, and never clobber an existing path.
ln -T -- "$partial" "$rpm"
printf '%s\n' "$rpm"