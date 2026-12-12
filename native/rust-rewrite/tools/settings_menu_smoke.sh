#!/usr/bin/env bash
# Verify GPUI popup layering, keyboard selection and persistence against the
# disposable server and config from ui_shot.sh. Uses the 1100x775 fixture.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
if [[ ${T3_MENU_PROBE_DIR:-} == "" ]]; then
    probe=$(mktemp -d)
    trap 'rm -rf "$probe"' EXIT
    T3_MENU_PROBE_DIR=$probe T3_NATIVE_DESKTOP_BIN="$here/tools/settings_menu_smoke.sh" \
        bash "$here/tools/ui_shot.sh" settings-general "$probe/selected.png"
    test -s "$probe/persisted"
    echo 'Settings dropdown persisted Notifications only.'
    exit
fi

# This branch runs inside the isolated display as the desktop launcher.
# exec preserves the PID ui_capture.sh uses for window lookup.
desktop=$$
(
    for _ in $(seq 1 100); do
        win=$(xdotool search --onlyvisible --pid "$desktop" 2>/dev/null | tail -1 || true)
        [[ -n $win ]] && break
        sleep 0.1
    done
    [[ -n $win ]]
    sleep 1
    xdotool mousemove --window "$win" 943 252 click 1
    sleep 0.25
    xdotool key Down Return
    for _ in $(seq 1 30); do
        if grep -q '"notificationMode": "notifications"' "$T3_NATIVE_DESKTOP_CONFIG_DIR/client-settings.json" 2>/dev/null; then
            echo ok > "$T3_MENU_PROBE_DIR/persisted"
            exit
        fi
        sleep 0.1
    done
    exit 1
) &
exec "$here/desktop/target/debug/t3-native-desktop" "$@"
