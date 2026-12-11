//! Property tests (`proptest`, docs/verification.md) of the treemap: whatever the folder
//! and the area, every tile is inside the area, no two overlap, and every entry is either
//! given a tile or counted in the "small files" corner — never both, never neither.

use ::std::path::PathBuf;

use ::proptest::prelude::*;

use crate::model::{Folder, SizeKind};
use crate::tiles::{Area, Grid, TreeMap, files_in_folder};

fn folder(sizes: &[u64]) -> Folder {
    let mut folder = Folder::default();
    for (index, &size) in sizes.iter().enumerate() {
        folder.add_file(&PathBuf::from(format!("f{index}")), u128::from(size));
    }
    folder
}

fn check(sizes: &[u64], area: Area, grid: Grid) -> Result<(), TestCaseError> {
    let folder = folder(sizes);
    let files = files_in_folder(&folder, 0, SizeKind::Disk);
    let mut treemap = TreeMap::with_grid(&area, grid);
    treemap.populate_tiles(&files.iter().collect::<Vec<_>>());

    let right = u32::from(area.x) + u32::from(area.width);
    let bottom = u32::from(area.y) + u32::from(area.height);
    for tile in &treemap.tiles {
        prop_assert!(tile.width > 0 && tile.height > 0, "an empty tile: {tile:?}");
        prop_assert!(
            u32::from(tile.x) >= u32::from(area.x)
                && u32::from(tile.x) + u32::from(tile.width) <= right,
            "{tile:?} past the sides of {area:?}"
        );
        prop_assert!(
            u32::from(tile.y) >= u32::from(area.y)
                && u32::from(tile.y) + u32::from(tile.height) <= bottom,
            "{tile:?} past the top or bottom of {area:?}"
        );
    }
    for (i, a) in treemap.tiles.iter().enumerate() {
        for b in &treemap.tiles[i + 1..] {
            let apart = a.x + a.width <= b.x
                || b.x + b.width <= a.x
                || a.y + a.height <= b.y
                || b.y + b.height <= a.y;
            prop_assert!(apart, "{a:?} and {b:?} overlap");
        }
    }
    let mut accounted: Vec<usize> = treemap
        .tile_entries()
        .iter()
        .chain(&treemap.hidden)
        .copied()
        .collect();
    accounted.sort_unstable();
    prop_assert_eq!(
        accounted,
        (0..files.len()).collect::<Vec<_>>(),
        "every entry once"
    );
    prop_assert_eq!(treemap.tiles.len(), treemap.tile_entries().len());
    prop_assert!(
        treemap.hidden.is_empty()
            || treemap.unrenderable_tile_coordinates.is_some()
            || files.iter().all(|f| f.size == 0),
        "hidden entries with no corner"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// The terminal's grid: cells 2.5 times taller than wide, an 8×3 least tile.
    #[test]
    fn terminal_tiles_are_inside_apart_and_account_for_every_entry(
        sizes in prop::collection::vec(prop_oneof![Just(0u64), 1u64..1_000, 1u64..1u64 << 40], 0..40),
        x in 0u16..10, y in 0u16..10, width in 1u16..200, height in 1u16..60,
    ) {
        check(&sizes, Area { x, y, width, height }, Grid::TERMINAL)?;
    }

    /// A window's grid: square pixel cells, the least tile a few pixels either way.
    #[test]
    fn pixel_tiles_are_inside_apart_and_account_for_every_entry(
        sizes in prop::collection::vec(prop_oneof![Just(0u64), 1u64..1_000, 1u64..1u64 << 40], 0..40),
        width in 1u16..400, height in 1u16..300, min in 1u16..8,
    ) {
        check(&sizes, Area { x: 0, y: 0, width, height }, Grid::pixels(min))?;
    }
}
