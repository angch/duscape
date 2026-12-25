use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::Color;
use ::ratatui::widgets::Widget;

use libduscape::format::truncate_end;

use super::{ModalBox, first_that_fits};
use crate::config::Keybinds;

pub struct ErrorBox<'a> {
    error_message: &'a str,
    keys: &'a Keybinds,
}

impl<'a> ErrorBox<'a> {
    pub fn new(error_message: &'a str, keys: &'a Keybinds) -> Self {
        Self {
            error_message,
            keys,
        }
    }
}

impl Widget for ErrorBox<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let modal = ModalBox::draw(area, buf, Color::Red);
        // Cut at its end, not its middle: an error's beginning is the important part.
        modal.line(buf, -2, &truncate_end(self.error_message, modal.room()));
        let controls = [
            format!(
                "(Press <{}> or <{}> to dismiss)",
                self.keys.parent, self.keys.quit
            ),
            format!("(<{}> to dismiss)", self.keys.parent),
        ];
        modal.line(buf, 2, first_that_fits(&controls, modal.room()));
    }
}
