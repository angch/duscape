use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::{Color, Modifier, Style};
use ::ratatui::widgets::Widget;
use ::std::path::PathBuf;
use ::std::time::Duration;

use crate::ui::FolderInfo;
use crate::ui::title::{CellSizeOpt, TitleTelescope};
use ::unicode_width::UnicodeWidthStr;
use libduscape::format::{DisplayCount, DisplaySize, printable, truncate_middle};

use libduscape::os::is_user_admin;

/// Render a scan duration compactly: milliseconds below a second, then seconds to one decimal.
fn format_scan_time(elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 1.0 {
        format!("{}ms", elapsed.as_millis())
    } else {
        format!("{secs:.1}s")
    }
}

/// Fill the title with what was copied: `Copied relative path: 'my dir/file'`, dropping the label
/// and then eliding the middle of the path when the line is too narrow. The text is already
/// quoted, which leaves nothing in it that could not be drawn.
fn render_clipboard_flash(copied: &str, rect: Rect, buf: &mut Buffer) {
    let style = Style::default()
        .fg(Color::Black)
        .bg(Color::Green)
        .add_modifier(Modifier::BOLD);
    let width = rect.width.saturating_sub(2);
    let labelled = format!("Copied {copied}");
    let text = if UnicodeWidthStr::width(labelled.as_str()) <= usize::from(width) {
        labelled
    } else {
        let bare = copied.split_once(": ").map_or(copied, |(_, path)| path);
        truncate_middle(bare, width)
    };
    buf.set_style(rect, style);
    buf.set_stringn(rect.x + 1, rect.y, &text, usize::from(width), style);
}

pub struct TitleLine<'a> {
    /// What was just copied to the clipboard, shown across the whole line in place of the rest.
    clipboard_flash: Option<&'a str>,
    base_path_info: FolderInfo<'a>,
    current_path_info: FolderInfo<'a>,
    space_freed: u128,
    show_loading: bool,
    progress_indicator: u64,
    read_errors: Option<u64>,
    outside_scan: Option<u128>,
    flash_space: bool,
    path_error: bool,
    zoom_level: Option<usize>,
    /// Whether the sizes shown are logical (`-a`) rather than the on-disk usage the tool reports
    /// by default. Only changes the label, so the reader knows which they are looking at.
    apparent_size: bool,
    /// How long the scan took, once it finished. `None` while still scanning; shown in the title
    /// when the scan is complete.
    scan_duration: Option<Duration>,
    /// Small files the second pass has still to probe for shared blocks.
    refining: Option<usize>,
}

impl<'a> TitleLine<'a> {
    pub fn new(
        base_path_info: FolderInfo<'a>,
        current_path_info: FolderInfo<'a>,
        space_freed: u128,
    ) -> Self {
        Self {
            base_path_info,
            current_path_info,
            space_freed,
            progress_indicator: 0,
            read_errors: None,
            outside_scan: None,
            show_loading: false,
            flash_space: false,
            clipboard_flash: None,
            path_error: false,
            zoom_level: None,
            apparent_size: false,
            scan_duration: None,
            refining: None,
        }
    }
    pub fn apparent_size(mut self, apparent_size: bool) -> Self {
        self.apparent_size = apparent_size;
        self
    }
    pub fn scan_duration(mut self, scan_duration: Option<Duration>) -> Self {
        self.scan_duration = scan_duration;
        self
    }
    pub fn refining(mut self, refining: Option<usize>) -> Self {
        self.refining = refining;
        self
    }
    pub fn show_loading(mut self) -> Self {
        self.show_loading = true;
        self
    }
    pub fn clipboard_flash(mut self, copied: Option<&'a str>) -> Self {
        self.clipboard_flash = copied;
        self
    }
    pub fn flash_space(mut self, flash_space: bool) -> Self {
        self.flash_space = flash_space;
        self
    }
    pub fn path_error(mut self, path_error: bool) -> Self {
        self.path_error = path_error;
        self
    }
    pub fn progress_indicator(mut self, progress_indicator: u64) -> Self {
        self.progress_indicator = progress_indicator;
        self
    }
    pub fn read_errors(mut self, read_errors: u64) -> Self {
        if read_errors > 0 {
            self.read_errors = Some(read_errors);
        }
        self
    }
    /// Space the volume reports in use that the scan did not find. Shown only once the scan is
    /// done, since until then most of the volume is simply not reached yet.
    pub fn outside_scan(mut self, outside_scan: Option<u128>) -> Self {
        self.outside_scan = outside_scan.filter(|&bytes| bytes > 0);
        self
    }
    pub fn zoom_level(mut self, zoom_level: usize) -> Self {
        if zoom_level > 0 {
            self.zoom_level = Some(zoom_level);
        }
        self
    }
}

impl<'a> Widget for TitleLine<'a> {
    fn render(self, rect: Rect, buf: &mut Buffer) {
        if let Some(copied) = self.clipboard_flash {
            render_clipboard_flash(copied, rect, buf);
            return;
        }
        let mut default_style = Style::default().fg(Color::Yellow);
        if !self.show_loading {
            default_style = default_style.add_modifier(Modifier::BOLD);
        }
        let mut title_telescope = TitleTelescope::new(default_style);
        self.append_totals(&mut title_telescope, default_style);
        self.append_path(&mut title_telescope, default_style);
        title_telescope
            .loading(self.show_loading, self.progress_indicator)
            .path_error(self.path_error)
            .size_flash(self.flash_space)
            .render(rect, buf);
    }
}

impl TitleLine<'_> {
    /// The left side: the scan's total and what it is still doing, the space freed, what was
    /// outside the scan or failed to read, and a warning when running as root — each in
    /// shorter forms for a narrower terminal.
    fn append_totals(&self, title_telescope: &mut TitleTelescope, default_style: Style) {
        let total_size = DisplaySize(self.base_path_info.size as f64);
        let total_descendants = DisplayCount(self.base_path_info.num_descendants);
        let space_freed = DisplaySize(self.space_freed as f64);
        if self.show_loading {
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(format!(
                    "Scanning: {total_size} ({total_descendants} files)"
                )),
                CellSizeOpt::new(format!("Scanning: {total_size}")),
                CellSizeOpt::new(format!("{total_size}")),
            ]);
        } else {
            // The default is on-disk usage — the space actually held, after compression and
            // sparse holes. `-a` switches every size to the logical length; say which is on screen.
            let total_label = if self.apparent_size {
                "Total (apparent)"
            } else {
                "Total on disk"
            };
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(format!(
                    "{total_label}: {total_size} ({total_descendants} files), freed: {space_freed}"
                )),
                CellSizeOpt::new(format!("{total_label}: {total_size}, freed: {space_freed}")),
                CellSizeOpt::new(format!("Total: {total_size}")),
                CellSizeOpt::new(format!("{total_size}")),
            ]);
        }
        if let (false, Some(elapsed)) = (self.show_loading, self.scan_duration) {
            let scanned = format_scan_time(elapsed);
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(format!(", scanned in {scanned}")),
                CellSizeOpt::new(format!(" ({scanned})")),
            ]);
        }
        if let (false, Some(left)) = (self.show_loading, self.refining) {
            // Sizes can still fall a little as shared small files are found; say so.
            let left = DisplayCount(left as u64);
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(format!(", refining: {left} small files to check"))
                    .style(default_style.fg(Color::Yellow)),
                CellSizeOpt::new(format!(" (refining {left})"))
                    .style(default_style.fg(Color::Yellow)),
                CellSizeOpt::new(" (refining)".to_string()).style(default_style.fg(Color::Yellow)),
            ]);
        }
        if let (false, Some(outside)) = (self.show_loading, self.outside_scan) {
            let used = DisplaySize((self.base_path_info.size + self.space_freed + outside) as f64);
            let outside = DisplaySize(outside as f64);
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(format!(", disk used: {used}, {outside} outside the scan")),
                CellSizeOpt::new(format!(" (+{outside} outside the scan)")),
                CellSizeOpt::new(format!(" (+{outside} unscanned)")),
                CellSizeOpt::new(format!(" (+{outside})")),
            ]);
        }
        if let Some(read_errors) = self.read_errors {
            let read_errors = DisplayCount(read_errors);
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(format!(" (failed to read {read_errors} files)"))
                    .style(default_style.fg(Color::Red)),
                CellSizeOpt::new(format!(" ({read_errors} errors)"))
                    .style(default_style.fg(Color::Red)),
                CellSizeOpt::new(" (errors)".to_string()).style(default_style.fg(Color::Red)),
            ]);
        }
        if is_user_admin() {
            title_telescope.append_to_left_side(vec![
                CellSizeOpt::new(" (CAUTION: running as root)".to_string())
                    .style(default_style.fg(Color::Red)),
                CellSizeOpt::new(" (running as root)".to_string())
                    .style(default_style.fg(Color::Red)),
                CellSizeOpt::new(" (root)".to_string()).style(default_style.fg(Color::Red)),
            ]);
        }
    }

    /// The right side: the scan's root, the folder shown under it with its size and count,
    /// and the entries a zoom hides.
    fn append_path(&self, title_telescope: &mut TitleTelescope, default_style: Style) {
        let base_path = printable(&libduscape::format::shown_path(self.base_path_info.path));
        let current_path = {
            let mut current_path_relative_to_base = PathBuf::new();
            let base_path_len = self.base_path_info.path.iter().count();
            for folder in self.current_path_info.path.iter().skip(base_path_len) {
                current_path_relative_to_base.push(folder);
            }
            printable(&current_path_relative_to_base.to_string_lossy())
        };
        let separator = if base_path.ends_with(::std::path::MAIN_SEPARATOR) {
            // eg. if base_path is "/", we don't want current path to
            // also start with "/" otherwise we'll have "//path_to_my/location"
            // instead of "/path_to_my/location"
            String::new()
        } else {
            format!("{}", ::std::path::MAIN_SEPARATOR)
        };
        let current_folder_size = DisplaySize(self.current_path_info.size as f64);
        let current_folder_descendants = DisplayCount(self.current_path_info.num_descendants);
        title_telescope.append_to_right_side(vec![CellSizeOpt::new(base_path)]);
        if !current_path.is_empty() {
            title_telescope.append_to_right_side(vec![
                CellSizeOpt::new(format!(
                    "{separator}{current_path} ({current_folder_size}, {current_folder_descendants} files)"
                ))
                .style(default_style.fg(Color::Green)),
                CellSizeOpt::new(format!(
                    "{separator}{current_path} ({current_folder_size})"
                ))
                .style(default_style.fg(Color::Green)),
                CellSizeOpt::new(format!("{separator}{current_path}"))
                    .style(default_style.fg(Color::Green)),
            ]);
        }
        if let Some(zoom_level) = self.zoom_level {
            title_telescope.append_to_right_side(vec![
                CellSizeOpt::new(format!(" (+{zoom_level} larger file(s), zoom out to show)"))
                    .style(default_style.fg(Color::Green)),
                CellSizeOpt::new(format!(" (+{zoom_level} larger file(s))"))
                    .style(default_style.fg(Color::Green)),
            ]);
        }
    }
}
