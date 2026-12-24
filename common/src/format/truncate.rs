use ::unicode_width::UnicodeWidthStr;

/// The longest start of `text` at most `width` terminal cells wide.
///
/// Measured as a string, as a terminal draws it, not a character at a time: `❤️` is two cells
/// and its characters' widths add up to one, so a row of them cut by character came out twice
/// as wide as asked.
#[must_use]
pub fn start_within(text: &str, width: usize) -> &str {
    let end = text
        .char_indices()
        .map(|(at, ch)| at + ch.len_utf8())
        .take_while(|&end| text[..end].width() <= width)
        .last();
    &text[..end.unwrap_or(0)]
}

/// The longest end of `text` at most `width` terminal cells wide, as [`start_within`] measures.
#[must_use]
pub fn end_within(text: &str, width: usize) -> &str {
    let start = text
        .char_indices()
        .rev()
        .map(|(at, _)| at)
        .take_while(|&start| text[start..].width() <= width)
        .last();
    &text[start.unwrap_or(text.len())..]
}

/// `row` cut in its middle to at most `max_length` cells: its start, `[...]` (`[..]` for an odd
/// width), its end. A row that fits is left whole.
///
/// The end is given what the start left of the width, not the same share: with both at
/// `max_length / 2 - 2` an even width came out one cell over (`abcdefghijkl` at 10 was
/// `abc[...]jkl`, 11 cells), which `properties::truncate_middle_never_exceeds_the_width`
/// holds to now.
pub fn truncate_middle(row: &str, max_length: u16) -> String {
    let max_length = usize::from(max_length);
    if max_length < 6 {
        start_within(row, max_length).to_string()
    } else if row.width() > max_length {
        let (mark, split_point) = if max_length.is_multiple_of(2) {
            ("[...]", max_length / 2 - 2)
        } else {
            ("[..]", max_length / 2 - 1)
        };
        let first_slice = start_within(row, split_point);
        let second_slice = end_within(row, max_length - mark.len() - first_slice.width());
        format!("{first_slice}{mark}{second_slice}")
    } else {
        row.to_string()
    }
}

/// `row` cut to at most `max_len` characters, ending in `...` where it was cut; a width under
/// four keeps what fits and nothing of the mark (`max_len - 3` wrapped below three).
pub fn truncate_end(row: &str, max_len: u16) -> String {
    let max_len = usize::from(max_len);
    if row.chars().count() > max_len {
        if max_len < 4 {
            return row.chars().take(max_len).collect();
        }
        let truncated: String = row.chars().take(max_len - 3).collect();
        format!("{truncated}...")
    } else {
        row.to_string()
    }
}
