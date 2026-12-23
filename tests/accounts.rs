use std::process::Command;

fn run(root: &std::path::Path, config: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .unwrap()
}

/// A second account that cannot be run says why in `config` and stops `run`, instead of being
/// left out of the night without a word.
#[test]
fn a_bad_account_is_named_in_config_and_stops_run() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    let dir = root.path().join("work");
    let cases = [
        (
            format!("like = \"clod\"\nconfig_dir = '{}'", dir.display()),
            "[agents.work] like = \"clod\" is not a built-in agent",
        ),
        (
            format!("like = \"gemini\"\nconfig_dir = '{}'", dir.display()),
            "no home folder variable for gemini",
        ),
        (
            format!(
                "like = \"claude\"\nconfig_dir = '{}'\ncommand = [\"claude\", \"-p\", \"{{prompt}}\"]",
                dir.display()
            ),
            "command cannot be used with like",
        ),
        ("like = \"claude\"".to_string(), "needs config_dir"),
    ];
    for (body, expected) in cases {
        std::fs::write(&config, format!("[agents.work]\n{body}\n")).unwrap();
        for args in [&["config"][..], &["run", "--dry-run", "--for", "1h"][..]] {
            let output = run(root.path(), &config, args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(stderr.contains(expected), "{args:?}: {stderr}");
        }
    }
}

#[test]
fn config_shows_an_account_and_a_folder_that_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    let dir = root.path().join("claude-work");
    std::fs::write(
        &config,
        format!(
            "[agents.claude-work]\nlike = \"claude\"\nconfig_dir = '{}'\n",
            dir.display()
        ),
    )
    .unwrap();
    let output = run(root.path(), &config, &["config"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("like claude"), "{stdout}");
    assert!(stdout.contains("config_dir not found"), "{stdout}");
    assert!(!stdout.contains("unknown agent"), "{stdout}");

    std::fs::create_dir(&dir).unwrap();
    let output = run(root.path(), &config, &["config"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(!stdout.contains("config_dir not found"), "{stdout}");
}

/// `status` still lists the other agents, and says why the account is missing.
#[test]
fn status_names_a_rejected_account() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        "[agents.work]\nlike = \"clod\"\nconfig_dir = \"~/.work\"\n",
    )
    .unwrap();
    let output = run(root.path(), &config, &["status"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains("like = \"clod\" is not a built-in agent"),
        "{stdout}"
    );
    assert!(stdout.contains("claude"), "{stdout}");
}

#[test]
fn status_lists_an_account_on_a_shared_folder_only_as_a_problem() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    let dir = root.path().join("shared");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        &config,
        format!(
            "[agents.a]\nlike = \"claude\"\nconfig_dir = '{d}'\n[agents.b]\nlike = \"claude\"\nconfig_dir = '{d}'\n",
            d = dir.display()
        ),
    )
    .unwrap();
    let output = run(root.path(), &config, &["status", "--json"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("\"name\": \"a\""), "{stdout}");
    assert!(!stdout.contains("\"name\": \"b\""), "{stdout}");
}

#[test]
fn a_stop_condition_typo_is_a_config_error_and_a_known_one_is_shown() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        "[stops.go]\ncommand = [\"true\"]\n[agents.pi]\ncommand = [\"true\"]\nstop = \"typo\"\n",
    )
    .unwrap();
    for args in [
        &["config"][..],
        &["run", "--dry-run", "--for", "1h", "--agents", "pi"][..],
    ] {
        let output = run(root.path(), &config, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(
            stderr.contains("[agents.pi] stop = \"typo\" names no [stops.typo] (defined: go)"),
            "{args:?}: {stderr}"
        );
    }

    std::fs::write(
        &config,
        "[stops.go]\ncommand = [\"true\"]\n[agents.pi]\ncommand = [\"true\"]\nstop = \"go\"\n",
    )
    .unwrap();
    let output = run(root.path(), &config, &["config"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("stop go"), "{stdout}");
}

#[test]
fn a_stop_condition_without_a_command_is_a_config_error() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(&config, "[stops.go]\n").unwrap();
    for args in [&["config"][..], &["run", "--dry-run", "--for", "1h"][..]] {
        let output = run(root.path(), &config, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(
            stderr.contains("[stops.go] command must name a program"),
            "{args:?}: {stderr}"
        );
    }
}
