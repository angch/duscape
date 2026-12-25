# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | retained round eight benchmark build, release profile, terminal only |
| diskus | diskus 0.9.0 |
| cold runs | yes (caches dropped before each) |
| root runs | no: sudo -n /data2/angch/project/duscape/target/audit7-fixes/round-nine-baseline not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 363.8 ± 53.0 | 290.5 | 421.0 | 1.16 ± 0.24 |
| `duscape sharded` | 313.7 ± 45.2 | 262.0 | 381.8 | 1.00 |
| `duscape refined` | 318.6 ± 22.3 | 291.4 | 353.6 | 1.02 ± 0.16 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 1.199 ± 0.071 | 1.102 | 1.263 | 1.00 |
| `duscape sharded` | 1.414 ± 0.140 | 1.301 | 1.656 | 1.18 ± 0.14 |
| `duscape refined` | 1.311 ± 0.093 | 1.197 | 1.418 | 1.09 ± 0.10 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.120s of builder time
    resolve 0.022s  5.3 folders/dir  24.4 name compares/dir  357 indexes built
    place   0.077s  251 ns/entry
    sizes   0.021s  68 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.139s       306290 entries     2211317 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
