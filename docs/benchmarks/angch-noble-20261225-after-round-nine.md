# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | f1083d1 with the round nine fixes, release profile, terminal only |
| diskus | diskus 0.9.0 |
| cold runs | yes (caches dropped before each) |
| root runs | no: sudo -n /data2/angch/project/duscape/target/x86_64-unknown-linux-gnu/release/duscape not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 447.6 ± 63.8 | 355.3 | 506.4 | 1.14 ± 0.21 |
| `duscape sharded` | 421.7 ± 46.1 | 366.5 | 487.6 | 1.08 ± 0.17 |
| `duscape refined` | 391.8 ± 43.9 | 329.0 | 436.9 | 1.00 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 1.392 ± 0.092 | 1.294 | 1.526 | 1.00 |
| `duscape sharded` | 1.534 ± 0.072 | 1.461 | 1.627 | 1.10 ± 0.09 |
| `duscape refined` | 1.801 ± 0.119 | 1.631 | 1.917 | 1.29 ± 0.12 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.234s of builder time
    resolve 0.037s  5.3 folders/dir  24.6 name compares/dir  357 indexes built
    place   0.155s  507 ns/entry
    sizes   0.041s  135 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.282s       306290 entries     1086448 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
