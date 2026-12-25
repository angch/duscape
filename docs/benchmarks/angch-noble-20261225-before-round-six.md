# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | e25fd99, rebuilt from the committed tree, release profile |
| diskus | diskus 0.9.0 |
| cold runs | no: cannot drop caches without root |
| root runs | no: sudo -n /data2/angch/project/duscape/target/check6/baseline not allowed |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### warm: /usr

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 316.1 ± 38.6 | 268.5 | 374.3 | 1.19 ± 0.24 |
| `duscape sharded` | 265.7 ± 43.9 | 241.4 | 343.2 | 1.00 |
| `duscape refined` | 273.0 ± 18.7 | 242.2 | 288.6 | 1.03 ± 0.18 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.058s of builder time
    resolve 0.013s  5.3 folders/dir  24.7 name compares/dir  357 indexes built
    place   0.037s  120 ns/entry
    sizes   0.007s  24 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.6 link comparisons and 0.3 ancestor steps each
tree-only     0.068s       306290 entries     4487941 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```
