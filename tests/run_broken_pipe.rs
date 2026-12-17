#![cfg(unix)]

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

/// `sleepytoken run | head -1` closes stdout after the first line. The night must
/// go on and write its report; only the printing stops (issue #528).
#[test]
fn run_keeps_going_when_stdout_closes_early() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let out = tmp.path().join("out");
    std::fs::create_dir_all(&home).unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        "[sources]\nonly = [\"markdown\"]\n[agents.fake]\ncommand = [\"sh\", \"-c\", \"while [ ! -e \\\"$GATE\\\" ]; do sleep 0.05; done; touch SPEC.md DONE.md\", \"{prompt}\"]\n",
    )
    .unwrap();

    // The stand-in agent waits for this file, so it cannot finish before stdout is closed.
    let gate = tmp.path().join("gate");

    let mut child = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("GATE", &gate)
        .env("SLEEPYTOKEN_HOME", &home)
        .env("SLEEPYTOKEN_NO_NOTIFY", "1")
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(&config)
        .args(["run", "--agents", "fake", "--for", "3m", "--out"])
        .arg(&out)
        .arg("Add a dark mode toggle")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Read one line, then close our end of the pipe, the same way `head -1` does.
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    drop(stdout);
    std::fs::write(&gate, "").unwrap();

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
    let night = std::fs::read_dir(&out)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(
        night.join("REPORT.md").exists(),
        "no REPORT.md in {night:?}"
    );
}

/// `run --dry-run | head -1` has no night to protect: it must still exit quietly,
/// without a panic from the plain `println!` calls of the dry-run plan.
#[test]
fn dry_run_exits_quietly_when_stdout_closes_early() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        "[sources]\nonly = [\"markdown\"]\n[agents.fake]\ncommand = [\"sh\", \"-c\", \"true\", \"{prompt}\"]\n",
    )
    .unwrap();

    // The read end is closed before the child starts, so its first write fails
    // with a broken pipe on every run, with no timing involved.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);

    let mut child = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", &home)
        .env("SLEEPYTOKEN_NO_NOTIFY", "1")
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(&config)
        .args(["run", "--agents", "fake", "--for", "3m", "--dry-run"])
        .arg("Add a dark mode toggle")
        .stdout(Stdio::from(writer))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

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
