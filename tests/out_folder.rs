use std::process::Command;

fn run(root: &std::path::Path, config: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .unwrap()
}

/// `out = ""` names no folder: nights would land in the folder sleepytoken started from, and
/// every session would be skipped as one of its own.
#[test]
fn an_empty_out_folder_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    for value in ["\"\"", "\"  \""] {
        std::fs::write(&config, format!("out = {value}\n")).unwrap();
        for args in [
            &["run", "--dry-run", "--for", "1h"][..],
            &["ideas"][..],
            &["config"][..],
        ] {
            let output = run(root.path(), &config, args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{value} {args:?}: {stderr}");
            assert!(
                stderr.contains("out in config must name a folder"),
                "{value} {args:?}: {stderr}"
            );
        }
    }

    // A folder is a folder.
    std::fs::write(&config, "out = \"~/nights\"\n").unwrap();
    let output = run(root.path(), &config, &["config"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("~/nights"), "{stdout}");
}
