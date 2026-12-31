#!/bin/sh
# Cross-version user data compatibility. Run as a regular user in a
# disposable, offline environment with the libraries required by both DEBs.
set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: $0 previous.deb current.deb" >&2
    exit 2
fi
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
dpkg-deb -x "$1" "$root/old"
dpkg-deb -x "$2" "$root/new"
cd "$root"
home="$root/临时 用户"
mkdir "$home"
quills_in_package() {
    prefix=$root/$1/usr
    shift
    env -i PATH=/usr/bin:/bin HOME="$home" LC_ALL=C.UTF-8 \
        XDG_DATA_DIRS="$prefix/share" \
        DBUS_SESSION_BUS_ADDRESS="unix:path=$root/missing" \
        IBUS_ADDRESS="unix:path=$root/missing" \
        "$prefix/bin/quills" "$@"
}

printf 'page_size = 7\n' > options.toml
quills_in_package old config options.toml
quills_in_package old dict add 离线旧词 'li xian jiu ci'
quills_in_package old dict prefer ni 泥 ni pin
quills_in_package old backup previous.db

check_package() {
    quills_in_package "$1" --version
    quills_in_package "$1" paths | grep -F "resource_dir = $root/$1/usr/share/quills"
    quills_in_package "$1" config | grep -F 'page_size = 7'
    quills_in_package "$1" dict search > entries
    grep -F '离线旧词' entries
    grep -F 'Pin(0)' entries
}

check_package new
quills_in_package new dict add 升级新词 'sheng ji xin ci'
rm -rf -- "$home/.cache/quills"
check_package old
grep -F '升级新词' entries
check_package new
grep -F '升级新词' entries
home="$root/备份还原"
mkdir "$home"
quills_in_package new restore previous.db --apply
quills_in_package new dict search > restored
grep -F '离线旧词' restored
grep -F 'Pin(0)' restored
if grep -F '升级新词' restored; then
    echo "an entry written after the backup leaked into the restore" >&2
    exit 1
fi
