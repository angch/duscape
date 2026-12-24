//! Property tests (`proptest`, docs/verification.md) of the treemap: whatever the folder
//! and the area, every tile is inside the area, no two overlap, and every entry is either
//! given a tile or counted in the "small files" corner — never both, never neither.

use ::std::path::PathBuf;

use ::proptest::prelude::*;

use crate::model::{Folder, SizeKind};
use crate::tiles::{
    Area, Board, Direction, FileMetadata, Grid, Plan, RectFloat, TreeMap, files_in_folder,
};

fn folder(sizes: &[u64]) -> Folder {
    let mut folder = Folder::default();
    for (index, &size) in sizes.iter().enumerate() {
        folder.add_file(&PathBuf::from(format!("f{index}")), u128::from(size));
    }
    folder
}

fn check(sizes: &[u64], area: Area, grid: Grid) -> Result<(), TestCaseError> {
    let folder = folder(sizes);
    let files = files_in_folder(&folder, SizeKind::Disk);
    let mut treemap = TreeMap::with_grid(&area, grid);
    treemap.populate_tiles(&files.iter().collect::<Vec<_>>());
    check_treemap(&treemap, &files, area)
}

fn check_treemap(
    treemap: &TreeMap,
    files: &[FileMetadata],
    area: Area,
) -> Result<(), TestCaseError> {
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

    /// A steady layout is a layout: whatever became of the sizes, the entries and the area since
    /// the plan it keeps was cut (a scan's outline, a delete, the free space's strip moving),
    /// and however many times over, its tiles are inside, apart and account for every entry as
    /// a fresh one's do. Nor does it lose an entry's name for another's.
    #[test]
    fn a_steady_layout_is_inside_apart_and_accounts_for_every_entry(
        rounds in prop::collection::vec(
            (
                prop::collection::vec(
                    prop_oneof![Just(None), Just(Some(0u64)), (1u64..1_000).prop_map(Some), (1u64..1 << 40).prop_map(Some)],
                    0..30,
                ),
                0u16..40,
            ),
            1..5,
        ),
        width in 60u16..400, height in 60u16..300, min in 1u16..8, terminal in any::<bool>(),
    ) {
        let grid = if terminal { Grid::TERMINAL } else { Grid::pixels(min) };
        let mut plan: Option<Plan> = None;
        for (sizes, strip) in &rounds {
            let area = Area { x: 0, y: 0, width: width - strip, height };
            // An entry keeps its name from round to round, and is gone from some.
            let mut folder = Folder::default();
            for (index, size) in sizes.iter().enumerate() {
                if let Some(size) = size {
                    folder.add_file(&PathBuf::from(format!("f{index}")), u128::from(*size));
                }
            }
            let files = files_in_folder(&folder, SizeKind::Disk);
            let mut treemap = TreeMap::with_grid(&area, grid);
            let key = |index: usize| {
                files[index].name.to_string_lossy()[1..].parse::<u64>().expect("a number")
            };
            let next = treemap.populate_steady(
                &files.iter().collect::<Vec<_>>(),
                &mut |index| key(index),
                plan.as_ref(),
            );
            check_treemap(&treemap, &files, area)?;
            for (tile, &entry) in treemap.tiles.iter().zip(treemap.tile_entries()) {
                prop_assert_eq!(&tile.name, &files[entry].name);
                prop_assert_eq!(tile.size, files[entry].size);
            }
            plan = Some(next);
        }
    }

    /// Any edge at any float, half a cell and the floats beside it above all, where the sums
    /// round this way and that: the proof in `rect_float` covers those of a 256th of a cell.
    #[test]
    fn a_rounded_tile_ends_at_its_far_edge_to_the_nearest_cell(
        cell in 0u16..5_000, half in any::<bool>(), along in 0.0f64..1.0, off in -3i64..4,
    ) {
        let end = f64::from(cell) + if half { 0.5 } else { along };
        let x = end * along;
        let width = f64::from_bits((end - x).to_bits().saturating_add_signed(off)).min(end);
        let rect = RectFloat { x, y: x, width, height: width }.round();
        let far = (x + width).round() as u16;
        prop_assert_eq!((rect.x + rect.width, rect.y + rect.height), (far, far));
    }

    /// An arrow in the treemap goes to a tile across the edge it points at — one with cells
    /// against the selected tile's own wherever there is one, the most of any — and off the
    /// board only where nothing touches that edge.
    #[test]
    fn an_arrow_goes_to_the_tile_across_most_of_the_edge(
        sizes in prop::collection::vec(1u64..1_000, 1..40), width in 40u16..300, height in 40u16..200,
    ) {
        let mut board = Board::new(&folder(&sizes));
        board.set_grid(Grid::pixels(4));
        board.change_area(&Area { x: 0, y: 0, width, height });
        // The tiles over each cell across an edge, counted a cell at a time.
        let across = |tile: &Area, direction| -> Vec<Option<usize>> {
            let right = tile.x + tile.width;
            let below = tile.y + tile.height;
            match direction {
                Direction::Left if tile.x == 0 => vec![],
                Direction::Up if tile.y == 0 => vec![],
                Direction::Left => (tile.y..below).map(|y| board.tile_at(tile.x - 1, y)).collect(),
                Direction::Right => (tile.y..below).map(|y| board.tile_at(right, y)).collect(),
                Direction::Up => (tile.x..right).map(|x| board.tile_at(x, tile.y - 1)).collect(),
                Direction::Down => (tile.x..right).map(|x| board.tile_at(x, below)).collect(),
            }
        };
        let mut moves = Vec::new();
        for index in 0..board.tiles.len() {
            for direction in [Direction::Left, Direction::Right, Direction::Up, Direction::Down] {
                let cells = across(&board.tiles[index].area(), direction);
                let shared = |other: usize| cells.iter().filter(|&&at| at == Some(other)).count();
                let most = (0..board.tiles.len()).map(shared).max().unwrap_or(0);
                moves.push((index, direction, (0..board.tiles.len()).map(shared).collect::<Vec<_>>(), most));
            }
        }
        for (index, direction, shared, most) in moves {
            board.set_selected_index(&index);
            board.move_selected(direction);
            match board.get_selected_index() {
                Some(to) => prop_assert_eq!(shared[to], most, "{} {:?} to {}", index, direction, to),
                None => prop_assert_eq!(most, 0, "{} {:?} off the board", index, direction),
            }
        }
    }
}
