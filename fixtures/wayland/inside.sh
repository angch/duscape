#!/usr/bin/env bash
# A private compositor, input devices and clipboard; no existing desktop is contacted.
set -euo pipefail
if [ "$(uname -s)" != Linux ] || [ "$(id -u)" = 0 ]; then
    echo "Run inside.sh as an unprivileged Linux user, or use make test-wayland." >&2
    exit 2
fi
binary=$(realpath "${1:?path to duscape-linux}")
mkdir -p "${2:?artifact directory}"
out=$(cd "$2" && pwd)
runtime=$(mktemp -d)
export XDG_RUNTIME_DIR="$runtime"
export DUSCAPE_WAYLAND_FIXTURE="$runtime/fixture"
export DUSCAPE_WAYLAND_OUT="$out"
export XDG_SESSION_TYPE=wayland
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
export WLR_HEADLESS_OUTPUTS=1
unset DISPLAY WAYLAND_DISPLAY SWAYSOCK
mkdir "$DUSCAPE_WAYLAND_FIXTURE"
chmod 700 "$runtime"
compositor_pid=
client_pid=
slow_reader=
cleanup() {
    if [ -n "$client_pid" ]; then kill "$client_pid" 2>/dev/null || true; fi
    if [ -n "$slow_reader" ]; then kill "$slow_reader" 2>/dev/null || true; fi
    if [ -n "$compositor_pid" ]; then
        kill "$compositor_pid" 2>/dev/null || true
        wait "$compositor_pid" 2>/dev/null || true
    fi
    rm -rf -- "$runtime"
}
trap cleanup EXIT
cat > "$runtime/sway.conf" <<'CONF'
xwayland disable
output HEADLESS-1 mode 1280x960 scale 1
output * bg #222222 solid_color
default_border none
seat seat0 fallback true
focus_follows_mouse no
CONF
sway -c "$runtime/sway.conf" > "$out/compositor.log" 2>&1 &
compositor_pid=$!
for attempt in $(seq 1 100); do
    for socket in "$runtime"/sway-ipc.*.sock; do
        if [ -S "$socket" ]; then export SWAYSOCK="$socket"; break; fi
    done
    if [ -n "${SWAYSOCK:-}" ]; then break; fi
    sleep 0.1
done
test -n "${SWAYSOCK:-}" || { cat "$out/compositor.log" >&2; exit 1; }
for socket in "$runtime"/wayland-*; do
    if [ -S "$socket" ]; then export WAYLAND_DISPLAY="${socket##*/}"; break; fi
done
test -n "${WAYLAND_DISPLAY:-}"
swaymsg -t get_outputs > "$out/outputs-before.json"
python3 - <<'PY'
from pathlib import Path
import os
root = Path(os.environ['DUSCAPE_WAYLAND_FIXTURE'])
(root / 'large.bin').write_bytes(b'x' * 65536)
(root / 'small.txt').write_text('small\n')
for number in range(5000):
    (root / f'empty-{number:05}-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.txt').touch()
PY
cd "$DUSCAPE_WAYLAND_FIXTURE"
# Exclude wl-copy/xclip from this process so the viewer must serve the native clipboard.
DUSCAPE_FONT="$(fc-match -f '%{file}' sans)" PATH=/nonexistent WAYLAND_DEBUG=1 \
    "$binary" . > "$out/client.stdout" 2> "$out/protocol.log" &
client_pid=$!
window_found=false
for attempt in $(seq 1 100); do
    if swaymsg -t get_tree | jq -e '.. | objects | select(.app_id? == "io.github.angch.duscape")' > "$out/window.json"; then
        window_found=true
        break
    fi
    sleep 0.1
done
$window_found || { cat "$out/protocol.log" >&2; exit 1; }
sleep 0.3
kill -0 "$client_pid"
grim -o HEADLESS-1 "$out/scale-1.png"
wlrctl pointer move 10 10
sleep 0.15
wlrctl pointer move 10 10
sleep 0.15
python3 - <<'PY'
from pathlib import Path
import os
trace = Path(os.environ['DUSCAPE_WAYLAND_OUT'], 'protocol.log').read_text()
assert trace.count('.get_pointer(') >= 2, 'pointer was not rebound on reconnection'
print('PASS: virtual pointer reconnects')
PY
# A new virtual keyboard enters with its first pressed key held. Prime focus with a
# harmless Shift before commands, as a physical keyboard already present would be.
type_keys() { wtype -k Shift_L -s 150 "$@" -s 100; }
type_keys -M ctrl -k c -m ctrl
sleep 0.1
timeout 3 wl-paste --no-newline > "$out/clipboard-relative.txt"
test "$(cat "$out/clipboard-relative.txt")" = large.bin
type_keys -M ctrl -M shift -k c -m shift -m ctrl
sleep 0.1
timeout 3 wl-paste --no-newline > "$out/clipboard-absolute.txt"
test "$(cat "$out/clipboard-absolute.txt")" = "$DUSCAPE_WAYLAND_FIXTURE/large.bin"
type_keys -k Tab -k End
type_keys -M ctrl -k c -m ctrl
sleep 0.1
timeout 3 wl-paste --no-newline > "$out/clipboard-end.txt"
grep -q '^empty-' "$out/clipboard-end.txt"
type_keys -k Home
type_keys -M ctrl -k c -m ctrl
sleep 0.1
test "$(timeout 3 wl-paste --no-newline)" = large.bin
printf 'PASS: keyboard navigation and relative/absolute clipboard\n'
swaymsg output HEADLESS-1 scale 2 > "$out/set-scale-2.json"
sleep 0.5
grim -o HEADLESS-1 "$out/scale-2.png"
swaymsg -t get_outputs > "$out/outputs-after.json"
jq -e '.[] | select(.name == "HEADLESS-1") | .scale == 2' "$out/outputs-after.json"
grep -q 'set_buffer_scale(2)' "$out/protocol.log"
printf 'PASS: compositor scale changed to 2\n'
type_keys -M ctrl -k a -m ctrl
sleep 0.1
type_keys -M ctrl -k c -m ctrl
sleep 0.1
# More than a pipe buffer, with its reader stopped for four seconds. A second copy must
# finish within two seconds, demonstrating that the dispatch thread did not block writing.
timeout 8 wl-paste --no-newline | python3 -c '
import os, sys, time
from pathlib import Path
time.sleep(4)
Path(os.environ["DUSCAPE_WAYLAND_OUT"], "clipboard-slow.txt").write_bytes(sys.stdin.buffer.read())
' &
slow_reader=$!
sleep 0.2
type_keys -M ctrl -M shift -k c -m shift -m ctrl
sleep 0.1
timeout 2 wl-paste --no-newline > "$out/clipboard-while-blocked.txt"
python3 - <<'PY'
from pathlib import Path
import os
payload = Path(os.environ['DUSCAPE_WAYLAND_OUT'], 'clipboard-while-blocked.txt').read_text()
prefix = os.environ['DUSCAPE_WAYLAND_FIXTURE'] + '/'
assert len(payload) > 200_000, len(payload)
assert payload.startswith(prefix), payload[:100]
assert payload.count(prefix) == 5002
print(f'PASS: dispatched new clipboard request while slow reader blocked ({len(payload)} bytes)')
PY
wait "$slow_reader"
slow_reader=
test "$(wc -c < "$out/clipboard-slow.txt")" -gt 200000
kill -0 "$client_pid"
python3 - <<'PY'
from pathlib import Path
import os
trace = Path(os.environ['DUSCAPE_WAYLAND_OUT'], 'protocol.log').read_text()
assert trace.count('.get_keyboard(') >= 3, 'keyboard did not reconnect'
PY
printf 'PASS: client remains alive\n'
