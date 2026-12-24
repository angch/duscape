//! Property tests (`proptest`, docs/verification.md): what holds of every input, sampled
//! widely, where the input is text or a float and a model checker cannot bound it.

use ::proptest::prelude::*;
use ::unicode_width::UnicodeWidthStr;

use super::{DisplayCount, DisplaySize, DisplaySizeRounded, truncate_end, truncate_middle};

proptest! {
    /// A count's digits survive the grouping, and every comma is three digits from the next
    /// comma or the end.
    #[test]
    fn a_count_groups_its_own_digits(count in any::<u64>()) {
        let shown = DisplayCount(count).to_string();
        prop_assert_eq!(shown.replace(',', ""), count.to_string());
        let groups: Vec<&str> = shown.split(',').collect();
        prop_assert!(!groups[0].is_empty() && groups[0].len() <= 3, "{}", shown);
        prop_assert!(groups[1..].iter().all(|group| group.len() == 3), "{}", shown);
    }

    /// A size reads back, within its rounding, as the number it shows — so `1,862.6G` is
    /// never taken for a tenth of it — and never exceeds a few digits past the unit.
    #[test]
    fn a_size_reads_back_as_itself(bytes in 0.0f64..1.0e15) {
        for (shown, decimals) in [
            (DisplaySize(bytes).to_string(), 1),
            (DisplaySizeRounded(bytes).to_string(), 0),
        ] {
            let (number, unit) = match shown.chars().last() {
                Some(unit @ ('K' | 'M' | 'G')) => (&shown[..shown.len() - 1], unit),
                _ => (shown.as_str(), 'B'),
            };
            let scale: f64 = match unit {
                'K' => 1024.0,
                'M' => 1_048_576.0,
                'G' => 1_073_741_824.0,
                _ => 1.0,
            };
            let value: f64 = number.replace(',', "").parse().expect("a number");
            let tolerance = if unit == 'B' { 0.5 } else { scale * 0.5 / 10f64.powi(decimals) };
            prop_assert!((value * scale - bytes).abs() <= tolerance + f64::EPSILON * bytes, "{bytes} shown as {shown}");
        }
    }

    /// A row cut in the middle is never wider than asked, keeps its ends, and is left whole
    /// when it fits.
    #[test]
    fn truncate_middle_never_exceeds_the_width(row in "([a-z가-힣 .]|❤\u{fe0f}|\u{1b}){0,40}", width in 0u16..60) {
        let shown = truncate_middle(&row, width);
        prop_assert!(shown.width() <= usize::from(width), "{row:?} at {width}: {shown:?}");
        if row.width() <= usize::from(width) {
            prop_assert_eq!(&shown, &row);
        } else if width >= 6 {
            let mark = if width.is_multiple_of(2) { "[...]" } else { "[..]" };
            let (start, end) = shown.split_once(mark).expect("the mark");
            prop_assert!(row.starts_with(start) && row.ends_with(end));
        }
    }

    /// A row cut at its end is never longer than asked, and is left whole when it fits.
    #[test]
    fn truncate_end_never_exceeds_the_length(row in "[a-z가-힣 .]{0,40}", len in 0u16..60) {
        let shown = truncate_end(&row, len);
        prop_assert!(shown.chars().count() <= usize::from(len));
        if row.chars().count() <= usize::from(len) {
            prop_assert_eq!(&shown, &row);
        } else {
            prop_assert!(row.starts_with(shown.trim_end_matches("...")));
        }
    }
}
