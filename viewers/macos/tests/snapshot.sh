#!/usr/bin/env bash
# Capture the native view without activation, clipboard access or saved-window changes.
set -euo pipefail
if [ "$(uname -s)" != Darwin ]; then
    echo "snapshot.sh requires macOS and a window-server session" >&2
    exit 2
fi
cd "$(dirname "$0")/../../.."
cargo build --release -p duscape-mac
if otool -L target/release/duscape-mac | grep -q '\.framework/'; then
    echo "release viewer unexpectedly links a framework before startup" >&2
    exit 1
fi
clang -Wall -Wextra -Werror -fobjc-arc -framework AppKit \
    viewers/macos/tests/snapshot-monitor.m -o target/macos-snapshot-monitor
runtime=$(mktemp -d)
trap 'rm -rf -- "$runtime"' EXIT
mkdir -p "$runtime/fixture/packages" target/macos-snapshot
python3 - "$runtime/fixture" <<'PY'
from pathlib import Path
import sys, zipfile
root = Path(sys.argv[1])
(root / 'large.bin').write_bytes(b'A' * 65536)
(root / 'small.txt').write_text('A native hidden-window rendering fixture.\n')
with zipfile.ZipFile(root / 'packages/app.zip', 'w') as archive:
    archive.writestr('inside.txt', 'archive contents')
PY
# Scripts intentionally use activation and menu equivalents; exclude any inherited script.
env -u DUSCAPE_MAC_SCRIPT -u DUSCAPE_ANIMATE \
    DUSCAPE_CACHE_DIR="$runtime/cache" \
    DUSCAPE_MAC_SNAPSHOT="$PWD/target/macos-snapshot/window.png" \
    target/macos-snapshot-monitor "$PWD/target/release/duscape-mac" "$runtime/fixture"
python3 - <<'PY'
from pathlib import Path
from struct import unpack
image = Path('target/macos-snapshot/window.png').read_bytes()
assert image[:8] == b'\x89PNG\r\n\x1a\n'
width, height = unpack('>II', image[16:24])
assert width >= 520 and height >= 340, (width, height)
assert len(image) > 10_000, 'expected a rendered view, not an empty image'
print(f'PASS: native AppKit snapshot {width}x{height}, {len(image)} bytes')
PY

# Relative output paths, including spaces, keep their filesystem meaning through NSURL.
env -u DUSCAPE_MAC_SCRIPT -u DUSCAPE_ANIMATE \
    DUSCAPE_MAC_SNAPSHOT="target/macos-snapshot/relative image.png" \
    target/macos-snapshot-monitor "$PWD/target/release/duscape-mac" "$runtime/fixture"
test -s "target/macos-snapshot/relative image.png"

expect_status() {
    local expected=$1
    shift
    local status=0
    "$@" || status=$?
    if [ "$status" != "$expected" ]; then
        echo "expected exit $expected, got $status" >&2
        return 1
    fi
}
# Hidden mode must report bad paths instead of silently succeeding or waiting in an alert.
expect_status 1 env -u DUSCAPE_MAC_SCRIPT \
    DUSCAPE_MAC_SNAPSHOT="$runtime/missing-parent/image.png" \
    target/macos-snapshot-monitor "$PWD/target/release/duscape-mac" "$runtime/fixture" \
    > target/macos-snapshot/write-error.log 2>&1
expect_status 2 env -u DUSCAPE_MAC_SCRIPT \
    DUSCAPE_MAC_SNAPSHOT="$runtime/image.png" \
    target/macos-snapshot-monitor "$PWD/target/release/duscape-mac" "$runtime/missing-folder" \
    > target/macos-snapshot/folder-error.log 2>&1
grep -q '^snapshot:' target/macos-snapshot/write-error.log
grep -q 'not a folder' target/macos-snapshot/folder-error.log
printf 'PASS: invalid snapshot output and scan roots report failure without a dialog\n'
