use std::process::Command;

/// Errors go to stderr, so a script reading `ideas --json` from stdout never gets the error text
/// instead of JSON (issue #71).
#[test]
fn errors_go_to_stderr_and_stdout_stays_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("nope").join("config.toml");
    for args in [&["status"][..], &["ideas", "--json"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
            .env("NO_COLOR", "1")
            .arg("--config")
            .arg(&missing)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            out.stdout.is_empty(),
            "{args:?} printed to stdout: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("no config at"), "{args:?} stderr: {stderr}");
    }
}

/// A mistyped night folder must say the folder is missing, not that the night may still be
/// running (issue #132).
#[test]
fn a_missing_night_folder_is_reported_as_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("2026-12-08-typo");
    for cmd in ["report", "replay"] {
        let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
            .env("NO_COLOR", "1")
            .arg(cmd)
            .arg(&missing)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{cmd}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("no night folder at {}", missing.display())),
            "{cmd} stderr: {stderr}"
        );
    }
}

/// A night folder that exists keeps the messages about a night that may still be running.
#[test]
fn an_existing_night_folder_keeps_the_running_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let night = tmp.path().join("2026-12-08-night");
    std::fs::create_dir_all(&night).unwrap();
    for (cmd, expected) in [
        (
            "report",
            "has no REPORT.md yet (the night may still be running)",
        ),
        ("replay", "has no events"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
            .env("NO_COLOR", "1")
            .arg(cmd)
            .arg(&night)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{cmd}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(expected), "{cmd} stderr: {stderr}");
    }
}

/// `ideas --limit 0` would read every source and show nothing; it is refused before any is read,
/// as `run --max-tasks 0` is.
#[test]
fn ideas_limit_zero_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    for args in [
        &["ideas", "--limit", "0"][..],
        &["ideas", "--limit", "0", "--json"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
            .env("HOME", tmp.path())
            .env("NO_COLOR", "1")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--limit must be at least 1"),
            "{args:?} stderr: {stderr}"
        );
    }
}
