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

/// A bare night folder name like `2026-12-08` resolves inside the configured `out` folder when
/// run from another working directory (issue #523).
#[test]
fn report_and_replay_accept_a_bare_night_name_from_the_out_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let out_dir = tmp.path().join("out");
    let night = out_dir.join("2026-12-08");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&night).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(
        state.join("config.toml"),
        format!("out = {:?}\n", out_dir.to_string_lossy()),
    )
    .unwrap();
    std::fs::write(
        night.join("REPORT.md"),
        "# sleepytoken · night of 2026-12-08\n",
    )
    .unwrap();
    std::fs::write(
        night.join("events.jsonl"),
        "{\"t\":\"2026-12-08T01:00:00+00:00\",\"kind\":\"agent\",\"agent\":\"fake\",\"task\":\"demo\",\"msg\":\"finished\"}\n",
    )
    .unwrap();

    let report = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .current_dir(&elsewhere)
        .env("SLEEPYTOKEN_HOME", &state)
        .env("NO_COLOR", "1")
        .args(["report", "2026-12-08"])
        .output()
        .unwrap();
    assert_eq!(
        report.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report_stdout = String::from_utf8_lossy(&report.stdout);
    assert!(
        report_stdout.contains("# sleepytoken · night of 2026-12-08"),
        "stdout: {report_stdout}"
    );

    let replay = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .current_dir(&elsewhere)
        .env("SLEEPYTOKEN_HOME", &state)
        .env("NO_COLOR", "1")
        .args(["replay", "--seconds", "0", "2026-12-08"])
        .output()
        .unwrap();
    assert_eq!(
        replay.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&replay.stderr)
    );
    let replay_stdout = String::from_utf8_lossy(&replay.stdout);
    assert!(
        replay_stdout.contains("finished"),
        "stdout: {replay_stdout}"
    );
}

/// Before the first night the out folder does not exist either; `report` and `replay` say no
/// night has run yet instead of printing the OS error and the full path (issue #511).
#[test]
fn a_missing_out_folder_reads_as_no_night_yet() {
    let tmp = tempfile::tempdir().unwrap();
    for cmd in ["report", "replay"] {
        let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
            .env("HOME", tmp.path())
            .env("NO_COLOR", "1")
            .arg(cmd)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{cmd}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("no night has run yet"),
            "{cmd} stderr: {stderr}"
        );
        assert!(!stderr.contains("os error"), "{cmd} stderr: {stderr}");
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

/// `--reserve` is named in percent, so `20%` is taken like `20`; a word is still refused.
#[test]
fn reserve_takes_a_percent_sign() {
    let tmp = tempfile::tempdir().unwrap();
    // A stand-in agent, so the dry run does not depend on one being installed (CI has none).
    let agent = if cfg!(windows) {
        r#"["cmd", "/C", "echo", "{prompt}"]"#
    } else {
        r#"["sh", "-c", "true", "{prompt}"]"#
    };
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[sources]\nonly = [\"markdown\"]\n[agents.gemini]\ncommand = {agent}\ndaily_requests = 100\n"
        ),
    )
    .unwrap();
    let run = |value: &str| {
        Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", tmp.path().join("state"))
            .env("HOME", tmp.path())
            .env("NO_COLOR", "1")
            .arg("--config")
            .arg(&config)
            .args(["run", "--dry-run", "--for", "1m", "--reserve", value])
            .output()
            .unwrap()
    };
    let out = run("20%");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("reserve 20%"), "{stdout}");
    let out = run("lots");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not a percent, like 20 or 20%"));
}
