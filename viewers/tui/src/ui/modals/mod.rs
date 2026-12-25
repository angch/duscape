mod confirm_box;
mod error_box;
mod message_box;
mod warning_box;

pub use confirm_box::*;
pub use error_box::*;
pub use message_box::*;
pub use warning_box::*;

use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::{Color, Modifier, Style};
use ::unicode_width::UnicodeWidthStr;

use crate::config::Keybinds;
use crate::ui::grid::draw_filled_rect;

/// A modal's box, drawn empty in the middle of `area` and ready for its lines: ten rows, half
/// the screen wide with room for the full recursive deletion warning on a 50-column screen.
struct ModalBox {
    rect: Rect,
    style: Style,
}

impl ModalBox {
    fn draw(area: Rect, buf: &mut Buffer, colour: Color) -> Self {
        let width = if area.width > 150 {
            150
        } else {
            (area.width / 2).max(46).min(area.width)
        };
        let height = 10;
        let rect = Rect {
            x: u16::midpoint(area.x, area.width) - width / 2,
            y: u16::midpoint(area.y, area.height) - height / 2,
            width,
            height,
        };
        let style = Style::default()
            .bg(Color::Black)
            .fg(colour)
            .add_modifier(Modifier::BOLD);
        draw_filled_rect(buf, style, &rect);
        Self { rect, style }
    }

    /// The columns a line has: the box's, less a border and a blank either side.
    fn room(&self) -> u16 {
        self.rect.width.saturating_sub(4)
    }

    /// `text` centred, `from_middle` rows below the box's middle one.
    fn line(&self, buf: &mut Buffer, from_middle: i16, text: &str) {
        let width = UnicodeWidthStr::width(text) as u16;
        let x = self.rect.x + self.rect.width.saturating_sub(width).div_ceil(2);
        let y = (self.rect.y + self.rect.height / 2).saturating_add_signed(from_middle);
        buf.set_string(x, y, text, self.style);
    }

    fn answers(&self, buf: &mut Buffer, keys: &Keybinds, action: &str) {
        let yes = match keys.effective_confirm() {
            Some(key) => format!("[{key}] {action}"),
            None => "Confirm key conflicts".into(),
        };
        self.line(buf, 3, &format!("{yes}   [{}] Cancel", keys.cancel));
    }
}

/// The first of `options` that fits in `max_len` columns, else the last.
fn first_that_fits<T: AsRef<str>>(options: &[T], max_len: u16) -> &str {
    options
        .iter()
        .map(AsRef::as_ref)
        .find(|option| UnicodeWidthStr::width(*option) <= usize::from(max_len))
        .or(options.last().map(AsRef::as_ref))
        .unwrap_or_default()
}
