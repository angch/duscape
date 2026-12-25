use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::Color;
use ::ratatui::widgets::Widget;

use super::{ModalBox, first_that_fits};
use crate::config::Keybinds;

pub struct ConfirmBox<'a>(pub &'a Keybinds);

impl Widget for ConfirmBox<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let modal = ModalBox::draw(area, buf, Color::White);
        let questions = [
            "Are you sure you want to quit?",
            "Sure you want to quit?",
            "Really quit?",
            "Quit?",
        ];
        // Ten columns less than the box, so the question always has some room around it.
        let question = first_that_fits(&questions, modal.rect.width.saturating_sub(10));
        modal.line(buf, -2, question);
        modal.answers(buf, self.0, "Quit");
    }
}
