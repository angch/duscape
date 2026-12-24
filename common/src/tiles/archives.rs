//! The archive files drawn large enough to show a nested level, shared by every viewer.
use std::path::{Path, PathBuf};

use super::{FileType, NestedTile, Tile, nested_path};

/// Visible archive tiles, top-level and nested, with their area and path from the scan root.
/// `here` names the folder shown; each viewer supplies its own least useful tile dimensions.
/// Paths are allocated only for archive files meeting that threshold.
pub fn archive_tiles<'a>(
    tiles: &'a [Tile],
    nested: &'a [NestedTile],
    here: &'a Path,
    minimum: (u16, u16),
) -> impl Iterator<Item = (u32, PathBuf)> + 'a {
    let visible = move |tile: &Tile| {
        tile.file_type == FileType::File
            && tile.width >= minimum.0
            && tile.height >= minimum.1
            && crate::archive::is_archive_name(tile.name.as_encoded_bytes())
    };
    let area = |tile: &Tile| u32::from(tile.width) * u32::from(tile.height);
    let top = tiles
        .iter()
        .filter(move |tile| visible(tile))
        .map(move |tile| (area(tile), here.join(&tile.name)));
    let inside = nested
        .iter()
        .enumerate()
        .filter(move |(_, tile)| visible(&tile.tile))
        .map(move |(index, tile)| {
            let path = nested_path(nested, tiles, index)
                .iter()
                .fold(here.to_path_buf(), |path, name| path.join(name));
            (area(&tile.tile), path)
        });
    top.chain(inside)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(name: &str, width: u16, height: u16, file_type: FileType) -> Tile {
        Tile {
            x: 0,
            y: 0,
            width,
            height,
            name: name.into(),
            size: 1,
            descendants: None,
            percentage: 1.0,
            file_type,
        }
    }

    #[test]
    fn visible_archives_include_nested_paths_and_respect_both_dimensions() {
        let tiles = [
            tile("packages", 100, 40, FileType::Folder),
            tile("top.zip", 40, 20, FileType::File),
            tile("folder.zip", 40, 20, FileType::Folder),
            tile("ordinary.txt", 40, 20, FileType::File),
        ];
        let nested: Vec<_> = [
            ("level", 90, 30, FileType::Folder, None),
            ("APP.JAR", 18, 9, FileType::File, Some(0)),
            ("thin.zip", 17, 9, FileType::File, Some(0)),
            ("short.zip", 18, 8, FileType::File, Some(0)),
        ]
        .into_iter()
        .map(|(name, width, height, kind, parent)| NestedTile {
            parent,
            top: 0,
            depth: if parent.is_some() { 2 } else { 1 },
            tile: tile(name, width, height, kind),
            inside: None,
        })
        .collect();
        let wanted: Vec<_> = archive_tiles(&tiles, &nested, Path::new("here"), (18, 9)).collect();
        assert_eq!(
            wanted,
            vec![
                (800, PathBuf::from("here/top.zip")),
                (162, PathBuf::from("here/packages/level/APP.JAR")),
            ]
        );
    }
}
