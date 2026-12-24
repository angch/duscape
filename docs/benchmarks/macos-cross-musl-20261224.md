# Linux static releases cross-built on macOS

Validated commit `84601e2` on 2026-12-24 using the existing `make static` and
`make static-aarch64` recipes. No source or build-recipe changes were needed.

## Build and execution

- Host: Apple Silicon macOS; rustc 1.100.1, cargo-zigbuild 0.23.4, Zig 0.17.1.
  CI pins Zig 0.13.0; this check used the installed compiler, not that exact CI version.
- Both release builds include jemalloc through the existing musl global allocator.
  The ARM64 recipe sets `JEMALLOC_SYS_WITH_LG_PAGE=16`.
- x86_64 output: 4,019,552 bytes; ARM64 output: 3,443,856 bytes.
- `file` identified both as stripped, statically linked ELF executables. `readelf -l`
  contained no `INTERP`, and `readelf -d` contained no `NEEDED` entries.
- Both binaries ran and reported version `0.3.0-rc.8` in a local Docker Linux VM
  (Docker 29.10.1, aarch64, 4 KiB pages). ARM64 ran natively; x86_64 used binary emulation.

This completes the build and execution check that failed with jemalloc's C compiler in
the earlier Linux container. The Makefile's macOS cross-build succeeds.

## Warm scan benchmark

A disposable tmpfs fixture contained 40,000 files in 1,010 directories. Each file held
4,096 bytes. An independent sum of `st_blocks * 512` over files gave 163,840,000 bytes.
Every invocation returned that exact total, 41,010 entries and zero unreadable entries.

Command, once to warm up and five more times per binary:

```bash
duscape --benchmark --no-device-read --threads 4 --bench-stage sharded FIXTURE
```

| Binary | Five runs (seconds, as printed by the benchmark) | Median |
|--------|------------------------------------------------|--------|
| ARM64 musl/jemalloc, native | 0.008, 0.009, 0.009, 0.007, 0.008 | 0.008 s |
| x86_64 musl/jemalloc, emulated | 0.090, 0.071, 0.068, 0.067, 0.069 | 0.069 s |

These are execution checks and warm synthetic measurements, not disk-throughput or native
x86_64 performance claims. No comparison against the pre-audit musl build was made. Native
x86_64 timing, 16/64 KiB ARM64 kernels and the exact pinned CI compiler remain untested here.

## Reproduce

From macOS with Zig, cargo-zigbuild and the Rust musl targets installed:

```bash
make static
make static-aarch64
```

In a Linux environment, create the fixture using Python, then run each binary as above:

```python
from pathlib import Path

root = Path("FIXTURE")  # Use a new disposable directory.
for folder in range(1000):
    directory = root / str(folder // 100) / str(folder)
    directory.mkdir(parents=True, exist_ok=True)
    for number in range(40):
        (directory / f"file-{number}.dat").write_bytes(bytes([number]) * 4096)
print(sum(p.stat().st_blocks * 512 for p in root.rglob("*") if p.is_file()))
```

Use a Linux filesystem inside the VM for the fixture; a macOS bind mount measures the
file-sharing layer as well. The check used tmpfs and discarded the container afterward.
