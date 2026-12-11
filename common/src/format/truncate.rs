use ::std::iter::FromIterator;
use ::unicode_width::UnicodeWidthChar;

fn truncate_iter_to_unicode_width<Input, Collect>(iter: Input, width: usize) -> Collect
where
    Input: Iterator<Item = char>,
    Collect: FromIterator<char>,
{
    let mut chunk_width = 0;
    iter.take_while(|ch| {
        chunk_width += ch.width().unwrap_or(0);
        chunk_width <= width
    })
    .collect()
}

/// The width of `text` in terminal cells.
fn unicode_width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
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
        truncate_iter_to_unicode_width(row.chars(), max_length)
    } else if unicode_width(row) > max_length {
        let (mark, split_point) = if max_length.is_multiple_of(2) {
            ("[...]", max_length / 2 - 2)
        } else {
            ("[..]", max_length / 2 - 1)
        };
        let first_slice = truncate_iter_to_unicode_width::<_, String>(row.chars(), split_point);
        let room = max_length - mark.len() - unicode_width(&first_slice);
        let second_slice = truncate_iter_to_unicode_width::<_, Vec<_>>(row.chars().rev(), room)
            .into_iter()
            .rev()
            .collect::<String>();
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
