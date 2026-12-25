use std::fs;

#[test]
#[ignore = "invoked only as the host's controlled CLI fixture"]
fn controlled_cli_fixture() {
    use std::io::Write;
    // Worktrees are intentionally read-only in the parallel test. Never
    // create files in the source checkout if run directly via --ignored.
    if std::path::Path::new(".git").is_file() {
        println!("managed worktree");
    } else if std::path::Path::new("invocations.txt").is_file() {
        let mut marker = fs::OpenOptions::new()
            .append(true)
            .open("invocations.txt")
            .unwrap();
        marker.write_all(b"1").unwrap();
        let hold = match marker.metadata().unwrap().len() {
            1 => Some("hold-first.fixture"),
            2 => Some("hold-second.fixture"),
            _ => None,
        };
        if let Some(hold) = hold {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while std::path::Path::new(hold).is_file() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing grant replacement"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    if std::path::Path::new("escaped-output.fixture").is_file() {
        // Leave room for libtest's own stdout within the 16 KiB transport cap.
        println!("{}", "<".repeat(16 * 1024 - 512));
    }
    if std::path::Path::new("excess-output.fixture").is_file() {
        println!("{}", "x".repeat(32 * 1024));
    }
    println!("trusted-cli-output </hidden>");
}

#[test]
fn harmless_cli_fixture() {
    println!("actual local result");
}

#[test]
#[ignore = "only spawned by the process supervisor test"]
fn cancellable_fixture() {
    if std::path::Path::new("start-sentinel").is_file() {
        fs::write("invocation-started", b"1").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
}
