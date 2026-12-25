# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | cfd1e9c with the round ten fixes, release profile, terminal only |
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
| `diskus` | 586.2 ± 65.4 | 506.7 | 684.1 | 1.07 ± 0.17 |
| `duscape sharded` | 546.7 ± 61.4 | 478.7 | 647.0 | 1.00 |
| `duscape refined` | 548.5 ± 169.4 | 301.1 | 769.3 | 1.00 ± 0.33 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 2.274 ± 0.284 | 1.989 | 2.582 | 1.81 ± 0.23 |
| `duscape sharded` | 1.984 ± 0.327 | 1.435 | 2.262 | 1.58 ± 0.26 |
| `duscape refined` | 1.254 ± 0.029 | 1.218 | 1.290 | 1.00 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.136s of builder time
    resolve 0.038s  5.3 folders/dir  24.7 name compares/dir  357 indexes built
    place   0.084s  273 ns/entry
    sizes   0.014s  47 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.154s       306290 entries     1994629 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
