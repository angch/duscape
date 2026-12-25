use ::std::ffi::OsString;
use ::std::io::Write;
use ::std::path::{Path, PathBuf};

use super::{
    Member, archive_of, is_archive_name, member_of, read_index, read_member, read_member_whole,
};

/// One entry for [`zip`]: its name, its bytes, whether deflated, and whether it is marked as
/// UTF-8 (a name in code page 437 is not).
struct Entry<'a> {
    name: &'a [u8],
    data: &'a [u8],
    deflate: bool,
    utf8: bool,
}

fn entry<'a>(name: &'a str, data: &'a [u8], deflate: bool) -> Entry<'a> {
    Entry {
        name: name.as_bytes(),
        data,
        deflate,
        utf8: true,
    }
}

/// A zip of `entries`, after `prefix` (a self-extracting stub's bytes), with `comment` at its
/// end; with `zip64`, its end records are Zip64's (the classic one's fields all 0xFF…).
fn zip(prefix: &[u8], entries: &[Entry], comment: &[u8], zip64: bool) -> Vec<u8> {
    let mut out = prefix.to_vec();
    let mut central = Vec::new();
    for item in entries {
        let packed = if item.deflate {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(item.data).expect("deflate");
            encoder.finish().expect("deflate")
        } else {
            item.data.to_vec()
        };
        let method: u16 = if item.deflate { 8 } else { 0 };
        let flags: u16 = if item.utf8 { 0x0800 } else { 0 };
        // Offsets in a self-extracting archive are from the archive's start, not the file's.
        let header = (out.len() - prefix.len()) as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0]);
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&[0; 8]); // time, date, crc
        out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(item.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(item.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(item.name);
        out.extend_from_slice(&packed);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0]);
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&[0; 8]);
        central.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        central.extend_from_slice(&(item.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(item.name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]); // extra, comment, disk, attributes
        central.extend_from_slice(&header.to_le_bytes());
        central.extend_from_slice(item.name);
    }
    let directory_offset = (out.len() - prefix.len()) as u64;
    out.extend_from_slice(&central);
    let count = entries.len() as u64;
    if zip64 {
        let record = (out.len() - prefix.len()) as u64;
        out.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes());
        out.extend_from_slice(&[45, 0, 45, 0]);
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&(central.len() as u64).to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(record + prefix.len() as u64).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
    }
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    if zip64 {
        out.extend_from_slice(&[0xFF; 4]);
        out.extend_from_slice(&[0xFF; 4]);
        out.extend_from_slice(&[0xFF; 4]);
    } else {
        out.extend_from_slice(&(count as u16).to_le_bytes());
        out.extend_from_slice(&(count as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&(directory_offset as u32).to_le_bytes());
    }
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    out
}

fn temp(name: &str) -> PathBuf {
    let dir = ::std::env::temp_dir().join(format!("duscape_archive_{name}"));
    let _ = ::std::fs::remove_dir_all(&dir);
    ::std::fs::create_dir_all(&dir).expect("create");
    dir
}

fn paths(members: &[Member]) -> Vec<String> {
    members
        .iter()
        .map(|member| member.path.join("/") + if member.is_dir { "/" } else { "" })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn a_same_length_archive_rewrite_does_not_keep_old_disk_charges() {
    use crate::model::{ArchiveContents, FileTree, Folder};
    use crate::scan::EntryMeta;
    use std::fs::{self, File, OpenOptions};
    use std::io::{Seek, SeekFrom};

    let root = temp("archive-allocation");
    let path = root.join("sample.zip");
    let payload = vec![0; 128 * 1024];
    let zip = super::stored_zip(&[("payload", &payload)]);
    for valid in [false, true] {
        fs::write(&path, &zip).unwrap();
        let original = super::Stamp::of(&File::open(&path).unwrap()).unwrap();
        let Some(allocated) = original.allocated else {
            break;
        };
        let tree = || {
            let mut tree = FileTree::new(Folder::new(&root), &root);
            tree.add_entry(
                EntryMeta {
                    size: allocated,
                    apparent: original.len,
                    inode: original.id.1,
                    links: 1,
                    ..Default::default()
                },
                &path,
            );
            tree
        };
        let file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_len(original.len).unwrap();
        if valid {
            let mut file = file;
            let start = 30 + "payload".len();
            let end = start + payload.len();
            file.write_all(&zip[..start]).unwrap();
            file.seek(SeekFrom::Start(end as u64)).unwrap();
            file.write_all(&zip[end..]).unwrap();
            file.sync_all().unwrap();
        }
        let after = super::Stamp::of(&File::open(&path).unwrap()).unwrap();
        assert_eq!((after.id, after.len), (original.id, original.len));
        assert!(after.allocated.unwrap() < allocated);
        let relative = Path::new("sample.zip");
        match ArchiveContents::read_checked(&path) {
            Ok((contents, _)) => {
                assert!(valid);
                assert!(!tree().install_archive(relative, contents));
            }
            Err((_, failure)) => {
                assert!(!valid);
                assert!(tree().archive_changed(relative, failure));
                let mut refreshed = FileTree::new(Folder::new(&root), &root);
                refreshed.add_entry(
                    EntryMeta {
                        size: after.allocated.unwrap(),
                        apparent: after.len,
                        inode: after.id.1,
                        links: 1,
                        ..Default::default()
                    },
                    &path,
                );
                assert!(!refreshed.archive_changed(relative, failure));
            }
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn archives_are_known_by_their_extension_in_any_case() {
    for name in [
        "a.zip",
        "lib.JAR",
        "app.apk",
        "pkg-1.0-py3-none-any.whl",
        "x.nupkg",
    ] {
        assert!(is_archive_name(name.as_bytes()), "{name}");
    }
    for name in [
        "zip",
        ".zip",
        "report.docx",
        "book.epub",
        "a.zip.part",
        "notes.txt",
    ] {
        assert!(!is_archive_name(name.as_bytes()), "{name}");
    }
}

/// The index lists every entry with both sizes, folders as folders, one going up (`..`) left
/// out; an archive's comment and a stub before it are no obstacle.
#[test]
fn the_index_lists_every_entry_with_its_sizes() {
    let text = b"hello hello hello hello hello hello hello\n".repeat(50);
    let bytes = zip(
        b"MZ a self-extracting stub",
        &[
            entry("META-INF/", b"", false),
            entry("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n", false),
            entry("com/example/Main.class", &text, true),
            entry("../evil/../up.txt", b"x", false),
        ],
        b"an archive comment",
        false,
    );
    let dir = temp("index");
    let path = dir.join("app.jar");
    ::std::fs::write(&path, &bytes).expect("write");
    let index = read_index(&path).expect("read");
    assert_eq!(
        paths(&index.members),
        [
            "META-INF/",
            "META-INF/MANIFEST.MF",
            "com/example/Main.class",
        ]
    );
    let class = &index.members[2];
    assert_eq!(class.uncompressed, text.len() as u64);
    assert!(class.compressed < class.uncompressed, "deflated");
    assert_eq!(class.how(), "deflated");
    assert!(!index.truncated);
    // And an entry is unpacked from it, stored or deflated, up to the limit asked.
    let (head, member) = read_member(
        &path,
        &[
            OsString::from("com"),
            OsString::from("example"),
            OsString::from("Main.class"),
        ],
        10,
    )
    .expect("unpacked");
    assert_eq!(head, b"hello hell");
    assert_eq!(member.uncompressed, text.len() as u64);
    let (manifest, _) = read_member(
        &path,
        &[OsString::from("META-INF"), OsString::from("MANIFEST.MF")],
        1024,
    )
    .expect("stored");
    assert_eq!(manifest, b"Manifest-Version: 1.0\n");
    let (whole, _) = read_member_whole(
        &path,
        &[
            OsString::from("com"),
            OsString::from("example"),
            OsString::from("Main.class"),
        ],
        text.len() as u64,
    )
    .expect("unpacked whole");
    assert_eq!(whole, text);
    assert_eq!(
        read_member_whole(
            &path,
            &[
                OsString::from("com"),
                OsString::from("example"),
                OsString::from("Main.class"),
            ],
            (text.len() - 1) as u64,
        )
        .unwrap_err()
        .kind(),
        ::std::io::ErrorKind::InvalidData
    );
    let _ = ::std::fs::remove_dir_all(&dir);
}

/// An archive past 4 GiB or 65,535 entries keeps its index's figures in Zip64's records.
#[test]
fn a_zip64_index_is_read() {
    let bytes = zip(b"", &[entry("big.bin", b"0123456789", false)], b"", true);
    let dir = temp("zip64");
    let path = dir.join("big.zip");
    ::std::fs::write(&path, &bytes).expect("write");
    let index = read_index(&path).expect("read");
    assert_eq!(paths(&index.members), ["big.bin"]);
    let (data, _) = read_member(&path, &[OsString::from("big.bin")], 100).expect("unpacked");
    assert_eq!(data, b"0123456789");
    let _ = ::std::fs::remove_dir_all(&dir);
}

#[test]
fn zip64_is_found_with_classic_counts_or_a_full_length_comment() {
    let dir = temp("zip64_locator");
    let path = dir.join("stream.zip");
    let entries = [entry("note", b"contents", false)];
    // Info-ZIP reading standard input keeps real figures in the classic end record.
    let mut streamed = zip(b"", &entries, b"", true);
    let classic = zip(b"", &entries, b"", false);
    let end = streamed.len() - 22;
    streamed[end..].copy_from_slice(&classic[classic.len() - 22..]);
    let check = |bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(paths(&read_index(&path).unwrap().members), ["note"]);
        let (data, _) = read_member(&path, &["note".into()], 100).unwrap();
        assert_eq!(data, b"contents");
    };
    let launcher = &[b'M'; 32];
    check(&zip(launcher, &entries, b"", true)); // absolute locator
    let long_comment = vec![b'x'; usize::from(u16::MAX)];
    let commented = zip(b"", &entries, &long_comment, true);
    check(&commented);
    check(&[launcher.as_slice(), &commented].concat());

    for prefix in [b"".as_slice(), launcher.as_slice()] {
        for comment in [b"".as_slice(), long_comment.as_slice()] {
            for extension in [
                0,
                8,
                super::MAX_ZIP64_EXTENSION,
                super::MAX_ZIP64_EXTENSION + 1,
            ] {
                // Prepend the launcher after writing, so the locator is payload-relative.
                let mut bytes = [prefix, &streamed].concat();
                let locator = bytes.len() - 22 - 20;
                bytes[locator - 52..locator - 44]
                    .copy_from_slice(&(44 + extension as u64).to_le_bytes());
                if extension != 0 {
                    let mut extra = vec![0; extension];
                    extra[..2].copy_from_slice(&0xbeefu16.to_le_bytes());
                    extra[2..6].copy_from_slice(&((extension - 6) as u32).to_le_bytes());
                    bytes.splice(locator..locator, extra);
                }
                let length = bytes.len() - 2;
                bytes[length..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
                bytes.extend_from_slice(comment);
                if !prefix.is_empty() && extension > super::MAX_ZIP64_EXTENSION {
                    std::fs::write(&path, bytes).unwrap();
                    assert!(read_index(&path).is_err());
                } else {
                    check(&bytes);
                }
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_locator_signature_in_a_classic_entry_comment_is_not_a_zip64_record() {
    let dir = temp("classic_comment");
    let path = dir.join("classic.zip");
    let mut bytes = zip(b"", &[entry("note", b"contents", false)], b"", false);
    let end = bytes.len() - 22;
    let central = end - 46 - "note".len();
    let mut comment = [0; 20];
    comment[..4].copy_from_slice(&super::ZIP64_LOCATOR.to_le_bytes());
    bytes[central + 32..central + 34].copy_from_slice(&20u16.to_le_bytes());
    bytes[end + 12..end + 16].copy_from_slice(&((end - central + 20) as u32).to_le_bytes());
    bytes.splice(end..end, comment);
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(paths(&read_index(&path).unwrap().members), ["note"]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A name the archive does not mark as UTF-8, and that is not, is code page 437's.
#[test]
fn an_old_name_is_read_as_code_page_437() {
    let bytes = zip(
        b"",
        &[Entry {
            name: b"r\x82sum\x82.txt",
            data: b"x",
            deflate: false,
            utf8: false,
        }],
        b"",
        false,
    );
    let dir = temp("cp437");
    let path = dir.join("old.zip");
    ::std::fs::write(&path, &bytes).expect("write");
    assert_eq!(
        paths(&read_index(&path).expect("read").members),
        ["résumé.txt"]
    );
    let _ = ::std::fs::remove_dir_all(&dir);
}

/// What is not a zip says so, and nothing is listed.
#[test]
fn a_file_that_is_no_zip_is_an_error() {
    let dir = temp("not");
    let path = dir.join("fake.zip");
    ::std::fs::write(&path, b"this is not a zip at all, whatever its name").expect("write");
    assert!(read_index(&path).is_err());
    ::std::fs::write(&path, b"").expect("write");
    assert!(read_index(&path).is_err());
    let _ = ::std::fs::remove_dir_all(&dir);
}

/// A path inside an archive is found to be, by the archive above it on disk; the archive itself,
/// a real file and a missing path in a folder are not inside one.
#[test]
fn a_path_inside_an_archive_finds_its_archive() {
    let dir = temp("member_of");
    let archive = dir.join("lib.jar");
    ::std::fs::write(
        &archive,
        zip(b"", &[entry("a/b.txt", b"x", false)], b"", false),
    )
    .expect("write");
    let inside = archive.join("a").join("b.txt");
    assert_eq!(
        member_of(&inside),
        Some((
            archive.clone(),
            vec![OsString::from("a"), OsString::from("b.txt")]
        ))
    );
    assert_eq!(member_of(&archive), None, "the archive itself is on disk");
    assert_eq!(archive_of(&archive), Some(archive.clone()));
    assert_eq!(archive_of(&inside), Some(archive.clone()));
    assert_eq!(member_of(&dir.join("missing.txt")), None, "under a folder");
    let plain = dir.join("plain.txt");
    ::std::fs::write(&plain, b"x").expect("write");
    assert_eq!(
        member_of(&plain.join("x")),
        None,
        "under a file that is no archive"
    );
    assert_eq!(super::on_disk(&inside), archive);
    assert_eq!(super::on_disk(Path::new(&plain)), plain);
    let _ = ::std::fs::remove_dir_all(&dir);
}

/// A name with no place inside the archive's folder is left out: one going up, and on Windows
/// one with a drive (`C:`), which a path joined onto the archive's takes for the drive — a
/// delete of the entry reached it. Empty parts and `.` are dropped, a backslash is a separator.
#[test]
fn a_name_outside_the_archive_is_left_out() {
    let dir = temp("names");
    let path = dir.join("odd.zip");
    let mut entries = vec![
        ("../up.txt", b"x".as_slice()),
        ("a/../../up.txt", b"x"),
        ("./a//b\\c.txt", b"x"),
        ("kept.txt", b"x"),
    ];
    if cfg!(windows) {
        entries.push(("C:/Windows/drive.txt", b"x"));
        entries.push(("a/D:x", b"x"));
    }
    ::std::fs::write(&path, super::stored_zip(&entries)).expect("write");
    let index = read_index(&path).expect("read");
    assert_eq!(paths(&index.members), ["a/b/c.txt", "kept.txt"]);
    let _ = ::std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_index_records_are_errors_not_partial_successes() {
    let bytes = super::stored_zip(&[("a", b"one"), ("b", b"two")]);
    let central: Vec<_> = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(at, signature)| (signature == b"PK\x01\x02").then_some(at))
        .collect();
    let dir = temp("malformed_index");
    let path = dir.join("bad.zip");
    // Broken signature, name, extra and comment lengths, and a missing required Zip64 field.
    for (offset, value) in [
        (central[1], 0),
        (central[1] + 28, 255),
        (central[1] + 30, 255),
        (central[1] + 32, 255),
    ] {
        let mut broken = bytes.clone();
        broken[offset] = value;
        std::fs::write(&path, broken).unwrap();
        assert_eq!(
            read_index(&path).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
    let mut broken = bytes.clone();
    broken[central[1] + 20..central[1] + 24].fill(255);
    std::fs::write(&path, broken).unwrap();
    assert_eq!(
        read_index(&path).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    // The bounded parser reports intentional limits, including when rejected names consume
    // the limit; malformed data must never be confused with this case.
    let end = bytes.len() - 22;
    assert!(super::parse_index(&bytes[central[0]..end], 1, 0, 2).is_err());
    let index = super::parse_index(&bytes[central[0]..end], 2, 0, 1).unwrap();
    assert!(index.truncated);
    assert_eq!(index.members.len(), 1);
    assert!(
        !super::parse_index(&bytes[central[0]..end], 2, 0, 2)
            .unwrap()
            .truncated
    );
    for len in 0..46 {
        assert!(super::parse_index(&bytes[central[0]..central[0] + len], 1, 0, 2).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// An entry nested past `MAX_DEPTH` is left out, and the index says it is not whole; the
/// entries around it are listed, and what follows it is still checked.
#[test]
fn an_entry_nested_past_the_depth_limit_is_left_out_and_said() {
    let deepest = "d/".repeat(super::MAX_DEPTH - 1) + "f";
    let deeper = format!("d/{deepest}");
    let dir = temp("depth");
    let path = dir.join("deep.zip");
    let read = |entries: &[(&str, &[u8])]| {
        ::std::fs::write(&path, super::stored_zip(entries)).expect("write");
        read_index(&path).expect("read")
    };
    let whole = read(&[(&deepest, b"x"), ("after", b"x")]);
    assert_eq!((whole.members.len(), whole.truncated), (2, false));
    let cut = read(&[(&deepest, b"x"), (&deeper, b"x"), ("after", b"x")]);
    assert_eq!(paths(&cut.members), [deepest.as_str(), "after"]);
    assert!(cut.truncated);
    let mut bytes = super::stored_zip(&[(&deeper, b"x")]);
    let end = bytes.len() - 22;
    bytes.splice(end..end, [0; 4]);
    let central = bytes
        .windows(4)
        .position(|at| at == b"PK\x01\x02")
        .expect("an index");
    assert!(super::parse_index(&bytes[central..end + 4], 1, 0, 2).is_err());
    ::std::fs::remove_dir_all(dir).expect("clean up");
}

#[test]
fn the_total_path_component_budget_truncates_the_index() {
    let dir = temp("component_budget");
    let archive = dir.join("many.zip");
    let name = "d/".repeat(super::MAX_DEPTH - 1) + "file";
    let count = super::MAX_COMPONENTS / super::MAX_DEPTH;
    let entries: Vec<_> = (0..=count).map(|_| entry(&name, b"", false)).collect();
    ::std::fs::write(&archive, zip(b"", &entries, b"", false)).unwrap();

    let index = read_index(&archive).unwrap();
    assert!(index.truncated);
    assert_eq!(index.members.len(), count);
    ::std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn an_archive_reader_refuses_a_named_pipe() {
    let dir = temp("named_pipe");
    let pipe = dir.join("pipe.zip");
    assert!(
        ::std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );

    assert_eq!(
        read_index(&pipe).unwrap_err().kind(),
        ::std::io::ErrorKind::InvalidInput
    );
    assert!(read_member(&pipe, &["file".into()], 64).is_err());
    ::std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn archive_symlinks_remain_leaves() {
    let dir = temp("symlink");
    let archive = dir.join("actual.zip");
    let alias = dir.join("alias.zip");
    std::fs::write(&archive, super::stored_zip(&[("inner", b"hello")])).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&archive, &alias).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&archive, &alias) {
        // Creating symlinks requires Developer Mode or a privileged account.
        assert_eq!(error.raw_os_error(), Some(1314));
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    assert!(read_index(&archive).is_ok());
    assert!(read_index(&alias).is_err());
    assert!(read_member(&alias, &["inner".into()], 100).is_err());
    assert_eq!(archive_of(&alias), None);
    assert_eq!(member_of(&alias.join("inner")), None);
    assert_eq!(super::on_disk(&alias), alias);
    assert!(
        crate::os::open_regular(&alias).is_ok(),
        "a plain preview can follow the link"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
