# Headless Wayland checks

`make test-wayland` builds and runs a private software-rendered Sway compositor in Docker,
including on a macOS host. It never connects to the host display or clipboard. The Rust build
and registry stay in the `duscape-wayland-target` and `duscape-wayland-registry` Docker volumes;
diagnostics go to `target/wayland-validation`. The first build downloads public dependencies.

On Linux, with the tools installed and an existing viewer binary:

```bash
sudo apt-get install sway grim wtype wlrctl wl-clipboard jq fontconfig fonts-dejavu-core
cargo build --locked -p duscape-linux --bin duscape-linux
bash fixtures/wayland/inside.sh target/debug/duscape-linux target/wayland-validation
```

Run `inside.sh` as an ordinary user. It creates its own runtime directory and 5,002-file
fixture, starts only its own compositor and client, and removes them afterward. It deliberately
removes clipboard tools from the client's PATH, so successful copies exercise the native
Wayland backend. Nothing is placed on the host clipboard or in the host Trash.

Checks:

- reconnect virtual keyboards and pointers, requiring fresh protocol objects;
- copy the selected filename and absolute path, and navigate Home/End through the list;
- change output scale from 1 to 2, capture both frames, and check scale-2 buffer requests;
- copy more than 200 KB, pause the reader for four seconds, and complete another native copy
  within two seconds while that reader remains blocked;
- confirm the client stays alive and the second copy contains all 5,002 fixture paths.

The reconnection check exposed a real failure: the viewer retained the keyboard object after
seat capability loss and never received keys from the next virtual keyboard. It now releases
keyboard/pointer objects on removal and obtains fresh ones when the capabilities return.

This passed on ARM64 Debian in Docker on macOS on 2026-12-24. The initial and scaled PNG images were
also inspected. It covers a software compositor and integer scale changes; it does not replace
checks on physical input devices, fractional scaling, GNOME, KWin or multiple seats. The CI job
uses the same script directly on Linux and uploads diagnostics on failure.
