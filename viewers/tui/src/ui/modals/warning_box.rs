use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::Color;
use ::ratatui::widgets::Widget;

use super::{ModalBox, first_that_fits};

pub struct WarningBox {}

impl WarningBox {
    pub fn new() -> Self {
        Self {}
    }
}

impl Widget for WarningBox {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let modal = ModalBox::draw(area, buf, Color::Yellow);
        let warnings = [
            "Sorry, deletion is only allowed once the scanning has completed",
            "Deletion is not allowed while scanning",
            "Can't delete while scanning",
            "Can't delete now",
        ];
        // Five columns less than the box, so the warning always has some room around it.
        let warning = first_that_fits(&warnings, modal.rect.width.saturating_sub(5));
        modal.line(buf, -2, warning);
        let controls = ["(Press any key to dismiss)", "(any key to dismiss)"];
        modal.line(buf, 2, first_that_fits(&controls, modal.room()));
    }
}
