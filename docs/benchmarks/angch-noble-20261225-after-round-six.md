# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | e25fd99 with the round six fixes, release profile |
| diskus | diskus 0.9.0 |
| cold runs | no: cannot drop caches without root |
| root runs | no: sudo -n /data2/angch/project/duscape/target/release/duscape not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 298.5 ± 49.7 | 235.0 | 356.0 | 1.20 ± 0.21 |
| `duscape sharded` | 247.9 ± 14.0 | 236.1 | 266.5 | 1.00 |
| `duscape refined` | 258.4 ± 20.4 | 233.1 | 282.3 | 1.04 ± 0.10 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.057s of builder time
    resolve 0.013s  5.3 folders/dir  24.9 name compares/dir  357 indexes built
    place   0.036s  118 ns/entry
    sizes   0.008s  25 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.6 link comparisons and 0.3 ancestor steps each
tree-only     0.067s       306290 entries     4568698 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
