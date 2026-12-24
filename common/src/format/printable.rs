/// `text` as it may be put on a terminal: each control character a `?`. A name may hold any —
/// an escape would reach the terminal as a command, a newline would forge a line of a report —
/// and it is being shown here, not copied.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}
