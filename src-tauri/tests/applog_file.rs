//! The desktop log file (idea 41). Its own test binary, because the log
//! file is process-wide and the backend tests expect none.

use myanimerank_lib::applog::{self, FILE_LIMIT, FILE_NAME, OLD_FILE_NAME};

#[test]
fn log_file_is_redacted_rolls_over_and_goes_in_the_bug_report() {
    applog::init();
    let dir = tempfile::tempdir().unwrap();
    applog::set_file_dir(dir.path());
    assert_eq!(applog::file_dir().as_deref(), Some(dir.path()));
    let token = "file-test-secret-token-abcdef0123";
    applog::register_secret(token);
    log::warn!("first line, with {token}");
    log::logger().flush();
    let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert!(text.contains("WARN") && text.contains("first line, with [redacted]"), "{text}");
    assert!(!text.contains(token));

    // Past the limit, the file rolls over to the .old one.
    let filler = "x".repeat(1000);
    for _ in 0..(FILE_LIMIT / 1000 + 5) {
        // Straight into the capture, so the console isn't flooded.
        applog::capture(log::Level::Info, "filler", &filler);
    }
    log::info!("after the rollover");
    log::logger().flush();
    let old = std::fs::metadata(dir.path().join(OLD_FILE_NAME)).unwrap().len();
    assert!(old >= FILE_LIMIT, "{old}");
    let current = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert!(current.contains("after the rollover") && (current.len() as u64) < FILE_LIMIT);

    let zip = applog::bug_report("about", &[token]);
    let text = String::from_utf8_lossy(&zip);
    for name in ["about.txt", "recent.log", OLD_FILE_NAME, FILE_NAME] {
        assert!(text.contains(name), "{name} in the zip");
    }
    assert!(text.contains("first line, with [redacted]"));
    assert!(!text.contains(token));
}
