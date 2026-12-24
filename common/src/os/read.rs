//! Opening files for bounded inspection, without waiting on a FIFO substituted meanwhile.
use std::fs::{File, Metadata};
use std::io;
use std::path::Path;

/// Inspect only regular, locally present files. Check before opening to avoid materializing
/// an iCloud placeholder, and check the opened descriptor because a pathname can be replaced.
/// On Unix O_NONBLOCK prevents a substituted FIFO from waiting for its writer during open.
pub(crate) fn open_regular(path: &Path) -> io::Result<(File, Metadata)> {
    check(&std::fs::metadata(path)?)?;
    open_checked(path)
}

fn open_checked(path: &Path) -> io::Result<(File, Metadata)> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        File::from(rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        )?)
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    check(&metadata)?;
    Ok((file, metadata))
}

fn check(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        // <sys/stat.h>'s SF_DATALESS: reading starts a download. Recheck the descriptor too.
        if metadata.st_flags() & 0x4000_0000 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "in iCloud, not downloaded",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regular_files_keep_their_bytes_and_directories_are_refused() {
        use std::io::Read;
        let dir =
            std::env::temp_dir().join(format!("duscape-inspection-regular-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("file");
        std::fs::write(&path, b"content").unwrap();
        let (mut file, metadata) = open_regular(&path).unwrap();
        assert_eq!(metadata.len(), 7);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"content");
        drop(file);
        assert_eq!(
            open_regular(&dir).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert_eq!(open_regular(&link).unwrap().1.len(), 7);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_replacing_a_prechecked_file_does_not_wait_for_a_writer() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir =
            std::env::temp_dir().join(format!("duscape-inspection-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("changed");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let (sent, answer) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            // Directly exercise the open after a successful pathname precheck: its target may
            // now be this FIFO, with no writer. The descriptor check must reject it promptly.
            let result = open_checked(&path)
                .map(|_| ())
                .map_err(|error| error.kind());
            sent.send(result).unwrap();
        });
        let result = answer.recv_timeout(Duration::from_secs(2));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            result.expect("opening FIFO should not wait"),
            Err(io::ErrorKind::InvalidInput)
        );
        worker.join().unwrap();
    }
}
