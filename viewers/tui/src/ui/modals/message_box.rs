use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::Color;
use ::ratatui::widgets::Widget;
use ::unicode_width::UnicodeWidthStr;
use libduscape::FileToDelete;
use libduscape::format::{DisplayCount, DisplaySize, printable, shown_path, truncate_middle};
use libduscape::tiles::FileType;

use super::{ModalBox, first_that_fits};

fn file_name(file_to_delete: &FileToDelete) -> String {
    printable(
        &file_to_delete
            .path_to_file
            .last()
            .map_or_default(|name| name.to_string_lossy()),
    )
}

/// The full path if it fits, else the name, cut in the middle.
fn truncated_file_name_line(file_to_delete: &FileToDelete, max_len: u16) -> String {
    let full_path = printable(&shown_path(&file_to_delete.full_path()));
    if usize::from(max_len) > UnicodeWidthStr::width(full_path.as_str()) {
        full_path
    } else {
        truncate_middle(&file_name(file_to_delete), max_len)
    }
}

/// What is about to go: one entry's path, or several names — as many as fit, then how many more.
fn names_line(files: &[FileToDelete], max_len: u16) -> String {
    if let [file] = files {
        return truncated_file_name_line(file, max_len);
    }
    let fits = |line: &String| UnicodeWidthStr::width(line.as_str()) <= usize::from(max_len);
    // Even zero-width names need a two-column separator. Only build prefixes that
    // could fit, so confirming a long selection costs no more than a box of names.
    let limit = usize::from(max_len) / 2 + 1;
    let names: Vec<String> = files.iter().take(limit).map(file_name).collect();
    let all = names.join(", ");
    if names.len() == files.len() && fits(&all) {
        return all;
    }
    (1..=names.len().min(files.len() - 1))
        .rev()
        .map(|shown| {
            format!(
                "{} and {} more",
                names[..shown].join(", "),
                DisplayCount((files.len() - shown) as u64)
            )
        })
        .find(fits)
        .unwrap_or_else(|| {
            truncate_middle(
                &format!(
                    "{} and {} more",
                    names[0],
                    DisplayCount(files.len() as u64 - 1)
                ),
                max_len,
            )
        })
}

fn question_line(files: &[FileToDelete], max_len: u16) -> String {
    match files {
        [file] => match file.file_type {
            FileType::File => {
                first_that_fits(&["Delete this file?", "Delete?"], max_len).to_string()
            }
            FileType::Folder => {
                let children = DisplayCount(file.num_descendants.unwrap_or_default());
                first_that_fits(
                    &[
                        format!("Delete folder with {children} children?"),
                        "Delete folder?".to_string(),
                        "Delete?".to_string(),
                    ],
                    max_len,
                )
                .to_string()
            }
        },
        files => {
            let count = DisplayCount(files.len() as u64);
            // Sizes are not additive where hard links are involved; this is what each held.
            let size = DisplaySize(files.iter().map(|file| file.size).sum::<u128>() as f64);
            first_that_fits(
                &[
                    format!("Delete these {count} items ({size})?"),
                    format!("Delete {count} items?"),
                    "Delete?".to_string(),
                ],
                max_len,
            )
            .to_string()
        }
    }
}

pub struct PreparingBox;

impl Widget for PreparingBox {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let modal = ModalBox::draw(area, buf, Color::Yellow);
        modal.line(buf, -1, "Checking selection…");
        modal.line(buf, 1, "(Esc to cancel)");
    }
}

pub struct MessageBox<'a> {
    files: &'a [FileToDelete],
    deletion_in_progress: bool,
}

impl<'a> MessageBox<'a> {
    pub fn new(files: &'a [FileToDelete], deletion_in_progress: bool) -> Self {
        Self {
            files,
            deletion_in_progress,
        }
    }
}

impl Widget for MessageBox<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let modal = ModalBox::draw(area, buf, Color::Red);
        let names = names_line(self.files, modal.room());
        if self.deletion_in_progress {
            modal.line(buf, -1, "Deleting");
            modal.line(buf, 1, &names);
        } else {
            modal.line(buf, -3, &question_line(self.files, modal.room()));
            modal.line(buf, 0, &names);
            modal.line(buf, 3, "(y/n)");
        }
    }
}

#[cfg(test)]
mod tests {
    use ::std::path::PathBuf;

    use ::ratatui::buffer::Buffer;
    use ::ratatui::layout::Rect;
    use ::ratatui::widgets::Widget;
    use libduscape::FileToDelete;
    use libduscape::tiles::FileType;

    use super::{MessageBox, names_line, question_line};

    fn file(name: &str, size: u128) -> FileToDelete {
        FileToDelete {
            inside_archive: false,
            identity: None,
            path_in_filesystem: PathBuf::from("/data"),
            path_to_file: vec![name.into()],
            file_type: FileType::File,
            num_descendants: None,
            size,
            sizes: libduscape::model::Sizes::new(size, size),
        }
    }

    #[test]
    fn one_entry_reads_as_it_always_did() {
        let files = [file("notes.txt", 10)];
        assert_eq!(question_line(&files, 60), "Delete this file?");
        assert_eq!(
            names_line(&files, 60),
            PathBuf::from("/data")
                .join("notes.txt")
                .display()
                .to_string()
        );
    }

    #[test]
    fn several_entries_are_counted_and_named_as_far_as_they_fit() {
        let files = [file("alpha", 1024), file("beta", 1024), file("gamma", 2048)];
        assert_eq!(question_line(&files, 60), "Delete these 3 items (4.0K)?");
        assert_eq!(question_line(&files, 16), "Delete 3 items?");
        assert_eq!(names_line(&files, 60), "alpha, beta, gamma");
        assert_eq!(names_line(&files, 18), "alpha, beta, gamma", "exactly fits");
        assert_eq!(names_line(&files, 17), "alpha and 2 more");
    }

    #[test]
    fn a_short_line_counts_every_name_omitted_from_a_long_selection() {
        let files = vec![file("x", 1); 40_000];
        assert_eq!(names_line(&files, 20), "x, x and 39,998 more");
    }

    #[test]
    fn the_prompt_renders_for_several_entries() {
        let files = [file("alpha", 1024), file("beta", 1024)];
        let area = Rect::new(0, 0, 100, 24);
        let mut buf = Buffer::empty(area);
        MessageBox::new(&files, false).render(area, &mut buf);
        let text: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(text.contains("Delete these 2 items (2.0K)?"), "{text}");
        assert!(text.contains("alpha, beta"), "{text}");
        assert!(text.contains("(y/n)"), "{text}");
    }
}
