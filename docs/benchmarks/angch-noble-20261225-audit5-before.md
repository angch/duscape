# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | clean export of `992795c`, release profile, `--no-default-features` |
| diskus | diskus 0.9.0 |
| cold runs | omitted for this warm comparison |
| root runs | omitted for this warm comparison |
| runs per cell | 5 |

## Trees

| tree | filesystem | device | disk | entries | size |
| --- | --- | --- | --- | --- | --- |
| `/usr` | ext4 | /dev/sda3 | /dev/sda (QEMU HARDDISK) SSD | 306290, 19 hard-linked | 13.3 GiB |

## Timings

### Warm scans of `/usr`

| Command | Mean [ms] | Min [ms] | Max [ms] | Relative |
|:---|---:|---:|---:|---:|
| `diskus` | 402.2 ± 44.3 | 345.1 | 437.0 | 1.96 ± 0.22 |
| `duscape sharded` | 260.1 ± 57.0 | 224.8 | 359.8 | 1.27 ± 0.28 |
| `duscape refined` | 205.2 ± 6.0 | 196.3 | 212.2 | 1.00 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.045s of builder time
    resolve 0.011s  5.3 folders/dir  24.9 name compares/dir  357 indexes built
    place   0.028s  91 ns/entry
    sizes   0.006s  21 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.6 link comparisons and 0.3 ancestor steps each
tree-only     0.053s       306290 entries     5746480 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```

## Paired follow-up

The diskus control varied substantially between the two matrices. A second
comparison alternated which binary went first in each of 12 pairs on `/usr`.
These are the stage times in milliseconds reported by `--benchmark`.
Each run counted 306,290 entries and 14,293,610,496 bytes.

| Stage | Times in run order |
| --- | --- |
| Sharded | 166, 168, 175, 178, 175, 175, 173, 187, 174, 176, 183, 166 |
| Refined | 171, 177, 177, 174, 171, 179, 167, 168, 174, 184, 234, 206 |
