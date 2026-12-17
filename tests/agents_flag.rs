use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn unknown_agents_are_named_before_the_night_starts() {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("nights");
    // An hour or two ahead: a typo must not wait for --at before it is reported.
    let at = (chrono::Local::now() + chrono::Duration::hours(2))
        .format("%H:%M")
        .to_string();
    for args in [
        vec!["run", "--dry-run", "--agents", "codx"],
        vec!["run", "--dry-run", "--agents", "claude,codx,gemnii"],
        vec!["run", "--dry-run", "--agents", ""],
        vec![
            "run", "--at", &at, "--for", "1h", "--agents", "codx", "--out",
        ],
    ] {
        let mut args: Vec<&str> = args;
        let out_arg = out.to_string_lossy().into_owned();
        if args.last() == Some(&"--out") {
            args.push(&out_arg);
        }
        let started = Instant::now();
        let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", root.path())
            .args(&args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains("unknown agent"), "{args:?}: {stderr}");
        assert!(
            stderr.contains("in --agents (known: claude, codex"),
            "{args:?}: {stderr}"
        );
        assert!(!stderr.contains("on PATH"), "{args:?}: {stderr}");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{args:?} waited"
        );
    }
    assert!(!out.exists(), "no night folder for a rejected run");
}

#[test]
fn a_custom_agent_given_by_path_is_named_by_its_path_when_missing() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "[agents.mine]\ncommand = [\"~/bin/my-agent\", \"{prompt}\"]\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .env("HOME", root.path())
        .env("PATH", root.path())
        .args(["run", "--dry-run", "--for", "1h", "--agents", "mine"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("no agent in --agents is installed (mine: ~/bin/my-agent not found)"),
        "{stderr}"
    );
}

#[test]
fn missing_agents_are_reported_before_the_night_starts() {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("nights");
    std::fs::write(
        root.path().join("config.toml"),
        "[agents.ghost]\ncommand = [\"ghost-agent-not-installed\", \"{prompt}\"]\n",
    )
    .unwrap();
    let at = (chrono::Local::now() + chrono::Duration::minutes(1))
        .format("%H:%M")
        .to_string();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .env("HOME", root.path())
        .env("PATH", root.path())
        .args([
            "run", "--at", &at, "--for", "1h", "--agents", "ghost", "--out",
        ])
        .arg(&out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "run waited for --at instead of reporting the missing agent: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("no agent in --agents is installed"),
        "{stderr}"
    );
    assert!(stderr.contains("ghost"), "{stderr}");
    assert!(!out.exists(), "no night folder for a rejected run");
}

#[test]
fn an_agent_turned_off_in_the_config_is_not_reported_as_unknown() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "[agents.codex]\nenabled = false\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .args(["run", "--dry-run", "--agents", "codex"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("'codex' is disabled in the config (enabled = false)"),
        "{stderr}"
    );
    assert!(!stderr.contains("unknown agent"), "{stderr}");
}

#[test]
fn status_lists_an_agent_turned_off_in_the_config() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "[agents.codex]\nenabled = false\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", root.path())
            .env("HOME", root.path())
            .env("PATH", root.path())
            .env("NO_COLOR", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let text = run(&["status"]);
    let line = text.lines().find(|l| l.contains("codex")).expect(&text);
    assert!(line.contains("disabled in the config"), "{text}");

    let json: serde_json::Value = serde_json::from_str(&run(&["status", "--json"])).unwrap();
    let codex = json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "codex")
        .expect("codex is listed");
    assert_eq!(codex["enabled"], false);
    let claude = json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "claude")
        .unwrap();
    assert_eq!(claude["enabled"], true);
}

/// A space after a comma, or a trailing comma, does not make a name unknown: `--agents claude, codex`
/// is read like `--agents claude,codex`.
#[test]
fn spaces_and_a_trailing_comma_in_agents_are_not_names() {
    let root = tempfile::tempdir().unwrap();
    for list in ["claude, codex", " codex ,claude", "claude,codex,"] {
        let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
            .env("SLEEPYTOKEN_HOME", root.path())
            .env("HOME", root.path())
            .env("PATH", root.path())
            .args(["run", "--dry-run", "--for", "1h", "--agents", list])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("unknown agent"), "{list:?}: {stderr}");
        // Neither is installed here, so the night names both as missing.
        assert!(
            stderr.contains("no agent in --agents is installed"),
            "{list:?}: {stderr}"
        );
    }
}

#[test]
fn with_no_agent_installed_the_looked_for_list_names_the_command() {
    let root = tempfile::tempdir().unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", root.path())
        .env("HOME", root.path())
        .env("PATH", root.path())
        .args(["run", "--dry-run", "--for", "1h"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("no coding agent found on PATH"), "{stderr}");
    assert!(stderr.contains("cursor (cursor-agent)"), "{stderr}");
}
