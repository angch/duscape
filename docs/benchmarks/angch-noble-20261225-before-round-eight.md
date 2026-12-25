# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | 6066a98, round seven release build, terminal only |
| diskus | diskus 0.9.0 |
| cold runs | yes (caches dropped before each) |
| root runs | no: sudo -n /data2/angch/project/duscape/target/audit7-fixes/updated not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 407.2 ± 20.3 | 380.4 | 429.8 | 1.06 ± 0.14 |
| `duscape sharded` | 385.8 ± 45.5 | 346.3 | 447.9 | 1.00 |
| `duscape refined` | 421.1 ± 41.0 | 390.9 | 489.9 | 1.09 ± 0.17 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 2.048 ± 0.151 | 1.899 | 2.253 | 1.52 ± 0.18 |
| `duscape sharded` | 1.767 ± 0.128 | 1.619 | 1.932 | 1.31 ± 0.16 |
| `duscape refined` | 1.344 ± 0.126 | 1.225 | 1.552 | 1.00 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.137s of builder time
    resolve 0.027s  5.3 folders/dir  24.9 name compares/dir  357 indexes built
    place   0.098s  320 ns/entry
    sizes   0.011s  37 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.151s       306290 entries     2026321 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
