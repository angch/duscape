//! Exercise the public report, including its choice of scan and second pass.
use std::fs;
use std::path::Path;
use std::process::Command;

fn report(root: &Path, flags: &[&str]) -> String {
    let run = Command::new(env!("CARGO_BIN_EXE_duscape"))
        .arg("--issues")
        .args(flags)
        .arg(root)
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    String::from_utf8(run.stdout).unwrap()
}

#[test]
fn zero_depth_reports_root_entries_only() {
    let root = std::env::temp_dir().join(format!("duscape-headless-depth-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("top"), [1; 8192]).unwrap();
    fs::write(root.join("sub/child"), [2; 16384]).unwrap();
    for depth in ["0", "1"] {
        let output = report(&root, &["-a", "--max-depth", depth]);
        assert!(output.contains("Scanned 2 entries, 8.0K,"), "{output}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn issues_reports_the_refined_size_of_small_clones() {
    let Some(base) = std::env::var_os("DUSCAPE_TEST_REFLINK_DIR") else {
        return;
    };
    let root = Path::new(&base).join(format!("duscape-headless-clones-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let file = root.join("data");
    fs::write(&file, [42; 8192]).unwrap();
    fs::File::open(&file).unwrap().sync_all().unwrap();
    assert!(
        Command::new("cp")
            .arg("--reflink=always")
            .arg(&file)
            .arg(root.join("copy"))
            .status()
            .unwrap()
            .success()
    );
    let output = report(&root, &["-a"]);
    assert!(output.contains("Scanned 2 entries, 8.0K,"), "{output}");
    fs::remove_dir_all(root).unwrap();
}
