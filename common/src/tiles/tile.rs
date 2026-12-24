use ::std::ffi::OsString;

use crate::tiles::{Area, FileMetadata, FileType, RectFloat};

/// A way to move the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug)]
pub struct Tile {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub name: OsString,
    pub size: u128,
    pub descendants: Option<u64>,
    pub percentage: f64,
    pub file_type: FileType,
}

impl Tile {
    pub fn new(rect: &RectFloat, file_metadata: &FileMetadata) -> Self {
        Self::at(&rect.round(), file_metadata)
    }
    /// `file_metadata`'s tile over cells already rounded.
    pub fn at(rounded: &Area, file_metadata: &FileMetadata) -> Self {
        Self {
            x: rounded.x,
            y: rounded.y,
            width: rounded.width,
            height: rounded.height,
            name: file_metadata.name.clone(),
            size: file_metadata.size,
            descendants: file_metadata.descendants,
            percentage: file_metadata.percentage,
            file_type: file_metadata.file_type,
        }
    }
    /// The entry it shows, as the listing has it.
    #[must_use]
    pub fn entry(&self) -> FileMetadata {
        FileMetadata {
            name: self.name.clone(),
            size: self.size,
            descendants: self.descendants,
            percentage: self.percentage,
            file_type: self.file_type,
        }
    }
    /// The cells it covers.
    #[must_use]
    pub fn area(&self) -> Area {
        Area {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
    /// How many cells of the edge facing `direction` of `other` this tile lies along, when it is
    /// directly that way of it: `None` when it is not. Zero is a tile below or right of the
    /// edge's end, meeting it at the corner alone: a way on where nothing else is.
    #[must_use]
    pub fn beside(&self, direction: Direction, other: &Self) -> Option<u16> {
        let (touching, start, end, other_start, other_end) = match direction {
            Direction::Left | Direction::Right => (
                if direction == Direction::Right {
                    self.x == other.x + other.width
                } else {
                    self.x + self.width == other.x
                },
                self.y,
                self.y + self.height,
                other.y,
                other.y + other.height,
            ),
            Direction::Up | Direction::Down => (
                if direction == Direction::Down {
                    self.y == other.y + other.height
                } else {
                    self.y + self.height == other.y
                },
                self.x,
                self.x + self.width,
                other.x,
                other.x + other.width,
            ),
        };
        (touching && start <= other_end && end > other_start)
            .then(|| end.min(other_end) - start.max(other_start))
    }
}
