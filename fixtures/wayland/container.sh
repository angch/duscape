#!/usr/bin/env bash
set -euo pipefail
cd /source
cargo build --locked -p duscape-linux --bin duscape-linux
# Only this fixture's artifact directory is shared with its unprivileged compositor.
chmod 777 /out
exec runuser -u tester -- bash /usr/local/bin/check-wayland /target/debug/duscape-linux /out
