# angch-noble — 2026-12-25

| | |
| --- | --- |
| machine | AMD Ryzen 7 5825U with Radeon Graphics, 8 cores, 27 GiB, virtualisation: kvm |
| system | Ubuntu 24.04.5 LTS, kernel 6.8.0-137-generic |
| duscape | fifth audit fixes on `992795c`, release profile, `--no-default-features` |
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
| `diskus` | 193.5 ± 11.3 | 182.1 | 207.5 | 1.01 ± 0.07 |
| `duscape sharded` | 191.2 ± 5.9 | 186.0 | 198.6 | 1.00 |
| `duscape refined` | 195.2 ± 0.9 | 194.3 | 196.6 | 1.02 ± 0.03 |

## Build profile (tree-only, warm)

### /usr

```
  build profile: 27531 directories, 306290 entries, 0.047s of builder time
    resolve 0.011s  5.3 folders/dir  25.0 name compares/dir  357 indexes built
    place   0.029s  96 ns/entry
    sizes   0.007s  21 ns/entry over the 27523 directories with no shared blocks
    ledger  0.000s  8 directories, 43 sightings  0.6 link comparisons and 0.3 ancestor steps each
tree-only     0.055s       306290 entries     5541144 entries/s        0 unreadable    13.3 GiB (14293610496 B)  19 hard-linked
```

## Paired follow-up

The diskus control varied substantially between the two matrices. A second
comparison alternated which binary went first in each of 12 pairs on `/usr`.
These are the stage times in milliseconds reported by `--benchmark`.
Each run counted 306,290 entries and 14,293,610,496 bytes.

| Stage | Times in run order |
| --- | --- |
| Sharded | 162, 169, 172, 170, 177, 179, 189, 198, 165, 169, 164, 165 |
| Refined | 180, 184, 171, 171, 162, 184, 178, 180, 168, 170, 239, 183 |
