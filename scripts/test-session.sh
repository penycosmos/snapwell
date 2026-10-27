#!/bin/sh
# A private bus and XDG profile keep test settings out of the user's desktop.
set -eu
snapwell_source_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ "$#" -eq 0 ]; then
    printf '%s\n' "Usage: sh scripts/test-session.sh COMMAND [ARGUMENT...]" >&2
    exit 2
fi
for snapwell_command in gnome-shell gsettings gdbus glib-compile-schemas dbus-run-session fusermount3 mountpoint; do
    command -v "$snapwell_command" >/dev/null
done
snapwell_test_root=$(mktemp -d "${TMPDIR:-/tmp}/snapwell-session.XXXXXXXX")
snapwell_cleanup_profile() {
    for snapwell_mount in "$snapwell_test_root/runtime/doc" "$snapwell_test_root/runtime/gvfs"; do
        if mountpoint -q "$snapwell_mount"; then
            fusermount3 -uz "$snapwell_mount" 2>/dev/null || true
        fi
    done
    rm -rf -- "$snapwell_test_root"
}
trap snapwell_cleanup_profile EXIT HUP INT TERM
export XDG_CONFIG_HOME="$snapwell_test_root/config"
export XDG_DATA_HOME="$snapwell_test_root/data"
export XDG_STATE_HOME="$snapwell_test_root/state"
export XDG_CACHE_HOME="$snapwell_test_root/cache"
export XDG_RUNTIME_DIR="$snapwell_test_root/runtime"
export GSETTINGS_SCHEMA_DIR="$XDG_DATA_HOME/glib-2.0/schemas"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR" "$GSETTINGS_SCHEMA_DIR" "$XDG_DATA_HOME/gnome-shell/extensions"
chmod 700 "$snapwell_test_root" "$XDG_RUNTIME_DIR"
cp -R "$snapwell_source_root/extension" "$XDG_DATA_HOME/gnome-shell/extensions/snapwell@snapwell.local"
cp "$snapwell_source_root/extension/schemas/org.snapwell.Snapwell.gschema.xml" "$GSETTINGS_SCHEMA_DIR/"
glib-compile-schemas --strict "$GSETTINGS_SCHEMA_DIR"
glib-compile-schemas --strict "$XDG_DATA_HOME/gnome-shell/extensions/snapwell@snapwell.local/schemas"
export WAYLAND_DISPLAY=snapwell-test
export GDK_BACKEND=wayland
export LIBGL_ALWAYS_SOFTWARE=1
export SNAPWELL_TEST_SESSION=1
dbus-run-session -- sh -s -- "$snapwell_source_root" "$@" <<'SH'
set -eu
snapwell_source_root=$1
shift
gsettings set org.gnome.shell enabled-extensions "['snapwell@snapwell.local']"
gnome-shell --headless --wayland --no-x11 --wayland-display "$WAYLAND_DISPLAY" \
    --virtual-monitor 1280x720@60 --virtual-monitor 1920x1080@60 \
    >"$XDG_CACHE_HOME/gnome-shell.log" 2>&1 &
snapwell_shell_pid=$!
snapwell_cleanup() {
    kill "$snapwell_shell_pid" 2>/dev/null || true
    wait "$snapwell_shell_pid" 2>/dev/null || true
}
trap snapwell_cleanup EXIT HUP INT TERM
if ! gdbus wait --session --timeout=40 org.snapwell.Shell; then
    tail -n 100 "$XDG_CACHE_HOME/gnome-shell.log" >&2
    exit 1
fi
if [ ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]; then
    printf '%s\n' "Private compositor did not create its Wayland socket" >&2
    exit 1
fi
cd "$snapwell_source_root"
snapwell_status=0
"$@" || snapwell_status=$?
if [ "$snapwell_status" -ne 0 ]; then
    tail -n 100 "$XDG_CACHE_HOME/gnome-shell.log" >&2
fi
exit "$snapwell_status"
SH
