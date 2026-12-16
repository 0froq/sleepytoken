use std::process::Command;

#[test]
fn oversized_run_duration_is_a_cli_error() {
    let root = tempfile::tempdir().unwrap();
    for value in ["18446744073709551615h", "9223372036854775s"] {
        let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", root.path())
            .args(["run", "--dry-run", "--for", value])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{value}: {stderr}");
        assert!(stderr.contains("--for"), "{value}: {stderr}");
        assert!(stdout.is_empty(), "{value}: {stdout}");
        assert!(!stderr.contains("panicked"), "{value}: {stderr}");
    }
}

#[test]
fn for_and_until_together_is_a_usage_error() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .args(["run", "--dry-run", "--for", "1h", "--until", "07:00"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Before, --until was dropped without a word and the night ran for an hour.
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--for") && stderr.contains("--until"),
        "{stderr}"
    );
    assert!(stdout.is_empty(), "{stdout}");
}

#[test]
fn zero_retry_minutes_in_the_config_is_rejected_before_the_night() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(&config, "retry_minutes = 0\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .args([
            "--config",
            config.to_str().unwrap(),
            "run",
            "--dry-run",
            "--for",
            "1h",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("retry_minutes in config must be at least 1"),
        "{stderr}"
    );
}

fn retry_minutes_too_large(args: &[&str]) {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(&config, "retry_minutes = 99999999999999\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .args(["--config", config.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("retry_minutes in config is too large"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn huge_retry_minutes_in_the_config_is_rejected_before_the_night() {
    retry_minutes_too_large(&["run", "--dry-run", "--for", "1h"]);
}

#[test]
fn huge_retry_minutes_in_the_config_is_refused_by_config() {
    retry_minutes_too_large(&["config"]);
}
