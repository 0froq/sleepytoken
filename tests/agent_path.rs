#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

// A custom agent whose command starts with `~/` is found under HOME, like `~` in the rest of
// the config (#103).
#[test]
fn custom_agent_under_home_is_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    std::fs::create_dir(home.join("bin")).unwrap();
    let agent = home.join("bin").join("my-agent");
    std::fs::write(&agent, "#!/bin/sh\necho done\n").unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = home.join("config.toml");
    std::fs::write(
        &config,
        "[agents.mine]\ncommand = [\"~/bin/my-agent\", \"{prompt}\"]\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env("SLEEPYTOKEN_HOME", home.join("state"))
        .env("PATH", home.join("no-programs"))
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(&config)
        .arg("status")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("mine "))
        .unwrap_or_else(|| panic!("no mine line in {stdout}"));
    assert!(!line.contains("not installed"), "{line}");
    assert!(line.contains("runs until mine says stop"), "{line}");
}
