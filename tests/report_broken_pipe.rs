use std::io::Read;
use std::process::{Command, Stdio};

/// `sleepytoken report | head` closes stdout after the first read. The report
/// must stop quietly instead of panicking on the broken pipe (issue #358).
#[test]
fn report_does_not_panic_when_stdout_closes_early() {
    let tmp = tempfile::tempdir().unwrap();
    let night = tmp.path().join("night");
    std::fs::create_dir_all(&night).unwrap();
    std::fs::write(
        night.join("events.jsonl"),
        r#"{"t":"2026-12-14T01:00:00+03:00","kind":"start"}"#.to_string() + "\n",
    )
    .unwrap();

    // Longer than the pipe buffer, so the child is still writing when we close.
    let mut report = String::from("# sleepytoken · night of 2026-12-14\n");
    for i in 0..3000 {
        report.push_str(&format!("- line {i} of a long morning report\n"));
    }
    std::fs::write(night.join("REPORT.md"), report).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
        .env("NO_COLOR", "1")
        .arg("report")
        .arg(&night)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Read a little, then close our end of the pipe, the same way `head` does.
    let mut stdout = child.stdout.take().unwrap();
    let mut buf = [0u8; 64];
    let _ = stdout.read(&mut buf);
    drop(stdout);

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();

    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(status.success(), "{status:?}: {stderr}");
}
