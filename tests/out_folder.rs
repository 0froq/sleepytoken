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

/// A relative `--out` names a folder in the folder the night started in. The report is read from
/// elsewhere the next morning, so it must name that folder by its full path.
#[cfg(unix)]
#[test]
fn a_relative_out_folder_is_named_by_its_full_path() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let work = root_path.join("work");
    std::fs::create_dir_all(root_path.join("notes")).unwrap();
    std::fs::create_dir_all(root_path.join("repos")).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let agent = root_path.join("agent.sh");
    std::fs::write(
        &agent,
        "#!/bin/sh\ncase \"$1\" in\n  *\"grill this idea\"*) printf '# Spec\n' > SPEC.md ;;\n  *) printf '# Done\n' > DONE.md ;;\nesac\n",
    )
    .unwrap();
    let config = root_path.join("config.toml");
    let json = |p: &std::path::Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
    std::fs::write(
        &config,
        format!(
            "[sources]\nonly = [\"markdown\"]\nmarkdown = [{}]\nrepos = [{}]\n[agents.solo]\ncommand = [\"sh\", {}, \"{{prompt}}\"]\n",
            json(&root_path.join("notes")),
            json(&root_path.join("repos")),
            json(&agent),
        ),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .current_dir(&work)
        .env("SLEEPYTOKEN_HOME", &root_path)
        .env("SLEEPYTOKEN_NO_NOTIFY", "1")
        .env("HOME", &root_path)
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(&config)
        .args([
            "run",
            "write a haiku about tokens",
            "--for",
            "1h",
            "--agents",
            "solo",
            "--out",
            "nights",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");

    let night = std::fs::read_dir(work.join("nights"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let report = std::fs::read_to_string(night.join("REPORT.md")).unwrap();
    let full = night
        .to_string_lossy()
        .replace(root_path.to_str().unwrap(), "~");
    assert!(report.contains(&format!("`{full}/")), "{report}");
    assert!(!report.contains("`nights/"), "{report}");
    assert!(stdout.contains(&format!("results in {full}")), "{stdout}");
}
