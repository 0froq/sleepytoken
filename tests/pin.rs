use std::process::Command;

fn run(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", home)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .unwrap()
}

/// A blank pin is refused and leaves no queue.md behind (issue #131).
#[test]
fn pin_blank_text_fails_without_writing_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    for args in [&["pin", " "][..], &["pin", "", "  "][..]] {
        let out = run(&home, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("nothing to pin"),
            "{args:?} stderr: {stderr}"
        );
        assert!(!home.join("queue.md").exists(), "{args:?} wrote queue.md");
    }
}

/// A queue that cannot be written names the folder or file in the error (issue #533).
#[cfg(unix)]
#[test]
fn pin_unwritable_home_names_the_path() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let locked = tmp.path().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(locked.join("probe"), "").is_ok() {
        return;
    }

    let out = run(&locked, &["pin", "Write the release notes"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("queue.md"), "stderr: {stderr}");

    let sub = locked.join("sub");
    let out = run(&sub, &["pin", "Write the release notes"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("creating") && stderr.contains("sub"),
        "stderr: {stderr}"
    );

    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// `pin "continue <folder>"` needs a task folder with a TASK.md; a typo fails and queues nothing (issue #150).
#[test]
fn pin_continue_needs_a_task_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let missing = tmp.path().join("nights/2026-12-11/changelog-generatr");
    let missing_text = format!("continue {}", missing.display());
    let out = run(&home, &["pin", &missing_text]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no task to continue at") && stderr.contains("it has no TASK.md"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("changelog-generatr"), "stderr: {stderr}");
    assert!(!home.join("queue.md").exists(), "wrote queue.md");

    // a folder that exists but is not a task folder is refused too
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let out = run(&home, &["pin", &format!("continue {}", plain.display())]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!home.join("queue.md").exists(), "wrote queue.md");

    // a real task folder is queued as before
    let task = tmp.path().join("nights/2026-12-11/changelog-generator");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(
        task.join("TASK.md"),
        "# Changelog generator

Kind: build
",
    )
    .unwrap();
    let real_text = format!("continue {}", task.display());
    let out = run(&home, &["pin", &real_text]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let queue = std::fs::read_to_string(home.join("queue.md")).unwrap();
    assert_eq!(
        queue,
        format!(
            "- {real_text}
"
        )
    );
}

#[test]
fn pin_continue_resolves_relative_task_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let home = cwd.join("state");
    let task = cwd.join("my task");
    let task_md = "# My task\n\nKind: build\n";
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("TASK.md"), task_md).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", &home)
        .env("NO_COLOR", "1")
        .current_dir(&cwd)
        .args(["pin", "continue my task"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let queue = std::fs::read_to_string(home.join("queue.md")).unwrap();
    let queued_task = std::path::Path::new(queue.trim().strip_prefix("- continue ").unwrap());
    assert!(queued_task.is_absolute(), "queued task: {queue}");
    assert_eq!(
        queued_task.canonicalize().unwrap(),
        task.canonicalize().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(queued_task.join("TASK.md")).unwrap(),
        task_md
    );
}

#[cfg(unix)]
#[test]
fn pin_continue_rejects_newline_in_cwd_without_changing_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("split\nname");
    let home = tmp.path().join("state");
    let task = cwd.join("task");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("TASK.md"), "# My task\n\nKind: build\n").unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let before = "- keep me\n- and me\n";
    std::fs::write(home.join("queue.md"), before).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_sleepytoken"))
        .env("SLEEPYTOKEN_HOME", &home)
        .env("NO_COLOR", "1")
        .current_dir(&cwd)
        .args(["pin", "continue task"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read(home.join("queue.md")).unwrap(),
        before.as_bytes()
    );
}

fn status_stdout(home: &std::path::Path) -> String {
    let out = run(home, &["status"]);
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Blank bullets in queue.md are not counted by `status` (issue #131).
#[test]
fn status_ignores_blank_queue_bullets() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    let notes = home.join("notes");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "[sources]\nonly = [\"markdown\"]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ),
    )
    .unwrap();

    std::fs::write(home.join("queue.md"), "- \n-   \n- real task\n- \n").unwrap();
    assert!(status_stdout(&home).contains("1 pinned for tonight"));

    std::fs::write(home.join("queue.md"), "- \n-   \n").unwrap();
    assert!(!status_stdout(&home).contains("pinned for tonight"));
}

/// A refused blank pin leaves an existing queue.md untouched.
#[test]
fn pin_blank_text_keeps_existing_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    let before = "- keep me\n- and me\n";
    std::fs::write(home.join("queue.md"), before).unwrap();
    let out = run(&home, &["pin", " "]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        std::fs::read(home.join("queue.md")).unwrap(),
        before.as_bytes()
    );
}

/// Pinning the same thing again queues it once: two lines would run it as two tasks tonight.
#[test]
fn pinning_the_same_text_twice_queues_it_once() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let first = run(&home, &["pin", "Write the release notes for the beta"]);
    assert_eq!(first.status.code(), Some(0));
    let again = run(&home, &["pin", "Write the release notes", "for the beta"]);
    assert_eq!(again.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert!(
        stdout.contains("already pinned for tonight: Write the release notes for the beta"),
        "stdout: {stdout}"
    );
    let other = run(&home, &["pin", "Build a tiny menu bar token meter"]);
    assert_eq!(other.status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(home.join("queue.md")).unwrap(),
        "- Write the release notes for the beta\n- Build a tiny menu bar token meter\n"
    );
}

/// A pin with a line break confirms the single line it queued, not the text as typed (issue #526).
#[test]
fn pin_with_a_line_break_confirms_the_queued_line() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let out = run(
        &home,
        &["pin", "Write the release notes\nand a short blog post"],
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "stdout: {stdout}");
    assert!(
        stdout.contains("pinned for tonight: Write the release notes and a short blog post"),
        "stdout: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("queue.md")).unwrap(),
        "- Write the release notes and a short blog post\n"
    );
}

/// Pins that differ only in case or extra spacing are the same task; the queue keeps the first spelling.
#[test]
fn pinning_with_different_case_or_spacing_queues_it_once() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let first = run(&home, &["pin", "Write a haiku about tokens"]);
    assert_eq!(first.status.code(), Some(0));
    for dup in ["write a haiku about tokens", "Write a haiku  about tokens"] {
        let out = run(&home, &["pin", dup]);
        assert_eq!(out.status.code(), Some(0), "{dup}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("already pinned for tonight"),
            "{dup} stdout: {stdout}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(home.join("queue.md")).unwrap(),
        "- Write a haiku about tokens\n"
    );
}

/// A plain-text pin starting with capitalized `Continue <path>` stays distinct from a real
/// `continue <path>` folder pin in either order.
#[test]
fn plain_text_continue_pin_does_not_collide_with_folder_continue_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let task = tmp.path().canonicalize().unwrap().join("menu-bar-app");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("TASK.md"), "# Menu bar app\n\nKind: build\n").unwrap();
    let folder = task.to_str().unwrap();
    let prose = format!("Continue {folder}");
    let cont = format!("continue {folder}");

    for (name, first, second) in [
        ("prose-first", &prose, &cont),
        ("continue-first", &cont, &prose),
    ] {
        let home = tmp.path().join(name);
        let r1 = run(&home, &["pin", first]);
        assert_eq!(r1.status.code(), Some(0), "{name} first");
        let r2 = run(&home, &["pin", second]);
        assert_eq!(r2.status.code(), Some(0), "{name} second");
        let stdout2 = String::from_utf8_lossy(&r2.stdout);
        assert!(
            !stdout2.contains("already pinned"),
            "{name} second stdout: {stdout2}"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("queue.md")).unwrap(),
            format!("- {first}\n- {second}\n"),
            "{name}"
        );
    }
}

/// A queue written before trailing separators were trimmed has `- continue <folder>/`; pinning the
/// same folder again must not add a second line.
#[test]
fn pin_continue_matches_a_queue_line_saved_with_a_trailing_separator() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let task = tmp.path().canonicalize().unwrap().join("menu-bar-app");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("TASK.md"), "# Menu bar app\n\nKind: build\n").unwrap();
    let folder = task.to_str().unwrap();
    let sep = std::path::MAIN_SEPARATOR;
    std::fs::create_dir_all(&home).unwrap();
    let old = format!("- continue {folder}{sep}\n");
    std::fs::write(home.join("queue.md"), &old).unwrap();

    let again = run(&home, &["pin", &format!("continue {folder}")]);
    assert_eq!(again.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&again.stdout).contains("already pinned"));
    assert_eq!(std::fs::read_to_string(home.join("queue.md")).unwrap(), old);
}

/// A task folder written with a trailing separator, as tab completion gives it, is the same
/// pin as without it.
#[test]
fn pin_continue_ignores_a_trailing_separator() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let task = tmp.path().canonicalize().unwrap().join("menu-bar-app");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(
        task.join("TASK.md"),
        "# Menu bar app

Kind: build
",
    )
    .unwrap();
    let folder = task.to_str().unwrap();
    let sep = std::path::MAIN_SEPARATOR;

    let first = run(&home, &["pin", &format!("continue {folder}")]);
    assert_eq!(first.status.code(), Some(0));
    let again = run(&home, &["pin", &format!("continue {folder}{sep}")]);
    assert_eq!(again.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert!(
        stdout.contains(&format!("already pinned for tonight: continue {folder}")),
        "stdout: {stdout}"
    );
    let twice = run(&home, &["pin", &format!("continue {folder}{sep}{sep}")]);
    assert!(String::from_utf8_lossy(&twice.stdout).contains("already pinned"));
    assert_eq!(
        std::fs::read_to_string(home.join("queue.md")).unwrap(),
        format!(
            "- continue {folder}
"
        )
    );
}
