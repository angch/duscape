# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | 546c7f1 rebuilt from the committed tree, release profile, terminal only |
| diskus | diskus 0.9.0 |
| cold runs | yes (caches dropped before each) |
| root runs | no: sudo -n /data2/angch/project/duscape/target/audit7-fixes/round-eleven-baseline-target/release/duscape not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 860.7 ± 278.0 | 541.2 | 1298.1 | 1.16 ± 0.43 |
| `duscape sharded` | 820.8 ± 114.2 | 709.8 | 1004.3 | 1.11 ± 0.26 |
| `duscape refined` | 742.1 ± 138.4 | 578.6 | 947.9 | 1.00 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 2.315 ± 0.494 | 1.856 | 3.088 | 1.66 ± 0.36 |
| `duscape sharded` | 1.618 ± 0.236 | 1.267 | 1.837 | 1.16 ± 0.18 |
| `duscape refined` | 1.398 ± 0.075 | 1.312 | 1.496 | 1.00 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.182s of builder time
    resolve 0.045s  5.3 folders/dir  24.7 name compares/dir  357 indexes built
    place   0.107s  350 ns/entry
    sizes   0.029s  95 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.201s       306290 entries     1523273 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
