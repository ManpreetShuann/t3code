#!/usr/bin/env bash
# Run a desktop command on a private headless X display and save a screenshot.
# Usage: bash tools/ui_capture.sh OUT.png [--wait SECONDS] [--size WxH] -- COMMAND...
# Needs Xvfb, openbox, xdotool, ImageMagick `import`/`convert` and Mesa's lavapipe Vulkan.
# Exits non-zero when the command dies before the shot, when no window appears,
# or when the shot is a single flat colour (a GPUI window that never painted).
# Never point COMMAND at real T3 data.
set -euo pipefail
out=$1; shift
wait_s=12; size=1280x800
while [[ $# -gt 0 && $1 != -- ]]; do
    case $1 in
        --wait) wait_s=$2; shift 2 ;;
        --size) size=$2; shift 2 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
done
[[ ${1:-} == -- ]] && shift
[[ $# -gt 0 ]] || { echo 'missing command after --' >&2; exit 2; }
for tool in Xvfb openbox xdotool import convert xdpyinfo xprop setsid; do
    command -v "$tool" >/dev/null || { echo "ui_capture needs $tool on PATH" >&2; exit 2; }
done

display_file=$(mktemp)
Xvfb -noreset -displayfd 3 -screen 0 "${size}x24" -nolisten tcp 3>"$display_file" >/dev/null 2>&1 &
xvfb=$!
app=
wm=
raw=
cleanup() {
    for pid in "$app" "$wm" "$xvfb"; do
        [[ -n $pid ]] || continue
        if [[ $pid == "$app" ]]; then
            kill -- "-$pid" 2>/dev/null || true
        else
            kill "$pid" 2>/dev/null || true
        fi
        wait "$pid" 2>/dev/null || true
    done
    [[ -z $raw ]] || rm -f "$raw"
    rm -f "$display_file"
}
trap cleanup EXIT
for _ in $(seq 1 50); do
    [[ -s $display_file ]] && break
    sleep 0.1
done
read -r display_number < "$display_file" || { echo 'Xvfb failed to allocate a display' >&2; exit 1; }
export DISPLAY=":$display_number"
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb never came up on $DISPLAY" >&2; exit 1; }
openbox >/dev/null &
wm=$!
# Opening the GPUI window before Openbox owns the display can leave it black.
for _ in $(seq 1 50); do
    xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id' && break
    sleep 0.1
done
xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id' || {
    echo "Openbox failed to initialize on $DISPLAY" >&2
    exit 1
}
# Mesa's software Vulkan driver. GPUI will not open a window without one.
export VK_ICD_FILENAMES="${VK_ICD_FILENAMES:-/usr/share/vulkan/icd.d/lvp_icd.json}"
export LIBGL_ALWAYS_SOFTWARE=1
setsid "$@" &
app=$!

window=
deadline=$(( $(date +%s) + wait_s ))
while [[ $(date +%s) -lt $deadline ]]; do
    if ! kill -0 "$app" 2>/dev/null; then
        status=0
        wait "$app" 2>/dev/null || status=$?
        app=
        echo "the command exited with status $status before a window appeared" >&2
        exit 1
    fi
    window=$(xdotool search --onlyvisible --pid "$app" 2>/dev/null | tail -1 || true)
    [[ -n $window ]] && break
    sleep 0.5
done
# A window the pid search misses still shows on the display; take the last one.
[[ -n $window ]] || window=$(xdotool search --onlyvisible --name '.' 2>/dev/null | tail -1 || true)
[[ -n $window ]] || { echo "no window appeared within ${wait_s}s" >&2; exit 1; }
# Let the first frame and any startup request settle.
sleep 2

raw=$(mktemp --suffix=.png)
# Cold software renderers can take several frames to paint under load.
while true; do
    import -window "$window" -silent "$raw"
    stats=$(convert "$raw" -format '%[fx:mean] %[fx:standard_deviation]' info:)
    mean=${stats% *}
    sd=${stats#* }
    if awk -v s="$sd" 'BEGIN { exit !(s >= 0.0005) }'; then
        break
    fi
    if [[ $(date +%s) -ge $deadline ]]; then
        echo "the shot is one flat colour (mean $mean); the window never painted" >&2
        exit 1
    fi
    sleep 0.5
done
# visual_parity.py requires opaque, untagged, 8-bit RGB input.
convert "$raw" -alpha off -strip -depth 8 "PNG24:$out"
echo "saved $out (window $window, mean $mean, sd $sd)"
