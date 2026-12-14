use std::process::Command;

#[test]
fn zero_days_in_the_config_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(&config, "days = 0\n").unwrap();
    for args in [
        &["run", "--dry-run", "--for", "1h"][..],
        &["ideas"][..],
        &["config"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", root.path())
            .env("HOME", root.path())
            .arg("--config")
            .arg(&config)
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(
            stderr.contains("days in config must be at least 1"),
            "{args:?}: {stderr}"
        );
    }
    // One day is a window.
    std::fs::write(&config, "days = 1\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .env("HOME", root.path())
        .arg("--config")
        .arg(&config)
        .arg("config")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("1d window"), "{stdout}");
}
