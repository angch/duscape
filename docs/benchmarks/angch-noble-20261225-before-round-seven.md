# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | 43a5566 rebuilt from the committed tree, release profile, terminal only |
| diskus | diskus 0.9.0 |
| cold runs | yes (caches dropped before each) |
| root runs | no: sudo -n /data2/angch/project/duscape/target/audit7-fixes/baseline not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 241.0 ± 14.6 | 227.0 | 257.2 | 1.00 |
| `duscape sharded` | 315.5 ± 45.1 | 269.2 | 387.4 | 1.31 ± 0.20 |
| `duscape refined` | 281.0 ± 24.5 | 250.8 | 306.8 | 1.17 ± 0.12 |

### cold: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 857.4 ± 17.5 | 835.3 | 875.0 | 1.02 ± 0.03 |
| `duscape sharded` | 940.6 ± 134.4 | 848.2 | 1167.7 | 1.12 ± 0.16 |
| `duscape refined` | 841.7 ± 12.5 | 826.2 | 854.3 | 1.00 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.052s of builder time
    resolve 0.012s  5.3 folders/dir  24.7 name compares/dir  357 indexes built
    place   0.033s  107 ns/entry
    sizes   0.008s  25 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.6 link comparisons and 0.3 ancestor steps each
tree-only     0.062s       306290 entries     4937918 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
