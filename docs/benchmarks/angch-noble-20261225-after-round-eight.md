# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | 6066a98 with the round eight fixes, release build, terminal only |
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
| `diskus` | 369.0 ± 40.5 | 307.7 | 407.7 | 1.19 ± 0.19 |
| `duscape sharded` | 313.8 ± 40.4 | 274.6 | 379.0 | 1.01 ± 0.18 |
| `duscape refined` | 309.8 ± 36.1 | 256.9 | 346.7 | 1.00 |

### cold: /usr

| Command | Mean [s] | Min [s] | Max [s] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 1.140 ± 0.098 | 1.076 | 1.314 | 1.03 ± 0.12 |
| `duscape sharded` | 1.103 ± 0.092 | 1.013 | 1.236 | 1.00 |
| `duscape refined` | 1.149 ± 0.065 | 1.091 | 1.241 | 1.04 ± 0.11 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.062s of builder time
    resolve 0.014s  5.3 folders/dir  24.5 name compares/dir  357 indexes built
    place   0.040s  130 ns/entry
    sizes   0.009s  28 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.7 link comparisons and 0.4 ancestor steps each
tree-only     0.073s       306290 entries     4174709 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
