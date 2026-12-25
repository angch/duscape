use ::std::ffi::{OsStr, OsString};
use ::std::fs::{self, File};
use ::std::io::Write;
use ::std::path::{Path, PathBuf};
use ::std::sync::mpsc;
use libduscape::format::quote_path_for_shell;

use duscape_scan::scan_into_tree;
use libduscape::{DirEntries, FileTree, Folder, ScanOptions};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::MouseButton;

use super::{App, UiMode};
use crate::config::Keybinds;

fn temp_app_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("duscape_app_test_{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    // Canonicalized because the app always scans a canonical path: `Opts::resolve_folder`
    // resolves the folder before it reaches `FileTree`, which canonicalizes its own root too. On
    // macOS `temp_dir()` is `/var/...`, a symlink to `/private/var/...`, so an uncanonicalized
    // path here fails `strip_prefix` against that root and every entry is silently dropped.
    dir.canonicalize().expect("canonicalize temp dir")
}

fn app_with_scanned_dir(dir: &Path, width: u16, height: u16) -> App<TestBackend> {
    let (tx, _rx) = mpsc::sync_channel(1);
    // Apparent sizes throughout, so that the figures the tests expect are the files' lengths
    // whatever filesystem the temp dir is on.
    let mut app = App::new(
        TestBackend::new(width, height),
        dir.to_path_buf(),
        tx,
        Keybinds::default(),
        true,
    );
    let options = ScanOptions {
        parallel: false,
        show_apparent_size: true,
        ..ScanOptions::default()
    };
    let (tree, _) = scan_into_tree(dir, options);
    app.finish_scan(tree);
    app.start_ui();
    app
}

#[test]
fn render_marks_screen_too_small_below_minimum_size() {
    let dir = temp_app_dir("too_small");
    let mut app = app_with_scanned_dir(&dir, 40, 10);
    app.render();
    assert!(matches!(app.ui_mode, UiMode::ScreenTooSmall));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn enter_selected_enters_subfolder() {
    let dir = temp_app_dir("enter_subfolder");
    let sub = dir.join("sub");
    fs::create_dir(&sub).expect("create subfolder");
    let mut big_in_sub = File::create(sub.join("large.dat")).expect("create file in sub");
    big_in_sub
        .write_all(&vec![b'x'; 8192])
        .expect("write subfolder data");
    drop(big_in_sub);
    File::create(dir.join("tiny.txt"))
        .expect("create small root file")
        .write_all(b"x")
        .expect("write root file");

    let mut app = app_with_scanned_dir(&dir, 80, 24);
    assert!(
        app.file_tree
            .item_in_current_folder(OsStr::new("sub"))
            .is_some(),
        "scan should register subfolder in tree"
    );
    app.board.move_to_largest_folder();
    let selected = app
        .board
        .currently_selected()
        .expect("a folder tile should be selected");
    assert_eq!(selected.name, OsStr::new("sub"));
    assert_eq!(selected.file_type, libduscape::tiles::FileType::Folder);
    app.handle_enter();

    assert_eq!(app.file_tree.get_current_path(), sub);
    assert_eq!(
        app.file_tree.current_folder_names,
        vec![OsString::from("sub")]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prompt_file_deletion_shows_confirmation() {
    let dir = temp_app_dir("delete_confirm");
    let target = dir.join("remove_me.txt");
    File::create(&target).expect("create file");

    let (tx, _rx) = mpsc::sync_channel(1);
    let mut app = App::new(
        TestBackend::new(80, 24),
        dir.clone(),
        tx,
        Keybinds::default(),
        false,
    );
    let meta = fs::metadata(&target).expect("metadata");
    let mut scanned = DirEntries::new(std::sync::Arc::from(dir.as_path()));
    scanned.push(
        OsStr::new("remove_me.txt"),
        libduscape::EntryMeta {
            size: meta.len(),
            links: 1,
            is_dir: false,
            ..libduscape::EntryMeta::default()
        },
    );
    let mut tree = FileTree::new(Folder::new(&dir), dir.clone());
    tree.add_dir_entries(scanned);
    app.finish_scan(tree);
    app.start_ui();
    let file_index = app
        .board
        .tiles
        .iter()
        .position(|t| t.name == OsStr::new("remove_me.txt"))
        .expect("file tile");
    app.board.set_selected_index(&file_index);
    prompt_delete(&mut app);

    assert!(target.exists(), "file should remain until user confirms");
    assert!(matches!(app.ui_mode, UiMode::DeleteFiles { .. }));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn quit_never_waits_for_room_in_the_event_queue() {
    use crate::messages::{Event, Instruction};
    use ratatui::crossterm::event::{Event as Input, KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};
    let dir = temp_app_dir("quit_full_queues");
    for backlog in [98, 99] {
        let mut app = app_with_scanned_dir(&dir, 80, 24);
        let (events, pending) = mpsc::sync_channel(1);
        app.event_sender = events;
        app.go_up();
        assert!(matches!(
            app.event_sender.try_send(Event::PathError),
            Err(mpsc::TrySendError::Full(_))
        ));
        app.prompt_exit();
        let (send, receive) = mpsc::sync_channel(100);
        let yes = Input::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        send.send(Instruction::Keypress(yes, Instant::now()))
            .unwrap();
        for _ in 0..backlog {
            send.try_send(Instruction::Render).unwrap();
        }

        // Hold the pending event as if the worker were sending two more instructions.
        // The timeout releases the queue if a blocking exit send is reintroduced.
        let (returned, wait) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let result = wait.recv_timeout(Duration::from_secs(3));
            drop(pending);
            result
        });
        app.start(&receive);
        let _ = returned.send(());
        worker.join().unwrap().expect("quit waited for the worker");
        assert!(!app.is_running);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn errors_show_the_configured_dismissal_keys() {
    use crate::config::KeyBinding;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let dir = temp_app_dir("error_keys");
    let mut app = app_with_scanned_dir(&dir, 80, 24);
    app.keybinds.parent = KeyBinding::parse("backspace").unwrap();
    app.keybinds.quit = KeyBinding::char('x');
    for key in [KeyCode::Backspace, KeyCode::Char('x'), KeyCode::Esc] {
        app.ui_mode = UiMode::ErrorMessage("error".into());
        app.render();
        assert!(
            app.display
                .screen_text()
                .join("\n")
                .contains("<BACKSPACE> or <x> to dismiss")
        );
        let evt = Event::Key(KeyEvent::new(key, KeyModifiers::NONE));
        crate::input::handle_keypress_error_message(&evt, &mut app);
        assert!(matches!(app.ui_mode, UiMode::Normal));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reset_ui_mode_from_error_returns_to_normal() {
    let dir = temp_app_dir("reset_mode");
    let mut app = app_with_scanned_dir(&dir, 80, 24);
    app.ui_mode = UiMode::ErrorMessage("oops".into());
    app.reset_ui_mode();
    assert!(matches!(app.ui_mode, UiMode::Normal));
    let _ = fs::remove_dir_all(&dir);
}

/// A folder `big` holding most of the data, a file `loose.txt`, and a smaller folder `small`, each
/// large enough for a tile of its own.
fn app_with_two_folders(name: &str) -> (PathBuf, App<TestBackend>) {
    let dir = temp_app_dir(name);
    for (folder, bytes) in [("big", 64 * 1024), ("small", 16 * 1024)] {
        fs::create_dir(dir.join(folder)).expect("create folder");
        File::create(dir.join(folder).join("data"))
            .expect("create file")
            .write_all(&vec![b'x'; bytes])
            .expect("write file");
    }
    File::create(dir.join("loose.txt"))
        .expect("create file")
        .write_all(&vec![b'x'; 24 * 1024])
        .expect("write file");
    // Wide enough that the treemap, two thirds of it beside the side panel, gives each entry a
    // tile of its own.
    let app = app_with_scanned_dir(&dir, 120, 30);
    (dir, app)
}

/// The middle of the named tile, where a user would click.
fn centre_of(app: &App<TestBackend>, name: &str) -> (u16, u16) {
    let tile = app
        .board
        .tiles
        .iter()
        .find(|tile| tile.name == OsStr::new(name))
        .unwrap_or_else(|| panic!("no tile for {name}"));
    (tile.x + tile.width / 2, tile.y + tile.height / 2)
}

fn selected_name(app: &App<TestBackend>) -> Option<OsString> {
    app.board.currently_selected().map(|tile| tile.name.clone())
}

#[test]
fn a_click_selects_the_tile_under_the_pointer() {
    let (dir, mut app) = app_with_two_folders("click_selects");
    let (column, row) = centre_of(&app, "small");
    app.click(MouseButton::Left, column, row);

    assert_eq!(selected_name(&app), Some(OsString::from("small")));
    assert!(
        app.file_tree.current_folder_names.is_empty(),
        "a single click must not enter the folder"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_double_click_enters_the_folder() {
    let (dir, mut app) = app_with_two_folders("double_click_enters");
    let (column, row) = centre_of(&app, "small");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(200),
    );

    assert_eq!(app.file_tree.get_current_path(), dir.join("small"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn two_slow_clicks_only_select() {
    let (dir, mut app) = app_with_two_folders("slow_clicks");
    let (column, row) = centre_of(&app, "small");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(900),
    );

    assert!(app.file_tree.current_folder_names.is_empty());
    assert_eq!(selected_name(&app), Some(OsString::from("small")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn clicking_the_same_name_in_a_new_folder_is_a_first_click() {
    use ::std::time::{Duration, Instant};
    let dir = temp_app_dir("click_across_folders");
    fs::create_dir_all(dir.join("src/src")).unwrap();
    fs::write(dir.join("src/src/text"), b"text").unwrap();
    let mut app = app_with_scanned_dir(&dir, 180, 50);
    let time = Instant::now();
    let (x, y) = centre_of(&app, "src");
    app.click_at(MouseButton::Left, x, y, time);
    app.handle_enter();
    let (x, y) = centre_of(&app, "src");
    app.click_at(MouseButton::Left, x, y, time + Duration::from_millis(100));
    assert_eq!(app.file_tree.get_current_path(), dir.join("src"));
    assert_eq!(selected_name(&app), Some("src".into()));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn clicking_a_file_after_a_keyboard_range_selects_and_repaints_it() {
    use ::std::time::{Duration, Instant};
    let dir = temp_app_dir("click_after_range");
    fs::write(dir.join("first"), b"first").unwrap();
    fs::write(dir.join("next"), b"next").unwrap();
    let mut app = app_with_scanned_dir(&dir, 180, 50);
    recording(&mut app, &dir);
    let time = Instant::now();
    let (x, y) = list_row_of(&app, "first");
    app.click_at(MouseButton::Left, x, y, time);
    app.extend_selection(1);
    assert_eq!(marked(&app), ["first", "next"]);
    assert!(app.display.screen_text().join("\n").contains("2 marked"));
    app.click_at(MouseButton::Left, x, y, time + Duration::from_millis(100));
    assert!(app.marked.is_empty());
    assert_eq!(delete_targets(&app), ["first"]);
    assert!(!app.display.screen_text().join("\n").contains("2 marked"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn quick_clicks_on_two_tiles_select_the_second() {
    let (dir, mut app) = app_with_two_folders("two_tiles");
    let (small_column, small_row) = centre_of(&app, "small");
    let (big_column, big_row) = centre_of(&app, "big");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, small_column, small_row, start);
    app.click_at(
        MouseButton::Left,
        big_column,
        big_row,
        start + ::std::time::Duration::from_millis(100),
    );

    assert!(app.file_tree.current_folder_names.is_empty());
    assert_eq!(selected_name(&app), Some(OsString::from("big")));
    let _ = fs::remove_dir_all(&dir);
}

/// The press that enters a folder is not the first click of the next double click: a third quick
/// click lands on whatever tile is now under the pointer and only selects it.
#[test]
fn a_third_quick_click_after_entering_only_selects() {
    let (dir, mut app) = app_with_two_folders("third_click");
    let (column, row) = centre_of(&app, "big");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(100),
    );
    assert_eq!(app.file_tree.get_current_path(), dir.join("big"));

    let (column, row) = centre_of(&app, "data");
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(200),
    );
    assert_eq!(app.file_tree.get_current_path(), dir.join("big"));
    assert_eq!(selected_name(&app), Some(OsString::from("data")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_double_click_on_a_file_stays_put() {
    let (dir, mut app) = app_with_two_folders("double_click_file");
    let (column, row) = centre_of(&app, "loose.txt");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(100),
    );

    assert!(app.file_tree.current_folder_names.is_empty());
    assert_eq!(selected_name(&app), Some(OsString::from("loose.txt")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_click_outside_every_tile_changes_nothing() {
    let (dir, mut app) = app_with_two_folders("click_outside");
    let (column, row) = centre_of(&app, "small");
    app.click(MouseButton::Left, column, row);
    app.click(MouseButton::Left, 0, 0); // the title line

    assert_eq!(selected_name(&app), Some(OsString::from("small")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn queued_mouse_presses_use_their_receipt_times_for_double_clicks() {
    use crate::messages::{Instruction, handle_instructions};
    use ::std::time::{Duration, Instant};
    use ratatui::crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};

    for (delay, enter) in [(2000, false), (100, true)] {
        let (dir, mut app) = app_with_two_folders("mouse_event");
        let (column, row) = centre_of(&app, "small");
        let press = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
        let (send, receive) = mpsc::sync_channel(2);
        let start = Instant::now();
        for received in [start, start + Duration::from_millis(delay)] {
            send.send(Instruction::Keypress(press.clone(), received))
                .unwrap();
        }
        // Dispatch one press at a time, both already queued.
        app.is_running = false;
        handle_instructions(&mut app, &receive);
        assert_eq!(selected_name(&app), Some("small".into()));
        handle_instructions(&mut app, &receive);
        let expected = if enter {
            dir.join("small")
        } else {
            dir.clone()
        };
        assert_eq!(app.file_tree.get_current_path(), expected);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn clicks_on_a_row_and_its_tile_are_separate_clicks() {
    use ::std::time::{Duration, Instant};
    let (dir, mut app) = app_with_two_folders("mouse_between_panels");
    let recorder = recording(&mut app, &dir);
    for button in [MouseButton::Left, MouseButton::Right] {
        let start = Instant::now();
        let (x, y) = list_row_of(&app, "small");
        app.click_at(button, x, y, start);
        let (x, y) = centre_of(&app, "small");
        app.click_at(button, x, y, start + Duration::from_millis(100));
        assert_eq!(app.file_tree.get_current_path(), dir);
    }
    assert_eq!(recorder.copied(), ["small", "small"]);
    fs::remove_dir_all(dir).unwrap();
}

/// A double click needs both clicks on the same tile. If the board is laid out again between
/// them — as when the finished tree replaces the scan's outline — a tile at the same index is a
/// different tile, and the second click only selects it.
#[test]
fn a_relayout_between_clicks_is_not_a_double_click() {
    let (dir, mut app) = app_with_two_folders("relayout");
    let (column, row) = centre_of(&app, "small");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    let index = app.board.get_selected_index().expect("selected");
    // Stand in for the relayout: whatever sits at that index now has another name.
    app.board.tiles[index].name = OsString::from("renamed");
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(100),
    );

    assert!(app.file_tree.current_folder_names.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// Collects what the app copies instead of touching the real clipboard.
#[derive(Clone, Default)]
struct Recorder(::std::sync::Arc<::std::sync::Mutex<Vec<String>>>);

impl crate::clipboard::Clipboard for Recorder {
    fn copy(&mut self, text: &str) {
        self.0.lock().expect("recorder").push(text.to_string());
    }
}

impl Recorder {
    fn copied(&self) -> Vec<String> {
        self.0.lock().expect("recorder").clone()
    }
}

/// Record copies, as if duscape had been started from `working_dir`.
fn recording(app: &mut App<TestBackend>, working_dir: &Path) -> Recorder {
    let recorder = Recorder::default();
    app.set_clipboard(Box::new(recorder.clone()));
    app.set_working_dir(Some(working_dir.to_path_buf()));
    recorder
}

fn right_click(app: &mut App<TestBackend>, name: &str, at: ::std::time::Instant) {
    let (column, row) = centre_of(app, name);
    app.click_at(MouseButton::Right, column, row, at);
}

#[test]
fn a_right_click_copies_the_relative_path_and_selects() {
    let (dir, mut app) = app_with_two_folders("right_click");
    let recorder = recording(&mut app, &dir);
    let now = ::std::time::Instant::now();
    right_click(&mut app, "small", now);

    assert_eq!(recorder.copied(), vec!["small".to_string()]);
    assert_eq!(selected_name(&app), Some(OsString::from("small")));
    assert!(
        app.file_tree.current_folder_names.is_empty(),
        "a right click never enters"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_double_right_click_copies_the_absolute_path() {
    let (dir, mut app) = app_with_two_folders("double_right_click");
    let recorder = recording(&mut app, &dir);
    let start = ::std::time::Instant::now();
    right_click(&mut app, "small", start);
    right_click(
        &mut app,
        "small",
        start + ::std::time::Duration::from_millis(150),
    );

    let absolute = libduscape::format::quote_path_for_shell(&dir.join("small"));
    assert_eq!(recorder.copied(), vec!["small".to_string(), absolute]);
    assert!(app.file_tree.current_folder_names.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// Started from the scan root, a relative path inside a folder includes that folder.
#[test]
fn the_relative_path_includes_the_folders_entered() {
    let (dir, mut app) = app_with_two_folders("right_click_nested");
    let recorder = recording(&mut app, &dir);
    app.board.move_to_largest_folder();
    app.handle_enter();
    assert_eq!(app.file_tree.get_current_path(), dir.join("big"));
    right_click(&mut app, "data", ::std::time::Instant::now());

    assert_eq!(
        recorder.copied(),
        vec![quote_path_for_shell(&Path::new("big").join("data"))]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn copied_paths_are_quoted_for_the_shell() {
    let dir = temp_app_dir("right_click_quoting");
    for name in ["it's a file", "-rf"] {
        File::create(dir.join(name))
            .expect("create file")
            .write_all(&[b'x'; 4096])
            .expect("write file");
    }
    let mut app = app_with_scanned_dir(&dir, 80, 24);
    let recorder = recording(&mut app, &dir);
    right_click(&mut app, "it's a file", ::std::time::Instant::now());
    right_click(
        &mut app,
        "-rf",
        ::std::time::Instant::now() + ::std::time::Duration::from_secs(5),
    );

    assert_eq!(
        recorder.copied(),
        vec![
            quote_path_for_shell(Path::new("it's a file")),
            quote_path_for_shell(&Path::new(".").join("-rf"))
        ]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A right click then a left click on one tile is not a double click of either kind.
#[test]
fn mixed_buttons_are_not_a_double_click() {
    let (dir, mut app) = app_with_two_folders("mixed_buttons");
    let recorder = recording(&mut app, &dir);
    let start = ::std::time::Instant::now();
    right_click(&mut app, "small", start);
    let (column, row) = centre_of(&app, "small");
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(100),
    );

    assert!(
        app.file_tree.current_folder_names.is_empty(),
        "did not enter"
    );
    assert_eq!(
        recorder.copied(),
        vec!["small".to_string()],
        "no absolute copy"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The title shows what was copied, then drops it once the flash has run out.
#[test]
fn a_copy_flashes_in_the_title_and_then_expires() {
    let (dir, mut app) = app_with_two_folders("copy_flash");
    let _recorder = recording(&mut app, &dir);
    let now = ::std::time::Instant::now();
    right_click(&mut app, "small", now);

    assert_eq!(
        app.ui_effects.clipboard_flash_at(now),
        Some("relative path: small")
    );
    assert_eq!(
        app.ui_effects
            .clipboard_flash_at(now + ::std::time::Duration::from_secs(3)),
        None
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The case that defines "relative": in `/home/user/foo`, `duscape ../bar/` with `baz` selected
/// copies `../bar/baz` — relative to where the command was run, not to the folder it was given.
#[test]
fn relative_paths_start_from_the_working_directory() {
    let base = temp_app_dir("right_click_cwd");
    let (foo, bar) = (base.join("foo"), base.join("bar"));
    fs::create_dir_all(&foo).expect("create foo");
    fs::create_dir_all(bar.join("baz")).expect("create bar/baz");
    File::create(bar.join("baz").join("data"))
        .expect("create file")
        .write_all(&[b'x'; 8192])
        .expect("write file");
    let mut app = app_with_scanned_dir(&bar, 80, 24);
    let recorder = recording(&mut app, &foo);
    right_click(&mut app, "baz", ::std::time::Instant::now());

    let relative = quote_path_for_shell(&Path::new("..").join("bar").join("baz"));
    assert_eq!(recorder.copied(), vec![relative.clone()]);
    assert_eq!(
        app.ui_effects
            .clipboard_flash_at(::std::time::Instant::now()),
        Some(format!("relative path: {relative}").as_str())
    );
    let _ = fs::remove_dir_all(&base);
}

/// Started from inside the scanned tree, a relative path can climb out of the working directory
/// to a sibling.
#[test]
fn relative_paths_climb_out_of_a_working_directory_inside_the_scan() {
    let (dir, mut app) = app_with_two_folders("right_click_cwd_inside");
    let recorder = recording(&mut app, &dir.join("big"));
    right_click(&mut app, "small", ::std::time::Instant::now());

    assert_eq!(
        recorder.copied(),
        vec![quote_path_for_shell(&Path::new("..").join("small"))]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// With no working directory to start from, a relative copy is the absolute path, and the title
/// says it is absolute rather than claim otherwise.
#[test]
fn an_unknown_working_directory_copies_the_absolute_path() {
    let (dir, mut app) = app_with_two_folders("right_click_no_cwd");
    let recorder = recording(&mut app, &dir);
    app.set_working_dir(None);
    let now = ::std::time::Instant::now();
    right_click(&mut app, "small", now);

    let absolute = libduscape::format::quote_path_for_shell(&dir.join("small"));
    assert_eq!(recorder.copied(), vec![absolute.clone()]);
    assert_eq!(
        app.ui_effects.clipboard_flash_at(now),
        Some(format!("absolute path: {absolute}").as_str())
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The side-panel cell showing `name`'s row, as drawn for the app's current selection.
fn list_row_of(app: &App<TestBackend>, name: &str) -> (u16, u16) {
    use crate::ui::side_panel::{HEADER_ROWS, list_window};
    let panel = app
        .display
        .areas()
        .side_panel
        .expect("wide enough for the side panel");
    let listing = app.board.listing();
    let index = listing
        .iter()
        .position(|entry| entry.name == OsStr::new(name))
        .unwrap_or_else(|| panic!("{name} is not listed"));
    let window = list_window(
        listing.len(),
        app.highlighted_listing_index(),
        usize::from(panel.height - HEADER_ROWS),
    );
    assert!(window.contains(&index), "{name} is scrolled out of view");
    let offset = u16::try_from(index - window.start).expect("row");
    (panel.x + 2, panel.y + HEADER_ROWS + offset)
}

#[test]
fn the_first_frame_after_a_resize_hits_and_confirms_the_row_it_draws() {
    let dir = temp_app_dir("resize_list_target");
    for i in 0..100 {
        fs::write(dir.join(format!("f{i:03}")), vec![0; 1000 - i]).unwrap();
    }
    let mut app = app_with_scanned_dir(&dir, 240, 80);
    let (x, y) = centre_of(&app, "f099");
    app.click(MouseButton::Left, x, y);
    let row = app.display.areas().side_panel.unwrap().y + crate::ui::side_panel::HEADER_ROWS;
    let before = app.side_panel_entry_at(2, row);

    // Until a frame is drawn, the list still uses the old window.
    app.display.resize(80, 20);
    assert_eq!(app.side_panel_entry_at(2, row), before);
    app.reset_ui_mode();
    app.render();

    // The tile is gone, so the list, status and preview must all reflect that.
    let screen = app.display.screen_text();
    assert!(screen[usize::from(row)].starts_with("f000"));
    assert!(!screen[18].contains("f099"));
    assert!(app.preview_key.is_none());
    app.click(MouseButton::Left, 2, row);
    prompt_delete(&mut app);
    let UiMode::DeleteFiles { files, .. } = &app.ui_mode else {
        panic!("expected a delete question");
    };
    assert_eq!(files[0].path_to_file, [OsString::from("f000")]);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn the_terminal_does_not_credit_a_surviving_alias_to_the_volume_sample() {
    let dir = temp_app_dir("terminal-aliased-removal");
    fs::write(dir.join("one"), [1; 8192]).unwrap();
    fs::hard_link(dir.join("one"), dir.join("two")).unwrap();
    let mut app = app_with_scanned_dir(&dir, 100, 30);
    app.file_tree.shown = libduscape::model::SizeKind::Disk;
    let size = app.file_tree.total_sizes().disk;
    app.file_tree.volume_used = Some(size + 1024);
    let file = libduscape::FileToDelete::unconfirmed(&app.file_tree, &["one".into()]).unwrap();
    fs::remove_file(dir.join("one")).unwrap();
    app.remove_file_from_ui(&file);
    assert_eq!(app.file_tree.total_sizes().disk, size);
    assert_eq!(app.file_tree.outside_scan(), Some(1024));
    assert_eq!(app.file_tree.space_freed.disk, size);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_resize_breaks_a_click_pair_even_when_the_same_folder_is_hit() {
    let (dir, mut app) = app_with_two_folders("resize_double_click");
    let (x, y) = list_row_of(&app, "small");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, x, y, start);
    app.display.resize(200, 45);
    app.render();
    let (x, y) = list_row_of(&app, "small");
    let after = |ms| start + ::std::time::Duration::from_millis(ms);
    app.click_at(MouseButton::Left, x, y, after(100));
    assert_eq!(app.file_tree.get_current_path(), dir);
    app.click_at(MouseButton::Left, x, y, after(200));
    assert_eq!(app.file_tree.get_current_path(), dir.join("small"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_click_on_a_list_row_selects_its_tile() {
    let (dir, mut app) = app_with_two_folders("list_click");
    let (column, row) = list_row_of(&app, "small");
    app.click(MouseButton::Left, column, row);

    assert_eq!(selected_name(&app), Some(OsString::from("small")));
    assert!(app.file_tree.current_folder_names.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_double_click_on_a_list_row_enters_the_folder() {
    let (dir, mut app) = app_with_two_folders("list_double_click");
    let (column, row) = list_row_of(&app, "small");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(150),
    );

    assert_eq!(app.file_tree.get_current_path(), dir.join("small"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_right_click_on_a_list_row_copies_its_path() {
    let (dir, mut app) = app_with_two_folders("list_right_click");
    let recorder = recording(&mut app, &dir);
    let (column, row) = list_row_of(&app, "loose.txt");
    app.click(MouseButton::Right, column, row);

    assert_eq!(recorder.copied(), vec!["loose.txt".to_string()]);
    assert_eq!(selected_name(&app), Some(OsString::from("loose.txt")));
    let _ = fs::remove_dir_all(&dir);
}

/// Zoomed in, the largest entry has no tile; its row is still there and can still be entered.
#[test]
fn a_folder_off_the_board_can_be_entered_from_the_list() {
    let (dir, mut app) = app_with_two_folders("list_off_board");
    app.zoom_in();
    assert!(
        !app.board
            .tiles
            .iter()
            .any(|tile| tile.name == OsStr::new("big")),
        "zooming in leaves the largest entry off the board"
    );
    let (column, row) = list_row_of(&app, "big");
    let start = ::std::time::Instant::now();
    app.click_at(MouseButton::Left, column, row, start);
    app.click_at(
        MouseButton::Left,
        column,
        row,
        start + ::std::time::Duration::from_millis(150),
    );

    assert_eq!(app.file_tree.get_current_path(), dir.join("big"));
    let _ = fs::remove_dir_all(&dir);
}

/// Enter on a file opens nothing, so it must leave nothing for Esc to undo: Esc then goes up from
/// the folder as it would have anyway, not back to a stale selection.
#[test]
fn enter_on_a_file_leaves_nothing_to_go_back_to() {
    let (dir, mut app) = app_with_two_folders("enter_file");
    app.switch_focus(); // to the treemap, whose selection Enter then acts on
    let file = app
        .board
        .tiles
        .iter()
        .position(|tile| tile.name == OsStr::new("loose.txt"))
        .expect("file tile");
    app.board.set_selected_index(&file);
    app.handle_enter();

    assert!(app.file_tree.current_folder_names.is_empty(), "not entered");
    assert!(
        app.board.previous_zoom_levels.is_empty(),
        "nothing recorded to go back to"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn listed_name(app: &App<TestBackend>, index: usize) -> OsString {
    app.board.listing()[index].name.clone()
}

fn list_cursor_name(app: &App<TestBackend>) -> Option<OsString> {
    app.highlighted_listing_index()
        .map(|index| listed_name(app, index))
}

#[test]
fn a_click_puts_the_keyboard_on_the_panel_clicked() {
    use super::Focus;
    let (dir, mut app) = app_with_two_folders("focus_follows_click");
    assert_eq!(app.focus(), Focus::List, "the list starts with it");
    let (column, row) = centre_of(&app, "big");
    app.click(MouseButton::Left, column, row);
    assert_eq!(app.focus(), Focus::Treemap);
    let (column, row) = list_row_of(&app, "small");
    app.click(MouseButton::Left, column, row);
    assert_eq!(app.focus(), Focus::List);
    let _ = fs::remove_dir_all(&dir);
}

/// With the list in hand, Up and Down walk the list's order, largest first — not the treemap's
/// geometry — and the treemap's selection follows along.
#[test]
fn up_and_down_in_the_list_walk_its_order() {
    use super::Focus;
    let (dir, mut app) = app_with_two_folders("list_keys");
    assert_eq!(app.focus(), Focus::List);
    assert_eq!(
        list_cursor_name(&app),
        Some(listed_name(&app, 0)),
        "starts at the top"
    );

    for expected in [1, 2, 2] {
        app.move_selected_down();
        assert_eq!(list_cursor_name(&app), Some(listed_name(&app, expected)));
        assert_eq!(
            selected_name(&app),
            Some(listed_name(&app, expected)),
            "tile follows"
        );
    }
    app.move_selected_up();
    assert_eq!(list_cursor_name(&app), Some(listed_name(&app, 1)));
    let _ = fs::remove_dir_all(&dir);
}

/// An entry with no tile can be reached from the list, and the treemap then selects nothing
/// rather than leave some other entry looking selected.
#[test]
fn the_list_reaches_entries_without_a_tile() {
    let (dir, mut app) = app_with_two_folders("list_no_tile");
    app.zoom_in();
    app.jump_list(super::ListJump::Home);
    assert_eq!(list_cursor_name(&app), Some(OsString::from("big")));
    assert_eq!(selected_name(&app), None, "big has no tile while zoomed in");
    assert_eq!(
        app.selected_entry().map(|entry| entry.name),
        Some(OsString::from("big")),
        "but it is the entry in hand"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn page_and_end_keys_jump_through_the_list() {
    use super::ListJump;
    let dir = temp_app_dir("list_jumps");
    for index in 0..60 {
        File::create(dir.join(format!("file{index:02}")))
            .expect("create file")
            .write_all(&vec![b'x'; 1024 * (61 - index)])
            .expect("write file");
    }
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let last = app.board.listing().len() - 1;
    app.jump_list(ListJump::End);
    assert_eq!(app.highlighted_listing_index(), Some(last));
    app.jump_list(ListJump::Home);
    assert_eq!(app.highlighted_listing_index(), Some(0));
    app.jump_list(ListJump::PageDown);
    let page = app.highlighted_listing_index().expect("moved");
    assert!(
        page > 10 && page < last,
        "a page is most of the panel: {page}"
    );
    app.jump_list(ListJump::PageUp);
    assert_eq!(app.highlighted_listing_index(), Some(0));
    let _ = fs::remove_dir_all(&dir);
}

/// Left off the treemap's left edge moves into the list, on the entry that was selected; Right
/// from the list goes back, on the same entry.
#[test]
fn left_off_the_treemap_enters_the_list_and_right_comes_back() {
    use super::Focus;
    let (dir, mut app) = app_with_two_folders("edge_keys");
    app.switch_focus();
    assert_eq!(app.focus(), Focus::Treemap, "starts on the treemap");
    let left_edge = app
        .board
        .tiles
        .iter()
        .map(|tile| tile.x)
        .min()
        .expect("tiles");
    let (index, tile) = app
        .board
        .tiles
        .iter()
        .enumerate()
        .find(|(_, tile)| tile.x == left_edge)
        .map(|(index, tile)| (index, tile.name.clone()))
        .expect("a tile on the left edge");
    app.board.set_selected_index(&index);
    app.move_selected_left();

    assert_eq!(app.focus(), Focus::List);
    assert_eq!(
        list_cursor_name(&app),
        Some(tile),
        "same entry, now in the list"
    );
    app.move_selected_down();
    let below = list_cursor_name(&app).expect("moved");
    app.move_selected_right();
    assert_eq!(app.focus(), Focus::Treemap);
    assert_eq!(
        selected_name(&app),
        Some(below),
        "the treemap takes the list's entry"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Enter and Esc with the list in hand: into the highlighted folder, starting at the top of its
/// list, and back out onto the folder just left.
#[test]
fn enter_and_esc_from_the_list() {
    use super::Focus;
    let (dir, mut app) = app_with_two_folders("list_enter_esc");
    let (column, row) = list_row_of(&app, "small");
    app.click(MouseButton::Left, column, row);
    app.handle_enter();

    assert_eq!(app.file_tree.get_current_path(), dir.join("small"));
    assert_eq!(app.focus(), Focus::List);
    assert_eq!(list_cursor_name(&app), Some(OsString::from("data")));
    app.go_up();
    assert_eq!(app.file_tree.get_current_path(), dir);
    assert_eq!(list_cursor_name(&app), Some(OsString::from("small")));
    let _ = fs::remove_dir_all(&dir);
}

/// `d` with the list in hand offers to delete the list's entry, even one with no tile.
#[test]
fn delete_from_the_list_offers_the_listed_entry() {
    let (dir, mut app) = app_with_two_folders("list_delete");
    app.zoom_in();
    app.jump_list(super::ListJump::Home);
    prompt_delete(&mut app);

    match &app.ui_mode {
        UiMode::DeleteFiles { files, .. } => {
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path_to_file, vec![OsString::from("big")]);
        }
        _ => panic!("expected the delete prompt"),
    }
    assert!(
        dir.join("big").exists(),
        "nothing deleted before confirming"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A terminal too narrow for the panel keeps the keyboard on the treemap, whatever was last
/// focused: arrows must move something that can be seen.
#[test]
fn without_the_panel_the_keyboard_stays_on_the_treemap() {
    use super::Focus;
    let dir = temp_app_dir("narrow_focus");
    File::create(dir.join("a")).expect("create file");
    let app = app_with_scanned_dir(&dir, 79, 24);
    assert_eq!(
        app.focus(),
        Focus::Treemap,
        "the list's default does not apply without it"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The list has the keyboard from the start, its top entry highlighted, and the treemap shows
/// that entry selected.
#[test]
fn the_list_starts_with_the_keyboard_on_its_top_entry() {
    use super::Focus;
    let (dir, mut app) = app_with_two_folders("list_default");
    app.render();
    assert_eq!(app.focus(), Focus::List);
    assert_eq!(app.highlighted_listing_index(), Some(0));
    assert_eq!(selected_name(&app), Some(listed_name(&app, 0)));
    app.move_selected_down();
    assert_eq!(
        app.highlighted_listing_index(),
        Some(1),
        "Down goes to the second row"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn marked(app: &App<TestBackend>) -> Vec<String> {
    app.marked
        .iter()
        .map(|path| path[0].to_string_lossy().into_owned())
        .collect()
}

fn delete_targets(app: &App<TestBackend>) -> Vec<String> {
    app.get_files_to_delete()
        .iter()
        .map(|file| file.path_to_file[0].to_string_lossy().into_owned())
        .collect()
}

#[cfg(unix)]
#[test]
fn control_characters_are_visible_in_the_row_caption_status_and_confirmation() {
    let dir = temp_app_dir("printable_selection");
    fs::write(dir.join("ab\ncd"), [0; 100]).unwrap();
    fs::write(dir.join("abcd"), [0; 60]).unwrap();
    let mut app = app_with_scanned_dir(&dir, 100, 30);
    let (x, row) = list_row_of(&app, "ab\ncd");
    app.click(MouseButton::Left, x, row);
    let screen = app.display.screen_text();
    let caption = app.display.areas().preview.unwrap().y;
    assert!(screen[usize::from(row)].starts_with("ab?cd"));
    assert!(screen[usize::from(caption)].starts_with("ab?cd"));
    assert!(screen[28].contains("SELECTED: ab?cd"));
    assert_eq!(delete_targets(&app), ["ab\ncd"]);
    prompt_delete(&mut app);
    assert!(app.display.screen_text()[15].contains("ab?cd"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_preview_follows_a_lone_mark_after_unmarking_another_file() {
    let dir = temp_app_dir("preview_one_mark");
    fs::create_dir(dir.join("folder")).unwrap();
    fs::write(dir.join("first"), b"first").unwrap();
    fs::write(dir.join("next"), b"next").unwrap();
    for name in ["first", "folder"] {
        let mut app = app_with_scanned_dir(&dir, 180, 50);
        recording(&mut app, &dir);
        for pick in [name, "next", "next"] {
            let (x, y) = list_row_of(&app, pick);
            app.ctrl_click(x, y);
        }
        assert_eq!(selected_name(&app), Some("next".into()));
        assert_eq!(marked(&app), [name]);
        assert_eq!(delete_targets(&app), [name]);
        if name == "folder" {
            assert!(app.preview_caption().starts_with("folder/"));
            assert!(app.preview_target().is_none());
        } else {
            assert!(app.preview_caption().starts_with("first · 5"));
            assert_eq!(app.preview_target().unwrap().path(), dir.join(name));
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_status_names_the_lone_mark_when_zoom_hides_it_and_there_is_no_list() {
    let dir = temp_app_dir("one_mark_status");
    fs::write(dir.join("first"), [0; 256]).unwrap();
    fs::write(dir.join("next"), [0; 192]).unwrap();
    let mut app = app_with_scanned_dir(&dir, 75, 28);
    recording(&mut app, &dir);
    for name in ["first", "next", "next"] {
        let (x, y) = centre_of(&app, name);
        app.ctrl_click(x, y);
    }
    app.ui_effects.clipboard_flash = None;
    app.zoom_in();
    assert!(app.display.areas().side_panel.is_none());
    assert_eq!(selected_name(&app), Some("next".into()));
    assert!(app.display.screen_text()[26].contains("SELECTED: first"));
    assert_eq!(delete_targets(&app), ["first"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn horizontal_moves_drop_old_marks_and_delete_the_highlighted_entry() {
    let (dir, mut app) = app_with_two_folders("horizontal_marks");
    let _recorder = recording(&mut app, &dir);
    let (x, y) = centre_of(&app, "big");
    app.ctrl_click(x, y);
    assert_eq!(marked(&app), ["big"]);
    app.move_selected_right();
    assert!(marked(&app).is_empty());
    assert_eq!(selected_name(&app), Some("small".into()));
    assert_eq!(delete_targets(&app), ["small"]);
    let (x, y) = centre_of(&app, "small");
    app.ctrl_click(x, y);
    assert_eq!(marked(&app), ["small"]);
    app.move_selected_left();
    assert!(marked(&app).is_empty());
    assert_eq!(selected_name(&app), Some("big".into()));
    assert_eq!(delete_targets(&app), ["big"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tab_carries_the_clicked_tile_to_the_list_and_next_ctrl_click() {
    let (dir, mut app) = app_with_two_folders("tab_after_click");
    let _recorder = recording(&mut app, &dir);
    app.move_selected_down();
    assert_eq!(list_cursor_name(&app), Some("loose.txt".into()));
    let (x, y) = centre_of(&app, "big");
    app.click(MouseButton::Left, x, y);
    app.switch_focus();
    assert_eq!(list_cursor_name(&app), Some("big".into()));
    assert_eq!(delete_targets(&app), ["big"]);
    let (x, y) = list_row_of(&app, "small");
    app.ctrl_click(x, y);
    assert_eq!(marked(&app), ["big", "small"]);
    assert_eq!(delete_targets(&app), ["big", "small"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn no_op_keys_and_focus_changes_do_not_choose_an_automatically_placed_row() {
    let (dir, mut app) = app_with_two_folders("left_after_go_up");
    let _recorder = recording(&mut app, &dir);
    let (x, y) = list_row_of(&app, "big");
    app.click(MouseButton::Left, x, y);
    app.handle_enter();
    app.go_up();
    app.move_selected_left();
    app.move_selected_up();
    app.jump_list(super::ListJump::Home);
    app.move_selected_right();
    app.move_selected_left();
    assert_eq!(list_cursor_name(&app), Some("big".into()));
    assert!(!app.cursor_chosen);
    let (x, y) = list_row_of(&app, "small");
    app.ctrl_click(x, y);
    assert_eq!(marked(&app), ["small"]);
    assert_eq!(delete_targets(&app), ["small"]);
    fs::remove_dir_all(dir).unwrap();
}

/// Shift+Down marks from where it started to the cursor and copies them; Shift+Up takes back
/// what it passes over.
#[test]
fn shift_arrows_mark_a_range_and_copy_it() {
    let (dir, mut app) = app_with_two_folders("shift_range");
    let recorder = recording(&mut app, &dir);
    let order: Vec<String> = (0..3)
        .map(|index| listed_name(&app, index).to_string_lossy().into_owned())
        .collect();
    let now = ::std::time::Instant::now();
    app.extend_selection_at(1, now);
    app.extend_selection_at(1, now);
    assert_eq!(marked(&app), order);
    app.extend_selection_at(-1, now);
    assert_eq!(marked(&app), order[..2].to_vec());

    let copied = recorder.copied();
    assert_eq!(copied.last(), Some(&order[..2].join(" ")));
    assert_eq!(copied[1], order.join(" "));
    assert_eq!(
        app.ui_effects.clipboard_flash_at(now),
        Some(format!("2 paths: {}", order[..2].join(" ")).as_str())
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Ctrl+click adds entries from either panel and takes them out again; each change is copied.
/// With nothing chosen yet, the list's default top entry is not swept in.
#[test]
fn ctrl_click_toggles_entries_in_either_panel() {
    let (dir, mut app) = app_with_two_folders("ctrl_click");
    let recorder = recording(&mut app, &dir);
    let now = ::std::time::Instant::now();
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click_at(column, row, now);
    assert_eq!(marked(&app), vec!["small"]);
    let (column, row) = centre_of(&app, "big");
    app.ctrl_click_at(column, row, now);
    assert_eq!(marked(&app), vec!["small", "big"]);
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click_at(column, row, now);
    assert_eq!(marked(&app), vec!["big"]);

    assert_eq!(
        recorder.copied(),
        vec![
            "small".to_string(),
            "small big".to_string(),
            "big".to_string()
        ]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Starting a Ctrl+click selection takes in the entry already chosen, as a file manager does.
#[test]
fn ctrl_click_after_a_click_includes_the_first_entry() {
    let (dir, mut app) = app_with_two_folders("ctrl_after_click");
    let _recorder = recording(&mut app, &dir);
    let (column, row) = list_row_of(&app, "loose.txt");
    app.click(MouseButton::Left, column, row);
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click(column, row);
    assert_eq!(marked(&app), vec!["loose.txt", "small"]);
    let _ = fs::remove_dir_all(&dir);
}

/// A Shift range adds to what Ctrl+click marked, rather than replacing it.
#[test]
fn a_shift_range_keeps_earlier_marks() {
    let (dir, mut app) = app_with_two_folders("shift_after_ctrl");
    let _recorder = recording(&mut app, &dir);
    // Listed largest first: big, loose.txt, small.
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click(column, row);
    let (column, row) = list_row_of(&app, "big");
    app.ctrl_click(column, row);
    assert_eq!(marked(&app), vec!["small", "big"]);
    // From big, Shift+Down takes in loose.txt and keeps what was already marked.
    app.extend_selection(1);
    assert_eq!(marked(&app), vec!["small", "big", "loose.txt"]);
    // Back up again: the range shrinks to big, and small, marked before it, stays.
    app.extend_selection(-1);
    assert_eq!(marked(&app), vec!["small", "big"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn plain_moves_clicks_and_folder_changes_clear_the_marks() {
    let (dir, mut app) = app_with_two_folders("clear_marks");
    let _recorder = recording(&mut app, &dir);
    app.extend_selection(1);
    assert_eq!(app.marked.len(), 2);
    app.move_selected_down();
    assert!(app.marked.is_empty(), "a plain move clears");

    app.extend_selection(1);
    app.jump_list(super::ListJump::Home);
    assert!(app.marked.is_empty(), "a jump is a plain move, and clears");

    app.extend_selection(1);
    let (column, row) = list_row_of(&app, "small");
    app.click(MouseButton::Left, column, row);
    assert!(app.marked.is_empty(), "a plain click clears");

    // `small` is the last entry, so this marks it without moving off it, and Enter opens it.
    app.extend_selection(1);
    assert_eq!(marked(&app), vec!["small"]);
    app.handle_enter();
    assert_eq!(app.file_tree.get_current_path(), dir.join("small"));
    assert!(app.marked.is_empty(), "entering a folder clears");
    let _ = fs::remove_dir_all(&dir);
}

/// With the treemap in hand there is no order for a range to follow: Shift+arrows do nothing.
#[test]
fn shift_arrows_do_nothing_on_the_treemap() {
    let (dir, mut app) = app_with_two_folders("shift_treemap");
    let recorder = recording(&mut app, &dir);
    app.switch_focus();
    app.extend_selection(1);
    assert!(app.marked.is_empty());
    assert!(recorder.copied().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn every_marked_path_is_quoted_on_its_own() {
    let dir = temp_app_dir("marked_quoting");
    for (name, size) in [("my file", 8192), ("it's", 4096)] {
        File::create(dir.join(name))
            .expect("create file")
            .write_all(&vec![b'x'; size])
            .expect("write file");
    }
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let recorder = recording(&mut app, &dir);
    app.extend_selection(1);
    assert_eq!(
        recorder.copied(),
        vec![format!(
            "{} {}",
            quote_path_for_shell(Path::new("my file")),
            quote_path_for_shell(Path::new("it's"))
        )]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The real events: Ctrl+click and Shift+Down through the normal-mode handler.
#[test]
fn ctrl_click_and_shift_arrow_events_reach_the_app() {
    use ratatui::crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
    };
    let (dir, mut app) = app_with_two_folders("modifier_events");
    let _recorder = recording(&mut app, &dir);
    let (column, row) = list_row_of(&app, "loose.txt");
    crate::input::handle_keypress_board(
        &Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::CONTROL,
        }),
        std::time::Instant::now(),
        &mut app,
    );
    assert_eq!(marked(&app), vec!["loose.txt"]);
    crate::input::handle_keypress_board(
        &Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
        std::time::Instant::now(),
        &mut app,
    );
    assert_eq!(marked(&app), vec!["loose.txt", "small"]);
    let _ = fs::remove_dir_all(&dir);
}

/// A Shift+click, where the terminal reports one, marks from the entry in hand to the one
/// clicked, in the listing's order, the list's row or the treemap's tile alike; a further one
/// moves the far end, the anchor staying.
#[test]
fn a_shift_click_marks_the_range_from_the_entry_in_hand() {
    use ratatui::crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
    let (dir, mut app) = app_with_two_folders("shift_click");
    let _recorder = recording(&mut app, &dir);
    let shift_click = |app: &mut App<TestBackend>, (column, row): (u16, u16)| {
        crate::input::handle_keypress_board(
            &Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::SHIFT,
            }),
            std::time::Instant::now(),
            app,
        );
    };
    let (column, row) = list_row_of(&app, "big");
    app.click(MouseButton::Left, column, row);
    let at = list_row_of(&app, "small");
    shift_click(&mut app, at);
    assert_eq!(marked(&app), vec!["big", "loose.txt", "small"]);
    let at = centre_of(&app, "loose.txt");
    shift_click(&mut app, at);
    assert_eq!(marked(&app), vec!["big", "loose.txt"], "shrunk back");
    let (column, row) = list_row_of(&app, "small");
    app.click(MouseButton::Left, column, row);
    assert!(marked(&app).is_empty(), "a plain click starts over");
    let _ = fs::remove_dir_all(&dir);
}

fn press(app: &mut App<TestBackend>, c: char) {
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let evt = Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    match app.ui_mode {
        UiMode::PreparingDelete(_) | UiMode::DeleteFiles { .. } => {
            crate::input::handle_keypress_delete_file_mode(&evt, std::time::Instant::now(), app);
        }
        _ => crate::input::handle_keypress_board(&evt, std::time::Instant::now(), app),
    }
}

/// Hold the worker's reply until the test chooses to deliver it, as the event loop would.
fn prepared_delete(app: &mut App<TestBackend>) -> super::PreparedDelete {
    let (sender, events) = mpsc::sync_channel(1);
    app.event_sender = sender;
    press(app, 'd');
    assert!(matches!(app.ui_mode, UiMode::PreparingDelete(_)));
    let event = events
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let super::Event::DeletePrepared(prepared) = event else {
        panic!("expected the selection check");
    };
    prepared
}

fn prompt_delete(app: &mut App<TestBackend>) {
    let prepared = prepared_delete(app);
    app.delete_prepared(prepared);
}

#[test]
fn deletion_requires_a_press_received_after_this_questions_first_draw() {
    use crate::messages::{Instruction, handle_instructions};
    use ::std::time::{Duration, Instant};
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    let (dir, mut app) = app_with_two_folders("delete_queued_answer");
    let answer = |kind, at| {
        Instruction::Keypress(
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('y'),
                KeyModifiers::NONE,
                kind,
            )),
            at,
        )
    };
    let (send, receive) = mpsc::sync_channel(3);
    // End each trip through the real dispatch loop at the first key.
    app.is_running = false;
    let reply = prepared_delete(&mut app);
    send.send(answer(KeyEventKind::Press, Instant::now()))
        .unwrap();
    send.send(Instruction::DeletePrepared(reply)).unwrap();
    send.send(answer(KeyEventKind::Press, Instant::now()))
        .unwrap();
    handle_instructions(&mut app, &receive);
    assert!(matches!(app.ui_mode, UiMode::PreparingDelete(_)));
    handle_instructions(&mut app, &receive);
    let UiMode::DeleteFiles {
        presented_at: Some(drawn),
        ..
    } = app.ui_mode
    else {
        panic!("the queued key following the worker reply must not answer the question");
    };
    assert!(dir.join("big").exists());
    send.send(answer(KeyEventKind::Press, drawn)).unwrap();
    handle_instructions(&mut app, &receive);
    let fresh = drawn + Duration::from_nanos(1);
    send.send(answer(KeyEventKind::Repeat, fresh)).unwrap();
    handle_instructions(&mut app, &receive);
    assert!(dir.join("big").exists());
    send.send(Instruction::Render).unwrap();
    send.send(answer(KeyEventKind::Press, fresh)).unwrap();
    handle_instructions(&mut app, &receive);
    assert!(matches!(app.ui_mode, UiMode::Normal));
    assert!(!dir.join("big").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn escape_during_preparation_cancels_even_before_the_question_is_drawn() {
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let (dir, mut app) = app_with_two_folders("delete_esc_before_draw");
    let reply = prepared_delete(&mut app);
    crate::input::handle_keypress_delete_file_mode(
        &Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        std::time::Instant::now(),
        &mut app,
    );
    app.delete_prepared(reply);
    assert!(matches!(app.ui_mode, UiMode::Normal));
    assert!(dir.join("big").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_shifted_confirm_works_for_quit_and_only_after_the_deletion_prompt() {
    use crate::config::KeyBinding;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::time::Duration;
    let (dir, mut app) = app_with_two_folders("shifted_confirm");
    app.keybinds.confirm = KeyBinding::parse("shift+y").unwrap();
    let yes = Event::Key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT));
    prompt_delete(&mut app);
    assert!(
        app.display
            .screen_text()
            .join("\n")
            .contains("[shift+y] Delete")
    );
    let UiMode::DeleteFiles {
        presented_at: Some(drawn),
        ..
    } = app.ui_mode
    else {
        panic!("missing confirmation");
    };
    crate::input::handle_keypress_delete_file_mode(&yes, drawn, &mut app);
    assert!(dir.join("big").exists());
    crate::input::handle_keypress_delete_file_mode(&yes, drawn + Duration::from_nanos(1), &mut app);
    assert!(!dir.join("big").exists());
    app.prompt_exit();
    assert!(
        app.display
            .screen_text()
            .join("\n")
            .contains("[shift+y] Quit")
    );
    crate::input::handle_keypress_exiting_mode(&yes, &mut app);
    assert!(!app.is_running);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_remapped_confirm_pressed_during_the_next_draw_is_too_early() {
    use crate::preview::{Graphics, Placement};
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    struct DuringDraw(mpsc::Sender<Instant>);
    impl Graphics for DuringDraw {
        fn prepare(&mut self, _: Option<&Placement>) {
            self.0.send(Instant::now()).unwrap();
        }
        fn show(&mut self, _: Option<Placement>) {}
    }

    let (dir, mut app) = app_with_two_folders("delete_during_draw");
    app.keybinds.confirm = crate::config::KeyBinding::char('n');
    app.keybinds.cancel = crate::config::KeyBinding::char('y');
    prompt_delete(&mut app);
    press(&mut app, 'y');
    assert!(matches!(app.ui_mode, UiMode::Normal));
    let reply = prepared_delete(&mut app);
    let (tx, rx) = mpsc::channel();
    app.graphics = Box::new(DuringDraw(tx));
    app.delete_prepared(reply);
    let n = Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    crate::input::handle_keypress_delete_file_mode(&n, rx.try_recv().unwrap(), &mut app);
    assert!(matches!(app.ui_mode, UiMode::DeleteFiles { .. }));
    assert!(dir.join("big").exists());
    press(&mut app, 'n');
    assert!(!dir.join("big").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn checking_deletion_can_be_cancelled_and_its_late_reply_is_ignored() {
    let (dir, mut app) = app_with_two_folders("delete_cancel_check");
    assert!(app.get_files_to_delete()[0].identity.is_none());
    let old = prepared_delete(&mut app);
    press(&mut app, 'y');
    assert!(matches!(app.ui_mode, UiMode::PreparingDelete(_)));
    assert!(dir.join("big").exists());
    press(&mut app, 'n');
    assert!(matches!(app.ui_mode, UiMode::Normal));
    assert!(old.cancelled.load(std::sync::atomic::Ordering::Relaxed));

    app.move_selected_down();
    let current = prepared_delete(&mut app);
    app.delete_prepared(old);
    assert!(matches!(app.ui_mode, UiMode::PreparingDelete(_)));
    app.delete_prepared(current);
    let UiMode::DeleteFiles { files, .. } = &app.ui_mode else {
        panic!("expected the checked selection");
    };
    assert_eq!(files[0].path_to_file, ["loose.txt"]);
    assert!(matches!(files[0].identity, Some(Ok(_))));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn deletion_during_the_scan_only_shows_a_warning() {
    let (dir, mut app) = app_with_two_folders("delete_warning");
    app.loaded = false;
    app.ui_mode = UiMode::Loading;
    press(&mut app, 'd');
    assert!(matches!(app.ui_mode, UiMode::WarningMessage));
    app.start_ui();
    assert!(matches!(app.ui_mode, UiMode::Normal));
    fs::remove_dir_all(dir).unwrap();
}

/// With entries marked, `d` offers to delete all of them, in the order marked, and `y` does.
#[test]
fn d_deletes_every_marked_entry() {
    let (dir, mut app) = app_with_two_folders("delete_marked");
    let _recorder = recording(&mut app, &dir);
    let before = app.file_tree.get_total_size();
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click(column, row);
    let (column, row) = list_row_of(&app, "loose.txt");
    app.ctrl_click(column, row);
    prompt_delete(&mut app);

    let UiMode::DeleteFiles { files, .. } = &app.ui_mode else {
        panic!("expected the delete prompt");
    };
    let names: Vec<_> = files.iter().map(|file| file.path_to_file.clone()).collect();
    assert_eq!(
        names,
        vec![
            vec![OsString::from("small")],
            vec![OsString::from("loose.txt")]
        ]
    );
    let freed: u128 = files.iter().map(|file| file.size).sum();
    assert!(
        dir.join("small").exists() && dir.join("loose.txt").exists(),
        "not yet"
    );

    press(&mut app, 'y');
    assert!(matches!(app.ui_mode, UiMode::Normal));
    assert!(!dir.join("small").exists());
    assert!(!dir.join("loose.txt").exists());
    assert!(dir.join("big").exists(), "the unmarked entry stays");
    assert_eq!(app.file_tree.space_freed.get(app.file_tree.shown), freed);
    assert_eq!(app.file_tree.get_total_size(), before - freed);
    assert!(app.marked.is_empty());
    assert_eq!(app.board.listing().len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_directory_replacing_a_file_before_the_prompt_is_refused() {
    let (dir, mut app) = app_with_two_folders("delete_stale_kind");
    let (column, row) = list_row_of(&app, "loose.txt");
    app.ctrl_click(column, row);
    let file = dir.join("loose.txt");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    fs::write(file.join("keep"), "contents").unwrap();
    prompt_delete(&mut app);
    let UiMode::ErrorMessage(message) = &app.ui_mode else {
        panic!("a stale selection must never ask for confirmation");
    };
    assert!(message.contains("rescan"));
    assert!(file.join("keep").is_file());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn confirmation_leaves_a_replacement_at_the_selected_name_alone() {
    let (dir, mut app) = app_with_two_folders("delete_replaced_file");
    let _recorder = recording(&mut app, &dir);
    let (column, row) = list_row_of(&app, "loose.txt");
    app.ctrl_click(column, row);
    prompt_delete(&mut app);
    assert!(matches!(app.ui_mode, UiMode::DeleteFiles { .. }));

    fs::rename(dir.join("loose.txt"), dir.join("original.txt")).unwrap();
    fs::write(dir.join("loose.txt"), "replacement").unwrap();
    press(&mut app, 'y');

    assert!(matches!(app.ui_mode, UiMode::ErrorMessage(_)));
    assert_eq!(
        fs::read_to_string(dir.join("loose.txt")).unwrap(),
        "replacement"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cancelling_a_marked_deletion_deletes_nothing() {
    let (dir, mut app) = app_with_two_folders("delete_marked_cancel");
    let _recorder = recording(&mut app, &dir);
    app.extend_selection(1);
    prompt_delete(&mut app);
    press(&mut app, 'n');
    assert!(matches!(app.ui_mode, UiMode::Normal));
    for name in ["big", "loose.txt", "small"] {
        assert!(dir.join(name).exists(), "{name}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// One entry failing does not stop the rest, and the error says what happened; only what was
/// really removed counts as freed.
#[test]
fn a_failure_part_way_deletes_the_rest_and_says_so() {
    let (dir, mut app) = app_with_two_folders("delete_marked_failure");
    let _recorder = recording(&mut app, &dir);
    let (column, row) = list_row_of(&app, "loose.txt");
    app.ctrl_click(column, row);
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click(column, row);
    prompt_delete(&mut app);
    let UiMode::DeleteFiles { files, .. } = app.ui_mode.clone() else {
        panic!("expected the delete prompt");
    };
    let small = files[1].size;
    // Something else removes one of them while the prompt is up.
    fs::remove_file(dir.join("loose.txt")).expect("remove behind the app's back");
    press(&mut app, 'y');

    let UiMode::ErrorMessage(message) = &app.ui_mode else {
        panic!("expected an error, got a different mode");
    };
    assert!(
        message.starts_with("Deleted 1 of 2; loose.txt:"),
        "{message}"
    );
    assert!(!dir.join("small").exists(), "the other was still deleted");
    assert_eq!(app.file_tree.space_freed.get(app.file_tree.shown), small);
    let _ = fs::remove_dir_all(&dir);
}

/// A name that is not UTF-8 is drawn lossily in the prompt rather than crashing the app.
#[cfg(unix)]
#[test]
fn a_non_utf8_name_can_be_offered_for_deletion() {
    use ::std::os::unix::ffi::OsStrExt;
    let dir = temp_app_dir("delete_non_utf8");
    let name = OsStr::from_bytes(b"bad\xffname");
    if File::create(dir.join(name)).is_err() {
        // APFS and some other filesystems refuse names that are not UTF-8.
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    prompt_delete(&mut app);
    assert!(matches!(app.ui_mode, UiMode::DeleteFiles { .. }));
    let _ = fs::remove_dir_all(&dir);
}

/// Where the app put the cursor itself — the top of a folder just entered, the neighbour of what
/// was just deleted — nothing was chosen, and a Ctrl+click selection must not sweep it in.
#[test]
fn ctrl_click_never_sweeps_in_an_entry_nobody_chose() {
    let (dir, mut app) = app_with_two_folders("ctrl_unchosen");
    let _recorder = recording(&mut app, &dir);
    // Delete one entry; the cursor lands on its neighbour without anyone choosing it.
    let (column, row) = list_row_of(&app, "loose.txt");
    app.click(MouseButton::Left, column, row);
    prompt_delete(&mut app);
    press(&mut app, 'y');
    assert!(!dir.join("loose.txt").exists());
    let (column, row) = list_row_of(&app, "big");
    app.ctrl_click(column, row);
    assert_eq!(marked(&app), vec!["big"], "the neighbour was not swept in");

    // Toggling it back off leaves nothing chosen either.
    app.ctrl_click(column, row);
    assert!(app.marked.is_empty());
    let (column, row) = list_row_of(&app, "small");
    app.ctrl_click(column, row);
    assert_eq!(marked(&app), vec!["small"]);
    let _ = fs::remove_dir_all(&dir);
}

/// Remembers every placement the app asks for.
#[derive(Clone, Default)]
struct PictureRecorder(
    ::std::sync::Arc<::std::sync::Mutex<Vec<Option<crate::preview::Placement>>>>,
);

impl crate::preview::Graphics for PictureRecorder {
    fn show(&mut self, placement: Option<crate::preview::Placement>) {
        self.0.lock().expect("recorder").push(placement);
    }
}

impl PictureRecorder {
    fn last(&self) -> Option<Option<crate::preview::Placement>> {
        self.0.lock().expect("recorder").last().cloned()
    }
}

type Answers = ::std::sync::mpsc::Receiver<(u64, crate::preview::Preview)>;

/// Previews on, with answers collected for the test to hand back, as the event loop would.
fn previewing(
    app: &mut App<TestBackend>,
    pictures: crate::preview::Pictures,
) -> (Answers, PictureRecorder) {
    let (sender, answers) = mpsc::channel();
    let sender = ::std::sync::Mutex::new(sender);
    let previewer = crate::preview::Previewer::spawn(move |generation, preview| {
        let _ = sender.lock().expect("sender").send((generation, preview));
    });
    let recorder = PictureRecorder::default();
    app.enable_previews(previewer, pictures, Box::new(recorder.clone()));
    (answers, recorder)
}

fn deliver(app: &mut App<TestBackend>, answers: &Answers) {
    let (generation, preview) = answers
        .recv_timeout(::std::time::Duration::from_secs(10))
        .expect("a preview");
    app.preview_ready(generation, preview);
}

fn preview_fixture(name: &str) -> PathBuf {
    let dir = temp_app_dir(name);
    fs::create_dir(dir.join("folder")).expect("create folder");
    File::create(dir.join("folder").join("inside"))
        .expect("create file")
        .write_all(&vec![b'x'; 64 * 1024])
        .expect("write file");
    fs::write(
        dir.join("readme.txt"),
        "first line\nsecond line\n".repeat(900),
    )
    .expect("write");
    image::RgbImage::from_pixel(800, 450, image::Rgb([200, 30, 30]))
        .save(dir.join("photo.png"))
        .expect("write picture");
    dir
}

/// A text file in hand shows its first lines below the list, under a caption naming it.
#[test]
fn a_text_file_is_previewed_below_the_list() {
    let dir = preview_fixture("preview_text");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (answers, _recorder) = previewing(&mut app, crate::preview::Pictures::Described);
    let (column, row) = list_row_of(&app, "readme.txt");
    app.click(MouseButton::Left, column, row);
    deliver(&mut app, &answers);

    let preview = app.display.areas().preview.expect("room for a preview");
    let screen = app.display.screen_text();
    let caption = &screen[usize::from(preview.y)];
    assert!(caption.starts_with("readme.txt · "), "{caption:?}");
    assert!(screen[usize::from(preview.y) + 1].starts_with("first line"));
    assert!(screen[usize::from(preview.y) + 2].starts_with("second line"));
    let _ = fs::remove_dir_all(&dir);
}

/// A picture is placed in the preview area once read, and taken away when the selection moves
/// to something that is not one.
#[test]
fn a_picture_is_placed_and_taken_away() {
    let dir = preview_fixture("preview_picture");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (answers, recorder) = previewing(&mut app, crate::preview::Pictures::Kitty);
    let (column, row) = list_row_of(&app, "photo.png");
    app.click(MouseButton::Left, column, row);
    deliver(&mut app, &answers);

    let placement = recorder.last().flatten().expect("a picture placed");
    let area = crate::ui::side_panel::picture_area(app.display.areas().preview.expect("preview"));
    assert!(area.contains(ratatui::layout::Position::new(
        placement.column,
        placement.row
    )));
    assert!(placement.column + placement.image.columns <= area.x + area.width);
    assert!(placement.row + placement.image.rows <= area.y + area.height);
    let screen = app.display.screen_text();
    assert!(
        screen[usize::from(area.y) - 1].contains("PNG 800×450"),
        "caption: {:?}",
        screen[usize::from(area.y) - 1]
    );

    let (column, row) = list_row_of(&app, "folder");
    app.click(MouseButton::Left, column, row);
    assert_eq!(recorder.last(), Some(None), "a folder has no picture");
    let _ = fs::remove_dir_all(&dir);
}

/// Without kitty graphics a picture is drawn into the frame in half blocks, and nothing is
/// placed by the terminal.
#[test]
fn without_kitty_a_picture_is_drawn_in_the_frame() {
    let dir = preview_fixture("preview_blocks");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (answers, recorder) = previewing(
        &mut app,
        crate::preview::Pictures::Blocks { true_color: true },
    );
    let (column, row) = list_row_of(&app, "photo.png");
    app.click(MouseButton::Left, column, row);
    deliver(&mut app, &answers);

    assert!(
        matches!(app.preview, crate::preview::Preview::Blocks(_)),
        "{:?}",
        app.preview
    );
    assert_eq!(
        recorder.last(),
        Some(None),
        "nothing for the terminal to place"
    );
    let area = crate::ui::side_panel::picture_area(app.display.areas().preview.expect("preview"));
    let screen = app.display.screen_text();
    assert!(screen[usize::from(area.y)].contains('▀'), "{screen:?}");
    assert!(
        screen[usize::from(area.y) - 1].contains("PNG 800×450"),
        "caption: {:?}",
        screen[usize::from(area.y) - 1]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Sixels, which text drawn over them destroys, are taken away while a dialog is up and put
/// back once it closes.
#[test]
fn a_sixel_picture_makes_way_for_a_dialog() {
    struct Sixels(PictureRecorder);
    impl crate::preview::Graphics for Sixels {
        fn show(&mut self, placement: Option<crate::preview::Placement>) {
            crate::preview::Graphics::show(&mut self.0, placement);
        }
        fn stays_under_text(&self) -> bool {
            false
        }
    }
    let dir = preview_fixture("preview_sixel");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (answers, _) = previewing(&mut app, crate::preview::Pictures::Sixel);
    let recorder = PictureRecorder::default();
    app.graphics = Box::new(Sixels(recorder.clone()));
    let (column, row) = list_row_of(&app, "photo.png");
    app.click(MouseButton::Left, column, row);
    deliver(&mut app, &answers);
    let placed = recorder.last().flatten().expect("a picture placed");
    assert!(placed.image.data.starts_with(b"\x1bP"), "a sixel sequence");

    prompt_delete(&mut app);
    app.render();
    assert!(matches!(app.ui_mode, UiMode::DeleteFiles { .. }));
    assert_eq!(recorder.last(), Some(None), "gone while the dialog is up");
    press(&mut app, 'n');
    app.render();
    assert_eq!(recorder.last(), Some(Some(placed)), "back once it closes");
    let _ = fs::remove_dir_all(&dir);
}

/// Folders and multi-selections are not previewed, and nothing is read for them.
#[test]
fn folders_and_selections_are_not_previewed() {
    use crate::preview::Preview;
    let dir = preview_fixture("preview_none");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (answers, _recorder) = previewing(&mut app, crate::preview::Pictures::Described);
    let (column, row) = list_row_of(&app, "folder");
    app.click(MouseButton::Left, column, row);
    assert_eq!(app.preview, Preview::None);

    app.extend_selection(1);
    assert!(app.marked.len() > 1);
    assert_eq!(app.preview, Preview::None);
    let screen = app.display.screen_text();
    let preview = app.display.areas().preview.expect("preview");
    assert!(
        screen[usize::from(preview.y)].contains("marked"),
        "caption counts them"
    );
    assert!(
        answers
            .recv_timeout(::std::time::Duration::from_millis(300))
            .is_err(),
        "nothing was read"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// An answer to a request the selection has moved past is dropped.
#[test]
fn a_stale_preview_is_dropped() {
    use crate::preview::Preview;
    let dir = preview_fixture("preview_stale");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (_answers, _recorder) = previewing(&mut app, crate::preview::Pictures::Described);
    let (column, row) = list_row_of(&app, "readme.txt");
    app.click(MouseButton::Left, column, row);
    let stale = app.preview_generation;
    let (column, row) = list_row_of(&app, "photo.png");
    app.click(MouseButton::Left, column, row);
    app.preview_ready(stale, Preview::Text(vec!["old".into()]));
    assert_eq!(app.preview, Preview::Loading, "still waiting for the photo");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn preview_does_not_read_a_real_file_replacing_a_virtual_member() {
    use crate::preview::{Pictures, Preview};
    use libduscape::archive::Member;
    let dir = temp_app_dir("preview_replaced_archive");
    let archive = dir.join("books.zip");
    fs::write(&archive, "archive").unwrap();
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let members = [Member::for_test(&["chapter.txt"], 6, false)];
    assert!(
        app.file_tree
            .expand_archive(Path::new("books.zip"), &members)
    );
    app.render_and_update_board();
    fs::remove_file(&archive).unwrap();
    fs::create_dir(&archive).unwrap();
    fs::write(archive.join("chapter.txt"), "replacement").unwrap();
    let (answers, _) = previewing(&mut app, Pictures::Described);
    app.handle_enter();
    assert_eq!(list_cursor_name(&app), Some("chapter.txt".into()));
    deliver(&mut app, &answers);
    assert!(matches!(app.preview, Preview::Info(_)), "{:?}", app.preview);
    fs::remove_dir_all(dir).unwrap();
}

/// Showing the first file asks for its preview once: the request is sized for the cells the
/// frame is drawn with, so drawing that frame does not make it out of date.
#[test]
fn the_first_preview_is_asked_for_once() {
    let dir = preview_fixture("preview_once");
    let mut app = app_with_scanned_dir(&dir, 120, 30);
    let (answers, _recorder) = previewing(&mut app, crate::preview::Pictures::Described);
    let (column, row) = list_row_of(&app, "readme.txt");
    app.click(MouseButton::Left, column, row);
    let asked = app.preview_generation;
    app.render();
    app.render();
    assert_eq!(app.preview_generation, asked, "no second request");
    deliver(&mut app, &answers);
    assert!(matches!(app.preview, crate::preview::Preview::Text(_)));
    let _ = fs::remove_dir_all(&dir);
}

mod rescans {
    use super::*;
    use crate::app::Focus;
    use ::std::sync::Arc;
    use ::std::sync::atomic::AtomicBool;
    use ::std::time::{Duration, Instant};
    use duscape_scan::rescan::{Outcome, Rescanner};

    fn write(path: &Path, bytes: usize) {
        File::create(path)
            .expect("create file")
            .write_all(&vec![b'x'; bytes])
            .expect("write file");
    }

    /// An app over `dir` whose rescans report on the returned channel instead of to a thread.
    fn app_with_rescans(dir: &Path) -> (App<TestBackend>, mpsc::Receiver<(u64, Outcome)>) {
        let mut app = app_with_scanned_dir(dir, 100, 30);
        let (tx, rx) = mpsc::channel();
        let tx = ::std::sync::Mutex::new(tx);
        app.enable_rescans(Rescanner::new(
            ScanOptions {
                parallel: false,
                show_apparent_size: true,
                ..ScanOptions::default()
            },
            Arc::new(AtomicBool::new(true)),
            move |id, outcome| {
                let _ = tx.lock().unwrap().send((id, outcome));
            },
        ));
        app.render();
        (app, rx)
    }

    fn finish(app: &mut App<TestBackend>, rx: &mpsc::Receiver<(u64, Outcome)>) {
        let (id, outcome) = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the rescan reports back");
        app.rescan_done(id, outcome);
    }

    fn size_of(app: &App<TestBackend>, name: &str) -> u128 {
        app.file_tree
            .item_in_current_folder(OsStr::new(name))
            .expect("entry is in the tree")
            .size(app.file_tree.shown)
    }

    #[test]
    fn r_rescans_the_lone_mark_even_when_the_cursor_is_on_another_folder() {
        let dir = temp_app_dir("one_mark_rescan");
        for (folder, bytes) in [("big", 100), ("small", 50)] {
            fs::create_dir(dir.join(folder)).unwrap();
            write(&dir.join(folder).join("data"), bytes);
        }
        let (mut app, rx) = app_with_rescans(&dir);
        recording(&mut app, &dir);
        for name in ["big", "small", "small"] {
            let (x, y) = list_row_of(&app, name);
            app.ctrl_click(x, y);
        }
        assert_eq!(selected_name(&app), Some("small".into()));
        assert_eq!(delete_targets(&app), ["big"]);
        for name in ["big", "small"] {
            write(&dir.join(name).join("extra"), 20);
        }

        press(&mut app, 'r');
        finish(&mut app, &rx);
        assert!(app.file_tree.contains_path(&["big".into(), "extra".into()]));
        assert!(
            !app.file_tree
                .contains_path(&["small".into(), "extra".into()])
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn r_rescans_the_selected_folder() {
        let dir = temp_app_dir("rescan_selected");
        fs::create_dir(dir.join("sub")).unwrap();
        write(&dir.join("sub/a"), 1000);
        write(&dir.join("small"), 10);
        let (mut app, rx) = app_with_rescans(&dir);
        assert_eq!(size_of(&app, "sub"), 1000);

        write(&dir.join("sub/b"), 3000);
        write(&dir.join("unseen"), 50);
        // The list's top row, the largest entry, is in hand.
        app.rescan_selected();
        assert!(
            app.ui_effects.rescanning.as_deref() == Some("sub"),
            "{:?}",
            app.ui_effects.rescanning
        );
        finish(&mut app, &rx);
        assert!(app.ui_effects.rescanning.is_none());
        assert_eq!(size_of(&app, "sub"), 4000);
        assert_eq!(app.file_tree.get_total_size(), 4010);
        // Only the folder was scanned again.
        assert!(
            app.file_tree
                .item_in_current_folder(OsStr::new("unseen"))
                .is_none()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_r_rescans_everything() {
        let dir = temp_app_dir("rescan_all");
        write(&dir.join("a"), 100);
        let (mut app, rx) = app_with_rescans(&dir);
        write(&dir.join("b"), 200);
        fs::remove_file(dir.join("a")).unwrap();
        app.rescan_all();
        finish(&mut app, &rx);
        assert_eq!(app.file_tree.get_total_size(), 200);
        assert!(app.board.listing().iter().any(|entry| entry.name == "b"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rescan_clears_the_preview_when_the_file_gives_way_to_a_folder() {
        use crate::preview::{Pictures, Preview};

        let dir = temp_app_dir("rescan_folder_preview");
        fs::create_dir(dir.join("folder")).unwrap();
        write(&dir.join("folder/inside"), 50);
        fs::write(dir.join("report.txt"), "old contents").unwrap();
        let (mut app, rx) = app_with_rescans(&dir);
        let (answers, _recorder) = previewing(&mut app, Pictures::Described);
        let (column, row) = list_row_of(&app, "report.txt");
        app.click(MouseButton::Left, column, row);
        deliver(&mut app, &answers);
        assert!(matches!(app.preview, Preview::Text(_)));
        let stale = app.preview_generation;

        fs::remove_file(dir.join("report.txt")).unwrap();
        app.rescan_all();
        finish(&mut app, &rx);
        assert_eq!(app.selected_entry().unwrap().name, "folder");
        assert_eq!(app.preview, Preview::None);
        app.preview_ready(stale, Preview::Text(vec!["late".into()]));
        assert_eq!(app.preview, Preview::None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rescan_supersedes_a_pending_delete_check() {
        let dir = temp_app_dir("rescan_pending_delete");
        write(&dir.join("first"), 30);
        write(&dir.join("kept"), 20);
        let (mut app, rx) = app_with_rescans(&dir);
        let checked = prepared_delete(&mut app);
        fs::remove_file(dir.join("first")).unwrap();
        app.rescan_all();
        finish(&mut app, &rx);
        app.delete_prepared(checked);
        assert!(matches!(app.ui_mode, UiMode::Normal));
        assert_eq!(app.selected_entry().unwrap().name, "kept");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rescan_drops_vanished_marks_and_starts_the_next_range_at_the_new_cursor() {
        let dir = temp_app_dir("rescan_missing_marks");
        write(&dir.join("first"), 40);
        write(&dir.join("second"), 30);
        write(&dir.join("kept"), 20);
        write(&dir.join("last"), 10);
        let (mut app, rx) = app_with_rescans(&dir);
        let _recorder = recording(&mut app, &dir);
        let (column, row) = list_row_of(&app, "first");
        app.click(MouseButton::Left, column, row);
        app.extend_selection(1);
        assert_eq!(marked(&app), ["first", "second"]);

        fs::remove_file(dir.join("first")).unwrap();
        fs::remove_file(dir.join("second")).unwrap();
        app.rescan_all();
        finish(&mut app, &rx);
        assert!(app.marked.is_empty());
        assert!(!app.cursor_chosen);
        assert_eq!(app.selected_entry().unwrap().name, "kept");
        assert_eq!(app.get_files_to_delete()[0].path_to_file, ["kept"]);
        app.extend_selection(1);
        assert_eq!(marked(&app), ["kept", "last"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rescan_also_prunes_the_marks_saved_before_a_shift_range() {
        let dir = temp_app_dir("rescan_range_base");
        write(&dir.join("first"), 30);
        write(&dir.join("second"), 20);
        write(&dir.join("gone"), 10);
        let (mut app, rx) = app_with_rescans(&dir);
        let _recorder = recording(&mut app, &dir);
        for name in ["gone", "first"] {
            let (column, row) = list_row_of(&app, name);
            app.ctrl_click(column, row);
        }
        app.extend_selection(1);
        assert_eq!(marked(&app), ["gone", "first", "second"]);

        fs::remove_file(dir.join("gone")).unwrap();
        app.rescan_all();
        finish(&mut app, &rx);
        assert_eq!(marked(&app), ["first", "second"]);
        app.extend_selection(-1);
        assert_eq!(marked(&app), ["first"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replacing_an_archive_with_a_folder_drops_member_marks_and_shift_state() {
        use libduscape::archive::Member;
        let dir = temp_app_dir("rescan_archive_marks");
        let archive = dir.join("books.zip");
        write(&archive, 100);
        let (mut app, rx) = app_with_rescans(&dir);
        let _recorder = recording(&mut app, &dir);
        let members = [
            Member::for_test(&["one"], 20, false),
            Member::for_test(&["two"], 10, false),
        ];
        assert!(
            app.file_tree
                .expand_archive(Path::new("books.zip"), &members)
        );
        app.render_and_update_board();
        app.handle_enter();
        let (x, y) = list_row_of(&app, "one");
        app.ctrl_click(x, y);
        app.extend_selection(1);
        assert_eq!(marked(&app), ["one", "two"]);
        assert!(
            app.get_files_to_delete()
                .iter()
                .all(|file| file.inside_archive)
        );
        fs::remove_file(&archive).unwrap();
        fs::create_dir(&archive).unwrap();
        write(&archive.join("one"), 20);
        write(&archive.join("two"), 10);
        write(&archive.join("other"), 40);
        app.rescan_all();
        finish(&mut app, &rx);
        assert_eq!(app.file_tree.get_current_path(), archive);
        assert!(app.marked.is_empty());
        assert!(app.mark_range.is_none());
        assert!(!app.cursor_chosen);
        assert!(app.get_files_to_delete().is_empty());
        assert!(app.selected_entry().is_none());
        app.move_selected_down();
        assert_eq!(
            app.get_files_to_delete()[0].path_to_file,
            ["books.zip", "other"]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_with_the_same_size_loses_its_mark() {
        let dir = temp_app_dir("rescan_same_kind");
        write(&dir.join("only"), 30);
        let (mut app, rx) = app_with_rescans(&dir);
        let _recorder = recording(&mut app, &dir);
        let (x, y) = list_row_of(&app, "only");
        app.ctrl_click(x, y);
        assert_eq!(marked(&app), ["only"]);
        fs::rename(dir.join("only"), dir.join("previous")).unwrap();
        write(&dir.join("only"), 30);
        app.rescan_all();
        finish(&mut app, &rx);
        assert!(app.marked.is_empty());
        assert!(app.get_files_to_delete().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_same_name_directory_replacing_a_marked_file_requires_a_new_choice() {
        let dir = temp_app_dir("rescan_marked_file_replaced");
        write(&dir.join("only"), 30);
        let (mut app, rx) = app_with_rescans(&dir);
        let _recorder = recording(&mut app, &dir);
        let (x, y) = list_row_of(&app, "only");
        app.ctrl_click(x, y);
        app.extend_selection(1);
        assert_eq!(marked(&app), ["only"]);
        fs::remove_file(dir.join("only")).unwrap();
        fs::create_dir(dir.join("only")).unwrap();
        write(&dir.join("only/data"), 30);
        app.rescan_all();
        finish(&mut app, &rx);
        assert!(app.mark_range.is_none());
        assert!(app.marked.is_empty());
        assert!(app.get_files_to_delete().is_empty());
        app.move_selected_down();
        assert_eq!(delete_targets(&app), ["only"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_same_name_kind_change_cannot_restore_a_saved_mark() {
        let dir = temp_app_dir("rescan_changed_kind");
        write(&dir.join("first"), 30);
        write(&dir.join("second"), 20);
        write(&dir.join("changed"), 10);
        let (mut app, rx) = app_with_rescans(&dir);
        let _recorder = recording(&mut app, &dir);
        for name in ["changed", "first"] {
            let (x, y) = list_row_of(&app, name);
            app.ctrl_click(x, y);
        }
        app.extend_selection(1);
        assert_eq!(marked(&app), ["changed", "first", "second"]);
        fs::remove_file(dir.join("changed")).unwrap();
        fs::create_dir(dir.join("changed")).unwrap();
        write(&dir.join("changed/data"), 10);
        app.rescan_all();
        finish(&mut app, &rx);
        assert_eq!(marked(&app), ["first", "second"]);
        app.extend_selection(-1);
        assert_eq!(delete_targets(&app), ["first"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_whole_rescan_keeps_the_selected_tile_when_sizes_reorder_it() {
        let dir = temp_app_dir("rescan_tile_selection");
        write(&dir.join("a"), 2000);
        write(&dir.join("b"), 1000);
        let (mut app, rx) = app_with_rescans(&dir);
        app.focus = Focus::Treemap;
        let selected = app
            .board
            .tiles
            .iter()
            .position(|tile| tile.name == "a")
            .unwrap();
        app.board.set_selected_index(&selected);

        write(&dir.join("b"), 3000);
        app.rescan_all();
        finish(&mut app, &rx);

        assert_ne!(app.board.get_selected_index(), Some(selected));
        assert_eq!(app.board.currently_selected().unwrap().name, "a");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rescanned_folder_gone_from_disk_is_left() {
        let dir = temp_app_dir("rescan_gone");
        fs::create_dir(dir.join("sub")).unwrap();
        write(&dir.join("sub/a"), 1000);
        write(&dir.join("other"), 10);
        let (mut app, rx) = app_with_rescans(&dir);
        app.handle_enter();
        assert_eq!(
            app.file_tree.current_folder_names,
            vec![OsString::from("sub")]
        );

        fs::remove_dir_all(dir.join("sub")).unwrap();
        // A file is in hand, so the folder shown is rescanned.
        app.rescan_selected();
        finish(&mut app, &rx);
        assert!(app.file_tree.current_folder_names.is_empty());
        assert_eq!(app.file_tree.get_total_size(), 10);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rescan_covered_by_one_under_way_is_not_started_and_one_it_covers_is_stopped() {
        let dir = temp_app_dir("rescan_covered");
        fs::create_dir(dir.join("sub")).unwrap();
        write(&dir.join("sub/a"), 1000);
        let (mut app, rx) = app_with_rescans(&dir);
        app.rescan_selected();
        app.rescan_selected();
        assert_eq!(app.rescans.len(), 1);
        app.rescan_all();
        assert_eq!(app.rescans.len(), 1);
        assert!(app.rescans.iter().all(|(_, relative)| relative.is_empty()));
        // Whatever the stopped one reports is dropped; the whole-tree one lands.
        while !app.rescans.is_empty() {
            finish(&mut app, &rx);
        }
        assert_eq!(app.file_tree.get_total_size(), 1000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_whole_rescan_that_moves_the_user_to_the_root_forgets_the_old_folders_marks() {
        let dir = temp_app_dir("rescan_moves_to_root");
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        write(&dir.join("sub/deep/a"), 1000);
        write(&dir.join("sub/b"), 500);
        write(&dir.join("other"), 10);
        let (mut app, rx) = app_with_rescans(&dir);
        app.handle_enter();
        assert_eq!(
            app.file_tree.current_folder_names,
            vec![OsString::from("sub")]
        );
        app.extend_selection(1);
        assert!(!app.marked.is_empty());

        fs::remove_dir_all(dir.join("sub")).unwrap();
        app.rescan_all();
        finish(&mut app, &rx);
        assert!(app.file_tree.current_folder_names.is_empty());
        assert!(
            app.marked.is_empty(),
            "marks named entries of a folder that is gone"
        );
        assert!(app.board.previous_zoom_levels.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_during_a_rescan_of_its_folder_starts_the_rescan_again() {
        let dir = temp_app_dir("delete_during_rescan");
        fs::create_dir(dir.join("sub")).unwrap();
        write(&dir.join("sub/doomed"), 3000);
        write(&dir.join("sub/kept"), 1000);
        let (mut app, rx) = app_with_rescans(&dir);
        app.rescan_selected();
        let first = app.rescans.iter().next().map(|(id, _)| id);
        // Delete sub/doomed while the rescan may already have listed it.
        app.handle_enter();
        let doomed = app
            .board
            .listing()
            .iter()
            .position(|entry| entry.name == "doomed")
            .unwrap();
        app.jump_list(crate::app::ListJump::Home);
        for _ in 0..doomed {
            app.move_selected_down();
        }
        let files = app.get_files_to_delete();
        app.delete_files(&files);
        assert_eq!(app.rescans.len(), 1);
        assert_ne!(
            app.rescans.iter().next().map(|(id, _)| id),
            first,
            "started again after the delete"
        );
        while !app.rescans.is_empty() {
            finish(&mut app, &rx);
        }
        assert!(
            app.file_tree
                .item_in_current_folder(OsStr::new("doomed"))
                .is_none()
        );
        assert_eq!(app.file_tree.get_current_folder_size(), 1000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn help_line_rests_five_quiet_seconds_and_ticks_fast_only_while_sliding() {
        use ::std::sync::atomic::Ordering;
        let dir = temp_app_dir("ticker_idle");
        let mut app = app_with_scanned_dir(&dir, 100, 30);
        let fast = app.ticker_pace();
        let start = app.ui_effects.ticker;
        let now = Instant::now();
        app.last_input = now;
        app.tick_at(now + Duration::from_millis(4900));
        assert_eq!(app.ui_effects.ticker, start);
        assert!(!fast.load(Ordering::Acquire));
        app.tick_at(now + crate::ui::REST);
        assert!(app.ui_effects.ticker.sliding());
        assert!(fast.load(Ordering::Acquire));
        // Done within 100 ms, and back to slow ticks.
        app.tick_at(now + crate::ui::REST + Duration::from_millis(100));
        assert!(!app.ui_effects.ticker.sliding());
        assert!(!fast.load(Ordering::Acquire));
        assert_ne!(app.ui_effects.ticker, start);
        let _ = fs::remove_dir_all(&dir);
    }
}

mod refining {
    use super::*;
    use ::std::sync::Arc;
    use duscape_scan::refine::Found;

    fn found(dir: &Path, name: &str, size: u64) -> Found {
        Found {
            dir: Arc::from(dir),
            files: vec![duscape_scan::refine::FoundFile {
                name: OsString::from(name),
                sizes: libduscape::model::Sizes::new(u128::from(size), u128::from(size)),
                identity: 7,
            }],
        }
    }

    #[test]
    fn findings_are_applied_once_and_stale_or_rescanned_ones_dropped() {
        let dir = temp_app_dir("refine_findings");
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::create_dir_all(dir.join("b")).unwrap();
        fs::write(dir.join("a/one"), vec![1u8; 8192]).unwrap();
        fs::write(dir.join("b/two"), vec![1u8; 8192]).unwrap();
        let mut app = app_with_scanned_dir(&dir, 100, 30);
        // Hold real delivery stopped while we inject the reports in order.
        app.enable_refining(duscape_scan::rescan::Refiner::new(
            1,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            |_, _, _| {},
        ));
        let mut small = duscape_scan::refine::SmallFiles::default();
        for (folder, file) in [("a", "one"), ("b", "two")] {
            let mut listing = libduscape::DirEntries::new(Arc::from(dir.join(folder)));
            listing.push(OsStr::new(file), Default::default());
            listing.later.push(0);
            small.note(&listing);
        }
        app.start_refining(Default::default());
        app.start_refining(small);

        // An older generation's answer is about a tree that has been replaced.
        app.refined(1, vec![found(&dir.join("a"), "one", 8192)], Some(1));
        assert_eq!(app.file_tree.get_total_size(), 16384);
        assert_eq!(app.refiner.as_ref().unwrap().remaining(), Some(2));

        app.refined(2, vec![found(&dir.join("a"), "one", 8192)], Some(1));
        // A folder rescanned since had a second pass of its own.
        app.refiner.as_mut().unwrap().skip(dir.join("b"));
        app.refined(2, vec![found(&dir.join("b"), "two", 8192)], None);
        assert_eq!(app.file_tree.get_total_size(), 16384);
        assert_eq!(app.refiner.as_ref().unwrap().remaining(), None, "finished");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_toggles_between_apparent_and_on_disk_sizes_without_a_scan() {
    let dir = temp_app_dir("toggle_size");
    let sparse = File::create(dir.join("sparse")).unwrap();
    libduscape::os::set_sparse(&sparse);
    sparse.set_len(4 << 20).unwrap();
    drop(sparse);
    fs::write(dir.join("small"), vec![1u8; 10_000]).unwrap();
    let mut app = app_with_scanned_dir(&dir, 100, 30);
    // Apparent to begin with: the sparse file is the larger.
    assert_eq!(app.file_tree.get_total_size(), (4 << 20) + 10_000);
    assert_eq!(app.board.listing()[0].name, "sparse");

    app.toggle_size();
    assert_eq!(app.file_tree.shown, libduscape::model::SizeKind::Disk);
    assert!(app.file_tree.get_total_size() < 4 << 20);
    // On disk the hole takes nothing, so the small file is the larger.
    assert_eq!(app.board.listing()[0].name, "small");
    let title = app.display.screen_text()[0].clone();
    assert!(!title.contains("apparent"), "{title}");

    app.toggle_size();
    assert_eq!(app.file_tree.get_total_size(), (4 << 20) + 10_000);
    let _ = fs::remove_dir_all(&dir);
}

/// `big/` holding `inner/` (two files) and a file, beside `other.bin`: enough room for the
/// nesting in a 120×40 terminal.
fn nested_dir(name: &str) -> PathBuf {
    let dir = temp_app_dir(name);
    let inner = dir.join("big").join("inner");
    fs::create_dir_all(&inner).expect("create inner");
    fs::write(inner.join("alpha.dat"), vec![b'x'; 40_000]).expect("write");
    fs::write(inner.join("beta.dat"), vec![b'x'; 30_000]).expect("write");
    fs::write(dir.join("big").join("gamma.dat"), vec![b'x'; 50_000]).expect("write");
    fs::write(dir.join("other.bin"), vec![b'x'; 60_000]).expect("write");
    dir
}

#[test]
fn folders_show_their_entries_nested_inside_them() {
    let dir = nested_dir("nested");
    let mut app = app_with_scanned_dir(&dir, 120, 40);
    app.render();
    let screen = app.display.screen_text().join("\n");
    for name in [
        "big/",
        "inner/",
        "alpha.dat",
        "beta.dat",
        "gamma.dat",
        "other.bin",
    ] {
        assert!(screen.contains(name), "{name} is drawn:\n{screen}");
    }
    // `big/` is in hand, but the list has the keyboard: the tile is only marked out, as the
    // row is, with no bar. On the treemap it is, in its header row and border, what is inside
    // it drawn as it is.
    let header = |screen: &str| {
        screen
            .lines()
            .find(|line| line.contains("big/ (+"))
            .expect("drawn")
            .to_string()
    };
    assert!(!header(&screen).contains('█'), "no bar:\n{screen}");
    app.switch_focus();
    app.render();
    let screen = app.display.screen_text().join("\n");
    let line = |name: &str| {
        screen
            .lines()
            .find(|line| line.contains(name))
            .expect("drawn")
    };
    assert!(
        line("big/ (+").contains('█'),
        "its header is highlighted:\n{screen}"
    );
    for name in ["inner/", "alpha.dat", "gamma.dat"] {
        assert!(
            !line(name).contains('█'),
            "{name} is not covered:\n{screen}"
        );
    }
    // Each level is a block of its own inside its folder's border, not cut from it.
    assert!(
        screen.contains("│┌"),
        "an inner block's corner beside its folder's border:\n{screen}"
    );
    assert!(screen.contains("┐│"), "and its other corner:\n{screen}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_small_files_corner_is_a_plain_box_marked_with_a_square() {
    let dir = temp_app_dir("small_files_box");
    fs::write(dir.join("big.bin"), vec![b'x'; 400_000]).expect("write");
    for index in 0..40 {
        fs::write(dir.join(format!("tiny{index}.txt")), vec![b'x'; 10]).expect("write");
    }
    let mut app = app_with_scanned_dir(&dir, 120, 40);
    app.render();
    let screen = app.display.screen_text().join("\n");
    assert!(
        app.board.unrenderable_tile_coordinates.is_some(),
        "a corner:\n{screen}"
    );
    assert!(screen.contains('▫'), "marked:\n{screen}");
    assert!(!screen.contains("small files"), "not named:\n{screen}");
    assert!(
        !screen.contains("(x = Small files)"),
        "no legend for an x:\n{screen}"
    );
    let (x, y) = app.board.unrenderable_tile_coordinates.expect("a corner");
    let inside = screen.lines().nth(usize::from(y) + 1).expect("a row");
    assert!(
        !inside
            .chars()
            .skip(usize::from(x) + 1)
            .any(|c| c == 'x' || c == '█'),
        "no fill, whatever tile it lies over:\n{screen}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A folder entered while the scan runs, with nothing to draw yet, is being scanned; once
/// the scan is over, a folder with nothing in it is empty.
#[test]
fn a_folder_entered_during_the_scan_is_being_scanned_not_empty() {
    use ::std::ffi::OsStr;
    use ::std::sync::Arc;

    use libduscape::scan::{DirEntries, DirSummary, EntryMeta};

    let dir = temp_app_dir("scanning_not_empty");
    fs::create_dir_all(dir.join("sub")).expect("mkdir");
    let (tx, _rx) = mpsc::sync_channel(1);
    let mut app = App::new(
        TestBackend::new(100, 30),
        dir.clone(),
        tx,
        Keybinds::default(),
        true,
    );
    // The outline: the root, holding `sub`, which has not been read yet.
    let mut root = DirEntries::new(Arc::from(dir.as_path()));
    root.push(
        OsStr::new("sub"),
        EntryMeta {
            is_dir: true,
            ..EntryMeta::default()
        },
    );
    app.add_scanned_summaries(vec![DirSummary::of(&root)]);
    app.file_tree.enter_folder(OsStr::new("sub"));
    app.render_and_update_board();
    let screen = app.display.screen_text().join("\n");
    assert!(
        screen.contains("Scanning this folder"),
        "while the scan runs: {screen}"
    );
    assert!(!screen.contains("Folder is empty"), "{screen}");

    let options = ScanOptions {
        parallel: false,
        show_apparent_size: true,
        ..ScanOptions::default()
    };
    let (tree, _) = scan_into_tree(&dir, options);
    app.finish_scan(tree);
    app.start_ui();
    // The finished tree takes the outline's place, keeping the user in `sub`.
    app.render_and_update_board();
    let screen = app.display.screen_text().join("\n");
    assert!(
        screen.contains("Folder is empty"),
        "after the scan: {screen}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// What is in hand is an entry, not a place on the board: a relayout moves the tiles under it,
/// and `d` or a Ctrl+click after one must not take whatever came to its place.
mod kept_in_hand {
    use super::*;

    fn tree(root: &Path, files: &[(&str, u64, u64)]) -> FileTree {
        let mut tree = FileTree::new(Folder::new(root), root);
        for (name, size, apparent) in files {
            let meta = libduscape::EntryMeta {
                size: *size,
                apparent: *apparent,
                links: 1,
                ..Default::default()
            };
            tree.add_entry(meta, &root.join(name));
        }
        tree
    }

    /// An app on `files`, each a name, its size on disk and its length, sizes on disk shown.
    fn app_on(name: &str, files: &[(&str, u64, u64)]) -> (App<TestBackend>, PathBuf) {
        let root = temp_app_dir(name);
        let (sender, _) = mpsc::sync_channel(1);
        let backend = TestBackend::new(120, 40);
        let mut app = App::new(backend, root.clone(), sender, Keybinds::default(), false);
        app.finish_scan(tree(&root, files));
        app.start_ui();
        (app, root)
    }

    fn targets(app: &App<TestBackend>) -> Vec<OsString> {
        app.get_files_to_delete()
            .iter()
            .map(|file| file.path_to_file[0].clone())
            .collect()
    }

    #[test]
    fn deleting_every_entry_zoomed_empties_the_board() {
        let dir = temp_app_dir("kept_zoom");
        for name in ["one", "two"] {
            fs::write(dir.join(name), vec![b'x'; 1000]).expect("write");
        }
        let mut app = app_with_scanned_dir(&dir, 120, 40);
        app.zoom_in();
        app.zoom_in();
        assert_eq!(app.board.tiles.len(), 1, "a zoom leaves one on the board");
        app.marked.replace([vec!["one".into()], vec!["two".into()]]);
        let files = app.get_files_to_delete();
        assert_eq!(files.len(), 2);
        app.delete_files(&files);
        assert!(app.board.tiles.is_empty());
        assert!(app.get_files_to_delete().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_other_size_moves_the_tiles_not_the_selection() {
        let files = [("long", 100, 900), ("mid", 300, 300), ("full", 500, 500)];
        let (mut app, root) = app_on("kept_size", &files);
        let (x, y) = centre_of(&app, "long");
        app.click(MouseButton::Left, x, y);
        for _ in 0..2 {
            app.toggle_size();
            assert_eq!(targets(&app), ["long"]);
        }
        app.zoom_in();
        assert_eq!(
            targets(&app),
            ["long"],
            "zoomed, its tile has another index"
        );
        app.reset_zoom();
        assert_eq!(targets(&app), ["long"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn new_sizes_move_the_tiles_not_the_selection() {
        let (mut app, root) = app_on("kept_scan", &[("a", 100, 100), ("b", 90, 90)]);
        let (x, y) = centre_of(&app, "a");
        app.click(MouseButton::Left, x, y);
        app.finish_scan(tree(&root, &[("a", 100, 100), ("b", 900, 900)]));
        app.render_and_update_board();
        assert_eq!(targets(&app), ["a"]);
        // Gone from the folder, it leaves nothing in hand rather than its neighbour.
        app.finish_scan(tree(&root, &[("b", 900, 900), ("c", 5, 5)]));
        app.render_and_update_board();
        assert_eq!(targets(&app), Vec::<OsString>::new());
        let _ = fs::remove_dir_all(&root);
    }

    /// Up from a folder, the folder just left is in hand even where the scan has re-sorted what
    /// is beside it since; and a tree without the folder shown starts at the root with nothing
    /// picked, whatever it has of the same name there.
    #[test]
    fn what_is_in_hand_does_not_follow_to_another_folder() {
        let deep = [("dir/same", 100, 100), ("dir/small", 1, 1), ("z", 50, 50)];
        let (mut app, root) = app_on("kept_folder", &deep);
        let (x, y) = centre_of(&app, "dir");
        app.click(MouseButton::Left, x, y);
        app.enter_selected();
        let resorted = [("dir/same", 100, 100), ("dir/small", 1, 1), ("z", 500, 500)];
        app.finish_scan(tree(&root, &resorted));
        app.render_and_update_board();
        app.go_up();
        assert_eq!(targets(&app), ["dir"]);

        app.enter_selected();
        let (x, y) = centre_of(&app, "same");
        app.click(MouseButton::Left, x, y);
        assert!(app.cursor_chosen);
        app.finish_scan(tree(&root, &[("same", 100, 100), ("z", 500, 500)]));
        app.render_and_update_board();
        assert!(app.file_tree.current_folder_names.is_empty());
        assert!(!app.cursor_chosen);
        assert_eq!(targets(&app), Vec::<OsString>::new());
        assert!(app.board.previous_zoom_levels.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    /// A selection of the whole of a large folder is marked, weighed and drawn in passes over
    /// it, not in one for each mark.
    #[test]
    fn a_range_over_a_large_folder_is_marked_in_one_pass() {
        let names: Vec<String> = (0..20_000).map(|index| format!("f{index:05}")).collect();
        let files: Vec<(&str, u64, u64)> =
            names.iter().map(|name| (name.as_str(), 10, 10)).collect();
        let (mut app, root) = app_on("kept_large", &files);
        let _recorder = recording(&mut app, &root);
        let now = ::std::time::Instant::now();
        app.mark_from(OsStr::new("f00000"), Vec::new(), 19_999, now);
        app.render();
        assert_eq!(targets(&app).len(), 20_000);
        assert_eq!(marked(&app)[..2], ["f00000", "f00001"]);
        assert!(app.preview_caption().starts_with("20,000 marked"));
        let _ = fs::remove_dir_all(&root);
    }
}
