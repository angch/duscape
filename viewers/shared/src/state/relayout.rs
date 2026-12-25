//! The window's layout passes: a resize or relayout, the first pass within
//! [`LAYOUT_BUDGET`] and the second pass after [`IDLE`], the nesting and its specks, the free
//! space's tiles, and which archives are on screen (`want_visible_archives`).

use ::std::collections::HashMap;
use ::std::ffi::{OsStr, OsString};
use ::std::path::{Path, PathBuf};
use ::std::time::Instant;
use libduscape::model::SizeKind;
use libduscape::model::files::hash::FastBuildHasher;
use libduscape::tiles::{
    Area, FileType, FreeSpace, Grid, Inside, NestedTile, Nesting, Speck, Tile, nest_steady,
    nest_with,
};

use super::*;

/// A speck's colour, by the rule a tile of its entry would have ([`entry_color`]); a file's
/// extension's worked out once for each, not once a speck.
#[derive(Default)]
pub(super) struct SpeckColors {
    by_extension: HashMap<OsString, (f64, f64, f64), FastBuildHasher>,
    /// The last file speck's extension, its depth and colour: a corner's files come in runs of
    /// a kind, and one compared costs less than one hashed and looked up.
    last: Option<(OsString, usize, (f64, f64, f64))>,
}

impl SpeckColors {
    pub(super) fn dust(&mut self, speck: &Speck) -> Dust {
        let entry = speck.entry;
        let color = if entry.file_type == FileType::Folder {
            entry_color(entry.name, entry.file_type, speck.depth)
        } else {
            self.file(entry.name, speck.depth)
        };
        let area = speck.area;
        let framed = area.width >= 2 * MIN_TILE_PIXELS && area.height >= 2 * MIN_TILE_PIXELS;
        Dust {
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            color: if framed {
                color
            } else {
                darker(color, SPECK_SHADE)
            },
            framed,
        }
    }

    /// A file speck's colour, `depth` in.
    pub(super) fn file(&mut self, name: &OsStr, depth: usize) -> (f64, f64, f64) {
        // None is not an empty extension: `Makefile` is grey, `notes.` hashes its "" as a
        // kind; keyed alike, whichever came first coloured both.
        let Some(extension) = Path::new(name).extension() else {
            return entry_color(name, FileType::File, depth);
        };
        if let Some((last, last_depth, color)) = &self.last
            && *last_depth == depth
            && last == extension
        {
            return *color;
        }
        let base = match self.by_extension.get(extension) {
            Some(&color) => color,
            None => {
                let color = tile_color(name, FileType::File);
                self.by_extension.insert(extension.to_os_string(), color);
                color
            }
        };
        let color = darker(base, depth_shade(depth));
        match &mut self.last {
            Some((last, last_depth, last_color)) => {
                last.clear();
                last.push(extension);
                *last_depth = depth;
                *last_color = color;
            }
            None => self.last = Some((extension.to_os_string(), depth, color)),
        }
        color
    }
}

/// One entry of a "small files" corner, in the board's cells, and the colour of its kind;
/// where it has no frame, [`SPECK_SHADE`] darker and with the least tiles' grid drawn over it
/// ([`Dust::grid`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dust {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub color: (f64, f64, f64),
    /// Room for a frame and colour inside it, as a tile has (twice the least tile either way):
    /// a painter frames it, as it frames a tile. Smaller, a framed speck would read as a
    /// hollow box, so the grid of the least tiles goes over it instead.
    pub framed: bool,
}

/// How much darker an unframed speck is than its tile's colour, under its grid
/// ([`Dust::grid`]): the grid leaves colour on 9/16 of a corner, and the fields of small tiles
/// beside one measured 0.45 of theirs on Windows (2026-10-05: luminance 56 and 62 beside 64 and
/// 80 in the corner, undarkened, on `WinSxS\Manifests` and a folder of 30,000 small files of six
/// kinds), each tile drawing its own frame so two lie between neighbours. 9/16 × 0.8 = 0.45.
pub const SPECK_SHADE: f64 = 0.8;

impl Dust {
    /// The lines of the least tiles' grid inside this speck, in the board's cells: one cell
    /// wide, on every column and row that is a multiple of [`MIN_TILE_PIXELS`]. A painter
    /// draws them in the tiles' frame colour over an unframed speck, so a corner of specks
    /// reads as a field of the least tiles in their colours — which is what it lies beside —
    /// not as a block of flat colour. Plain, the specks were twice as bright on average as the
    /// framed tiles around them (`C:\Windows\WinSxS\Manifests`, 2026-10-05: the tiles beside
    /// the corner 52% of their colour); darkened to the same average, they read darker still,
    /// the eye going by a tile's colour and not by its frame. Aligned to the board, not to
    /// each speck, so the lines run on across a corner whatever its specks' sizes.
    pub fn grid(&self) -> impl Iterator<Item = (u16, u16, u16, u16)> + use<> {
        // An iterator, not a list: a painter asks it of every speck on every paint, tens of
        // thousands, and most have no line or one.
        let pitch = MIN_TILE_PIXELS;
        let Self {
            x,
            y,
            width,
            height,
            framed,
            ..
        } = *self;
        let first = move |start: u16| start.div_ceil(pitch) * pitch;
        let (columns, rows) = if framed {
            (0..0, 0..0)
        } else {
            (
                first(x) / pitch..(x + width).div_ceil(pitch),
                first(y) / pitch..(y + height).div_ceil(pitch),
            )
        };
        columns
            .map(move |column| (column * pitch, y, 1, height))
            .chain(rows.map(move |row| (x, row * pitch, width, 1)))
    }
}

impl Viewer {
    /// Lay the treemap out in the screen's pixels, `scale` of them to a point: every entry
    /// that would be `MIN_TILE_PIXELS` either way gets a tile, and the nesting goes as deep
    /// as those reach, with the label band and margins kept at their size in points. Taken at
    /// the next [`Viewer::resize`], which a viewer calls with it: the window's size in points
    /// changes with the scale.
    pub fn set_pixel_scale(&mut self, scale: f64) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if self.pixel_scale == Some(scale) {
            return;
        }
        self.pixel_scale = Some(scale);
        // The board is laid out again in the new cells: not with a slide's tiles in it.
        self.end_tween();
        self.plans.clear();
        let grid = Grid::pixels(MIN_TILE_PIXELS);
        self.board.set_grid(grid);
        self.nesting = Nesting {
            label_rows: (TILE_LABEL * scale).ceil() as u16,
            margin: ((TILE_MARGIN * scale).round() as u16).max(1),
            grid,
            dust: true,
            ..Nesting::default()
        };
    }

    /// Whether a tile may be labelled: a file always, where its label fits; a folder when it
    /// has its label band above its entries — a shorter one's entries are nested right under
    /// its margin, over where the label would be.
    #[must_use]
    pub fn labelled(&self, tile: &Tile) -> bool {
        !self.tree_view || tile.file_type != FileType::Folder || self.nesting.labelled(tile)
    }

    pub fn resize(&mut self, width: f64, height: f64) {
        self.end_tween();
        let started = Instant::now();
        self.layout = Layout::with_cells(
            width,
            height,
            self.sidebar,
            self.top_inset,
            self.pixel_scale,
        );
        self.board.change_area(&Area {
            x: 0,
            y: 0,
            width: self.layout.cols,
            height: self.layout.rows,
        });
        self.plans.clear();
        self.rebuild_nested(started);
        self.sync_board();
        self.scroll_to_selected();
        self.refresh_hover();
        self.want_visible_archives();
    }

    /// Show or hide the volume's free space beside its root's entries (on by default), where
    /// the root of a volume is shown: the entries' tiles shrink to leave it its share, so the
    /// treemap shows the whole volume in proportion.
    pub fn toggle_free_space(&mut self) {
        self.free_space = !self.free_space;
        self.volume_dirty |= self.free_space;
        self.relayout(false);
    }

    /// The free-space toggle to draw at [`Layout::free_toggle`] — its words and whether it is
    /// on — while the root of a volume is what is shown; `None` elsewhere, where there is no
    /// free space to show and the path bar runs to the edge.
    #[must_use]
    pub fn free_toggle(&self) -> Option<(&'static str, bool)> {
        (self.tree.current_folder_names.is_empty() && self.free_bytes.is_some())
            .then_some(("Free space", self.free_space))
    }

    /// The free space's tile for the board, if one is to be shown now: the root of a volume,
    /// the toggle on, and a volume sample with some space free. Its share is free over the
    /// volume's size. Once the scan supplies a comparable usage figure, the gap between the
    /// tree's disk usage and the sampled used bytes is shown beside the free space. If the
    /// tree accounts for at least as many bytes as the volume reports, the entries fill the
    /// used share.
    pub(super) fn free_space_tile(&self) -> Option<FreeSpace> {
        if !self.free_space || !self.tree.current_folder_names.is_empty() {
            return None;
        }
        let (bytes, used) = self.free_bytes.filter(|&(bytes, _)| bytes > 0)?;
        let total = bytes as f64 + used as f64;
        // On disk whatever is shown: the volume counts blocks, and lengths set against them
        // would call a folder of sparse files mostly unscanned, or a compressed one overfull.
        let found = self.tree.get_current_folder().sizes.get(SizeKind::Disk);
        // The scan worker establishes comparability. With no finished
        // reading, a walk may still include other filesystems.
        let unscanned = if self.tree.volume_used.is_some() && !self.tree.on_network {
            used.saturating_sub(u64::try_from(found).unwrap_or(u64::MAX))
        } else {
            0
        };
        Some(FreeSpace {
            bytes,
            share: bytes as f64 / total,
            unscanned,
            unscanned_share: unscanned as f64 / total,
            scanned: !self.scanning,
            purgeable: self.purgeable_unseen().min(unscanned),
        })
    }

    /// What may be the volume's snapshots and purgeable space among the unseen, once the scan
    /// is over and while the snapshots are unread: once read they are in the tree, and the
    /// system's figure would count them twice.
    pub(super) fn purgeable_unseen(&self) -> u64 {
        let unread = self.tree.snapshots.is_none_or(|noted| !noted.read);
        self.tree
            .purgeable
            .filter(|_| !self.scanning && unread)
            .unwrap_or(0)
    }

    /// Replace the volume sampler used on the worker, for example in a test.
    pub fn set_volume_free_source(&mut self, source: fn(&Path) -> super::VolumeSample) {
        self.volume_free = source;
        self.volume_dirty = true;
    }

    pub(crate) fn volume_reporter(
        &mut self,
        report: impl Fn(super::VolumeSample) + Send + Sync + 'static,
    ) {
        self.volume_reply = Some(std::sync::Arc::new(report));
    }

    pub(crate) fn request_volume_sample(&mut self) {
        if !self.volume_dirty
            || self.volume_pending
            || (self.volume_checked && !self.free_space)
            || !self.tree.current_folder_names.is_empty()
        {
            return;
        }
        let Some(report) = self.volume_reply.clone() else {
            return;
        };
        let root = self.root().to_path_buf();
        let source = self.volume_free;
        let running = std::sync::Arc::clone(&self.running);
        self.volume_dirty = false;
        match std::thread::Builder::new()
            .name("volume_sample".into())
            .spawn(move || {
                let sample = source(&root);
                if running.load(std::sync::atomic::Ordering::Acquire) {
                    report(sample);
                }
            }) {
            Ok(_) => self.volume_pending = true,
            Err(error) => self.say(format!("Could not sample the volume: {error}")),
        }
    }

    /// Apply an answer for the current scan generation. Only a visible volume
    /// tile needs relayout, and an ordinary relayout reuses the sample.
    pub fn volume_sample(&mut self, sample: super::VolumeSample) {
        self.volume_pending = false;
        let sample = match sample {
            Ok(sample) => sample,
            Err(error) => {
                self.say(format!("Could not sample the volume: {error}"));
                self.request_volume_sample();
                return;
            }
        };
        self.volume_checked = true;
        let changed = self.free_bytes != sample;
        self.free_bytes = sample;
        if changed && self.tree.current_folder_names.is_empty() {
            self.refresh_steady();
        } else {
            self.request_volume_sample();
        }
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar = !self.sidebar;
        let bounds = self.layout.bounds;
        self.resize(bounds.w, bounds.h);
    }

    /// Lay the folder's entries out again, after the tree or the size shown changed.
    pub(super) fn refresh(&mut self) {
        self.plans.clear();
        self.relayout(false);
    }

    /// [`Viewer::refresh`] for new sizes in the same view — the outline, the finished tree, a
    /// delete, a rescan: the tiles keep their rows where they still fit, and grow and shrink in
    /// place rather than being cut again.
    pub(super) fn refresh_steady(&mut self) {
        if self.steady {
            self.relayout(true);
        } else {
            self.refresh();
        }
    }

    /// Whether new sizes in the same view keep the layout's rows (on by default): off, every
    /// outline batch squarifies afresh, as before — for comparing the two.
    pub fn set_steady(&mut self, on: bool) {
        self.steady = on;
    }

    pub(super) fn relayout(&mut self, steady: bool) {
        // Wherever the user has gone, the walk goes there next.
        self.scan_focus.set(Some(self.tree.get_current_path()));
        self.request_volume_sample();
        self.board.set_free_space(self.free_space_tile());
        let from = if steady { self.tween_from() } else { None };
        self.end_tween();
        self.following = steady;
        let started = Instant::now();
        // What the specks cost is not known for what is shown now: tiles first, specks after.
        self.dust_cost = None;
        if steady {
            self.board
                .change_files_steady(self.tree.get_current_folder());
        } else {
            self.board.change_files(self.tree.get_current_folder());
        }
        self.rebuild_rows();
        self.rebuild_nested(started);
        self.sync_board();
        self.clamp_list_top();
        self.following = false;
        self.tween_to(from);
        self.refresh_hover();
        self.want_visible_archives();
    }

    /// Tell the archive pass which unread archives are on screen, the biggest first: a tile big
    /// enough to show what is in one (three of the least tiles either way), on the board or
    /// nested, then a row of the list on screen. Only those are read; an archive whose contents
    /// would change nothing visible waits until a zoom, a folder or a scroll shows it. Cheap
    /// when nothing is unread, and a tile's path is made only for an archive's name.
    pub(super) fn want_visible_archives(&self) {
        if !self.rescans.has_unread_archives() {
            return;
        }
        let least = 3 * MIN_TILE_PIXELS;
        let here: PathBuf = self.tree.current_folder_names.iter().collect();
        let archive = |tile: &Tile| {
            tile.file_type == FileType::File
                && tile.width >= least
                && tile.height >= least
                && libduscape::archive::is_archive_name(tile.name.as_encoded_bytes())
        };
        let mut wanted: Vec<(u32, PathBuf)> = Vec::new();
        let mut want = |area: u32, path: PathBuf| {
            if self.rescans.is_unread_archive(&path) {
                wanted.push((area, path));
            }
        };
        for tile in self.board.tiles.iter().filter(|tile| archive(tile)) {
            want(
                u32::from(tile.width) * u32::from(tile.height),
                here.join(&tile.name),
            );
        }
        for (index, nested) in self.nested.iter().enumerate() {
            if archive(&nested.tile) {
                let path = self.nested_path(index);
                want(
                    u32::from(nested.tile.width) * u32::from(nested.tile.height),
                    path.iter().fold(here.clone(), |path, name| path.join(name)),
                );
            }
        }
        let shown = self.layout.list_rows();
        for row in self.rows.iter().skip(self.list_top).take(shown) {
            if row.entry.file_type == FileType::File
                && libduscape::archive::is_archive_name(row.entry.name.as_encoded_bytes())
            {
                want(
                    0,
                    row.path
                        .iter()
                        .fold(here.clone(), |path, name| path.join(name)),
                );
            }
        }
        wanted.sort_by_key(|(area, _)| ::std::cmp::Reverse(*area));
        self.rescans
            .want_archives(wanted.into_iter().map(|(_, path)| path));
    }

    /// The tiles inside the folder tiles, when the tree view is on; none otherwise. `started`
    /// is when the relayout began: the first pass's deadline counts from it.
    pub(super) fn rebuild_nested(&mut self, started: Instant) {
        let pixels = self.pixel_scale.is_some();
        if self.second_pass && pixels {
            // The first pass: the nesting until the relayout's deadline, level by level, and
            // the specks only if the last complete layout with them, scaled to this one's
            // cells, would keep inside the budget. What it leaves out is the second pass's,
            // once input has stopped.
            let cells = self.cells();
            let dust = self.dust_cost.is_some_and(|(cost, then)| {
                cost.mul_f64(f64::from(cells) / f64::from(then.max(1))) <= LAYOUT_BUDGET
            });
            let complete = self.lay_nesting(dust, Some(started + LAYOUT_BUDGET), started);
            self.second_pass_owed = !dust || !complete;
        } else {
            self.lay_nesting(pixels, None, started);
            self.second_pass_owed = false;
        }
        // Indices are stale until refresh_hover repeats hit testing.
        self.hover_nested = None;
    }

    /// Let what would make a relayout overrun [`LAYOUT_BUDGET`] wait for a second pass: the
    /// nesting stops at the deadline, a level at a time so it is the deepest levels that
    /// wait, and the specks of the "small files" corners wait unless the last layout with them
    /// was quick (or none has been timed, for what is shown now). The viewer then calls
    /// [`Viewer::finish_second_pass`] once input has stopped for [`IDLE`], while
    /// [`Viewer::second_pass_owed`] says so: first paint and a drag stay fast, and the rest
    /// follows. Off, the nesting is laid out whole at once, the specks with it.
    pub fn defer_to_second_pass(&mut self, on: bool) {
        self.second_pass = on;
    }

    /// Whether the second pass is owed: the first stopped at its deadline, or left the specks.
    #[must_use]
    pub fn second_pass_owed(&self) -> bool {
        self.second_pass_owed
    }

    /// The second pass: the nesting again, whole, with the specks, timed for the next
    /// relayout's choice. The tiles a first pass laid out come out as they were.
    pub fn finish_second_pass(&mut self) {
        if std::mem::take(&mut self.second_pass_owed) {
            self.end_tween();
            self.lay_nesting(true, None, Instant::now());
            self.hover_nested = None;
            self.refresh_hover();
            // Deeper tiles, maybe archives big enough to show what is in them.
            self.want_visible_archives();
        }
    }

    /// Which nesting is on show: it changes with every relayout and second pass, so a viewer
    /// that paints a first time in a hurry knows when it has painted this one in full.
    #[must_use]
    pub fn layout_generation(&self) -> u64 {
        self.layout_generation
    }

    /// The treemap's cells: what a layout's time is in proportion to.
    pub(super) fn cells(&self) -> u32 {
        u32::from(self.layout.cols) * u32::from(self.layout.rows)
    }

    /// The nesting, and with `dust` the corners' specks, the time since `started` noted.
    /// Returns whether it is complete: not cut at `deadline`.
    pub(super) fn lay_nesting(
        &mut self,
        dust: bool,
        deadline: Option<Instant>,
        started: Instant,
    ) -> bool {
        self.layout_generation += 1;
        // The specks have half the relayout's time: the top-level folders' entries come
        // whatever the time, so the tiles still to lay out when the specks stop need the rest.
        let dust_deadline = deadline.map(|deadline| deadline - LAYOUT_BUDGET / 2);
        let nesting = Nesting {
            dust,
            deadline,
            dust_deadline,
            // A first pass lays out no more of a folder than a frame has time for.
            room_cap: if deadline.is_some() {
                FIRST_PASS_ROOM
            } else {
                usize::MAX
            },
            ..self.nesting
        };
        let mut colors = SpeckColors::default();
        // The last layout's, for its room: a relayout makes about as many.
        let mut specks = ::std::mem::take(&mut self.dust);
        specks.clear();
        let mut complete = true;
        self.nested = if self.tree_view {
            // Plans are kept only where the next layout may be a steady one: a relayout keying
            // every tile costs a quarter again.
            let folder = self.tree.get_current_folder();
            let board = &self.board.tiles;
            let mut speck = |speck: Speck| specks.push(colors.dust(&speck));
            if self.plans_for != self.tree.current_folder_names {
                self.plans.clear();
                self.plans_for.clone_from(&self.tree.current_folder_names);
            }
            let keep = self.steady && (self.scanning || self.animation || self.following);
            let nested = if keep {
                let shown = self.tree.shown;
                nest_steady(
                    folder,
                    board,
                    shown,
                    &nesting,
                    &mut speck,
                    Some(&self.plans),
                )
            } else {
                nest_with(folder, board, self.tree.shown, &nesting, &mut speck)
            };
            complete = nested.complete;
            self.plans = nested.plans;
            self.board_insides = nested.tops;
            nested.tiles
        } else {
            self.board_insides.clear();
            Vec::new()
        };
        self.dust = specks;
        if dust && dust_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            // Past the deadline the board's corner waits for the second pass, as the folders'.
            complete = false;
        } else if dust {
            // The board's own corner, in pixel cells only, where a speck is a pixel or more.
            self.board
                .scatter_corner(&mut |speck| self.dust.push(colors.dust(&speck)));
            // A cut layout's time is not the whole one's.
            if complete {
                self.dust_cost = Some((started.elapsed(), self.cells()));
            }
        }
        complete
    }

    /// The "small files" corners filled in — the board's, and each nested folder's — every
    /// entry too small for a tile laid out again inside its corner down to a pixel each and
    /// coloured as its tile would be. A picture only — they have no names and are no targets:
    /// a click on the board's corner is [`Hit::SmallFiles`], on a folder's, the folder's.
    /// Empty unless the viewer lays out in pixels.
    #[must_use]
    pub fn dust(&self) -> &[Dust] {
        &self.dust
    }

    /// The colour of the board's tile at `index`, for every painter alike: by its name, as its
    /// swatch in the list is, so the two agree and neither changes as the listing re-sorts.
    #[must_use]
    pub fn board_color(&self, index: usize) -> (f64, f64, f64) {
        // The free space is no entry: a dark, neutral tile, so the used space stands out; the
        // unscanned space likewise, a shade apart.
        if self.board.free_tile() == Some(index) {
            return FREE_SPACE_COLOR;
        }
        if self.board.unscanned_tile() == Some(index) {
            return UNSCANNED_COLOR;
        }
        if self.board.purgeable_tile() == Some(index) {
            return PURGEABLE_COLOR;
        }
        let tile = &self.board.tiles[index];
        entry_color(&tile.name, tile.file_type, 0)
    }

    /// The colour of the nested tile at `index`: a step darker a level in ([`depth_shade`]).
    #[must_use]
    pub fn nested_color(&self, index: usize) -> (f64, f64, f64) {
        let nested = &self.nested[index];
        entry_color(&nested.tile.name, nested.tile.file_type, nested.depth)
    }

    /// What the nested entries of the board's tile at `index` cover, if any were laid out in it:
    /// a painter fills the tile around it ([`Inside::around`]), the entries being drawn over
    /// the rest.
    #[must_use]
    pub fn board_inside(&self, index: usize) -> Option<&Inside> {
        self.board_insides.get(index)?.as_ref()
    }

    /// The tree view's treemap: the tiles inside the board's folder tiles, parents first.
    #[must_use]
    pub fn nested(&self) -> &[NestedTile] {
        &self.nested
    }

    /// The names from the folder shown down to the nested tile at `index`.
    #[must_use]
    pub fn nested_path(&self, index: usize) -> Vec<OsString> {
        libduscape::tiles::nested_path(&self.nested, &self.board.tiles, index)
    }

    /// The nested tile of the row in hand, if it has one.
    #[must_use]
    pub fn cursor_nested(&self) -> Option<usize> {
        self.nested_index(self.cursor.as_ref()?)
    }

    /// The nested tile of the entry at `path` from the listed folder, if it has one.
    fn nested_index(&self, path: &[OsString]) -> Option<usize> {
        let tiles = &self.board.tiles;
        (0..self.nested.len())
            .find(|&index| libduscape::tiles::nested_path_is(&self.nested, tiles, index, path))
    }

    /// The deepest nested tile under a cell.
    pub(super) fn nested_at(&self, column: u16, row: u16) -> Option<usize> {
        self.nested
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                (t.tile.x..t.tile.x.saturating_add(t.tile.width)).contains(&column)
                    && (t.tile.y..t.tile.y.saturating_add(t.tile.height)).contains(&row)
            })
            .max_by_key(|(_, t)| t.depth)
            .map(|(index, _)| index)
    }
}

/// A colour `by` of the way to white.
#[must_use]
pub fn lighter((r, g, b): (f64, f64, f64), by: f64) -> (f64, f64, f64) {
    (r + (1.0 - r) * by, g + (1.0 - g) * by, b + (1.0 - b) * by)
}

/// `shade` of a colour: 1.0 as it is, less for darker.
#[must_use]
pub fn darker((r, g, b): (f64, f64, f64), shade: f64) -> (f64, f64, f64) {
    (r * shade, g * shade, b * shade)
}

/// The free space's tile: dark and neutral beside the entries' colours, so what is used stands
/// out and what is free reads as room.
pub const FREE_SPACE_COLOR: (f64, f64, f64) = (0.30, 0.34, 0.32);
/// The used space the scan has not found (yet): darker than the free space, and grey.
pub const UNSCANNED_COLOR: (f64, f64, f64) = (0.22, 0.22, 0.24);
/// The unseen space that may be snapshots and purgeable: between the two, a little warmer, as
/// space the system could give back.
pub const PURGEABLE_COLOR: (f64, f64, f64) = (0.30, 0.27, 0.22);

/// How much darker an entry `depth` levels into the nesting is than on the board: a step a
/// level, to four, so the nesting reads as depth.
#[must_use]
pub fn depth_shade(depth: usize) -> f64 {
    1.0 - 0.12 * depth.min(4) as f64
}

/// The colour of an entry's tile — or its speck — `depth` levels into the nesting (0 the
/// board's): [`tile_color`], [`depth_shade`] darker.
#[must_use]
pub fn entry_color(name: &OsStr, file_type: FileType, depth: usize) -> (f64, f64, f64) {
    darker(tile_color(name, file_type), depth_shade(depth))
}

/// A tile's colour, as sRGB components: folders in blues, files by their extension — so files
/// of a kind share a colour, from one listing to the next — in muted tones that white text
/// reads on. Only the name decides it, never the entry's place: a scan re-sorts the listing
/// with every batch, and a colour by rank changed under the pointer as it did.
pub fn tile_color(name: &OsStr, file_type: FileType) -> (f64, f64, f64) {
    if file_type == FileType::Folder {
        return folder_color(fnv(name.as_encoded_bytes()));
    }
    let extension = Path::new(name)
        .extension()
        .map(std::ffi::OsStr::to_ascii_lowercase);
    let Some(extension) = extension else {
        return (0.45, 0.45, 0.47);
    };
    let hash = fnv(extension.as_encoded_bytes());
    // Hues clear of the folders' blues and the violets beside them (180°–280°), so a file never
    // passes for a folder.
    let hue = (hash % 260) as f64;
    let hue = if hue >= 180.0 { hue + 100.0 } else { hue };
    hsl(hue, 0.38, 0.46)
}

/// One of the folders' four blues, by `seed`: a folder's is its name's hash.
#[must_use]
pub fn folder_color(seed: u64) -> (f64, f64, f64) {
    const FOLDERS: [(f64, f64, f64); 4] = [
        (0.22, 0.42, 0.68),
        (0.25, 0.48, 0.76),
        (0.18, 0.36, 0.58),
        (0.29, 0.53, 0.80),
    ];
    FOLDERS[(seed % FOLDERS.len() as u64) as usize]
}

/// FNV-1a: stable across runs and platforms, unlike the std hasher.
pub(super) fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub(super) fn hsl(hue: f64, saturation: f64, lightness: f64) -> (f64, f64, f64) {
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let h = hue / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = lightness - c / 2.0;
    (r + m, g + m, b + m)
}
