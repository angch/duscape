# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | cfd1e9c rebuilt from the committed tree, release profile, terminal only |
| diskus | diskus 0.9.0 |
| cold runs | yes (caches dropped before each) |
| root runs | no: sudo -n /data2/angch/project/duscape/target/audit7-fixes/round-ten-baseline-target/release/duscape not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 521.1 ± 84.0 | 400.3 | 629.1 | 1.00 |
| `duscape sharded` | 675.4 ± 49.4 | 609.4 | 737.0 | 1.30 ± 0.23 |
| `duscape refined` | 762.5 ± 110.6 | 645.3 | 927.9 | 1.46 ± 0.32 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 1.957 ± 0.262 | 1.630 | 2.227 | 1.32 ± 0.20 |
| `duscape sharded` | 1.480 ± 0.104 | 1.333 | 1.584 | 1.00 |
| `duscape refined` | 1.533 ± 0.119 | 1.376 | 1.704 | 1.04 ± 0.11 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.132s of builder time
    resolve 0.027s  5.3 folders/dir  24.7 name compares/dir  357 indexes built
    place   0.086s  281 ns/entry
    sizes   0.019s  64 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.156s       306290 entries     1960521 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
