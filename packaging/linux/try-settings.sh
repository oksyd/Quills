#!/bin/sh
# Preview the packaged practice box without installing an IBus component.
set -eu
cd "$(dirname "$0")/../.."
version=$(awk '$1 == "Version:" { print $2 }' packaging/linux/control)
name="quills_${version}_amd64.deb"
(
    cd packaging/dist
    awk -v name="$name" '$2 == name' SHA256SUMS | sha256sum -c -
)

preview=$(mktemp -d /tmp/quills-preview.XXXXXXXX)
trap 'rm -rf -- "$preview"' EXIT
dpkg-deb -x "packaging/dist/$name" "$preview"
unset IBUS_ADDRESS IBUS_ADDRESS_FILE
export XDG_CONFIG_HOME="$preview/config" XDG_DATA_HOME="$preview/data"
export XDG_CACHE_HOME="$preview/cache" XDG_STATE_HOME="$preview/state"
export XDG_DATA_DIRS="$preview/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"

# Keep the desktop socket reachable while giving Quills a private runtime.
socket=${WAYLAND_DISPLAY:-wayland-0}
case "$socket" in
    /*) ;;
    *) if [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -S "$XDG_RUNTIME_DIR/$socket" ]; then
           export WAYLAND_DISPLAY="$XDG_RUNTIME_DIR/$socket"
       fi ;;
esac
export XDG_RUNTIME_DIR="$preview/run"
mkdir -m 700 "$XDG_RUNTIME_DIR"
dbus-run-session -- "$preview/usr/bin/quills" settings
