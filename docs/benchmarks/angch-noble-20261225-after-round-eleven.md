# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | 546c7f1 with the round eleven fixes, release profile, terminal only |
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
| `diskus` | 496.0 ± 68.3 | 378.1 | 547.5 | 1.22 ± 0.20 |
| `duscape sharded` | 465.7 ± 62.5 | 377.2 | 514.9 | 1.15 ± 0.19 |
| `duscape refined` | 405.6 ± 37.3 | 339.6 | 431.8 | 1.00 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 1.256 ± 0.144 | 1.131 | 1.486 | 1.00 |
| `duscape sharded` | 1.764 ± 0.311 | 1.221 | 1.953 | 1.40 ± 0.30 |
| `duscape refined` | 1.911 ± 0.113 | 1.751 | 2.049 | 1.52 ± 0.20 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.208s of builder time
    resolve 0.048s  5.3 folders/dir  24.6 name compares/dir  357 indexes built
    place   0.123s  402 ns/entry
    sizes   0.036s  118 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.252s       306290 entries     1215503 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
