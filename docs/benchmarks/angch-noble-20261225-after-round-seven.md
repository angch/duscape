# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | 43a5566 with the round seven fixes, release profile, terminal only |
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
| `diskus` | 223.6 ± 8.7 | 213.2 | 233.4 | 1.10 ± 0.07 |
| `duscape sharded` | 202.9 ± 10.8 | 188.2 | 214.3 | 1.00 |
| `duscape refined` | 224.8 ± 9.9 | 213.3 | 236.6 | 1.11 ± 0.08 |

### cold: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 891.2 ± 51.9 | 826.5 | 957.1 | 1.00 |
| `duscape sharded` | 1097.3 ± 95.8 | 951.7 | 1214.5 | 1.23 ± 0.13 |
| `duscape refined` | 971.2 ± 20.7 | 942.6 | 990.4 | 1.09 ± 0.07 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.054s of builder time
    resolve 0.012s  5.3 folders/dir  24.7 name compares/dir  357 indexes built
    place   0.035s  114 ns/entry
    sizes   0.008s  25 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.064s       306290 entries     4811671 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
