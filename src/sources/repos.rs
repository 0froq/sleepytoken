use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};

use super::Item;
use crate::config::Config;
use crate::ideas;
use crate::util;

const DEFAULT_ROOTS: &[&str] = &[
    "~/Desktop",
    "~/code",
    "~/Code",
    "~/dev",
    "~/Developer",
    "~/projects",
    "~/Projects",
    "~/src",
    "~/work",
    "~/repos",
    "~/git",
];

pub fn discover(cfg: &Config) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = if cfg.sources.repos.is_empty() {
        DEFAULT_ROOTS.iter().map(|r| util::expand(r)).collect()
    } else {
        cfg.sources.repos.iter().map(|r| util::expand(r)).collect()
    };
    let mut out = Vec::new();
    for root in roots {
        if root.join(".git").exists() {
            out.push(root.clone());
        }
        let Ok(level1) = std::fs::read_dir(&root) else {
            continue;
        };
        for a in level1.flatten() {
            let a = a.path();
            if !a.is_dir()
                || a.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            if a.join(".git").exists() {
                out.push(a);
                continue;
            }
            let Ok(level2) = std::fs::read_dir(&a) else {
                continue;
            };
            for b in level2.flatten() {
                let b = b.path();
                if b.is_dir() && b.join(".git").exists() {
                    out.push(b);
                }
            }
        }
    }
    out.sort();
    // `~/code` and `~/Code` are one folder on a case-insensitive disk (macOS), and a link is one
    // folder under two names: keep the first spelling of each real repository, so its TODOs are
    // not read twice (#98).
    let mut seen = std::collections::HashSet::new();
    out.retain(|repo| seen.insert(std::fs::canonicalize(repo).unwrap_or_else(|_| repo.clone())));
    out.truncate(300);
    out
}

fn git_dir(repo: &Path) -> Option<PathBuf> {
    let git = repo.join(".git");
    if !git.is_file() {
        return Some(git);
    }
    // A linked worktree's .git file can point to an absolute or relative directory.
    let pointer = util::read_text(&git, 64 * 1024)?;
    let path = pointer.lines().next()?.strip_prefix("gitdir: ")?;
    (!path.is_empty()).then(|| repo.join(path))
}

fn active(repo: &Path, days: u32) -> bool {
    let Some(git) = git_dir(repo) else {
        return false;
    };
    ["index", "HEAD", "FETCH_HEAD"]
        .iter()
        .any(|f| util::modified_within(&git.join(f), days))
}

fn mine(repo: &Path, days: u32) -> bool {
    let email = util::run_capture(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["config", "user.email"]),
        Duration::from_secs(5),
    )
    .map(|o| o.stdout.trim().to_string())
    .unwrap_or_default();
    if email.is_empty() {
        return false;
    }
    util::run_capture(
        Command::new("git").arg("-C").arg(repo).args([
            "log",
            "-1",
            "--format=%h",
            &format!("--since={days}.days"),
            "--fixed-strings",
            &format!("--author=<{email}>"),
        ]),
        Duration::from_secs(10),
    )
    .is_some_and(|o| o.ok && !o.stdout.trim().is_empty())
}

pub fn todos(repos: &[PathBuf], days: u32) -> Vec<Item> {
    let mut items = Vec::new();
    for repo in repos.iter().filter(|r| active(r, days) && mine(r, days)) {
        let Some(out) = util::run_capture(
            Command::new("git").arg("-C").arg(repo).args([
                "grep",
                "-n",
                "-z",
                "-I",
                "-E",
                "--max-count=3",
                "(TODO|FIXME)[:(]",
            ]),
            Duration::from_secs(15),
        ) else {
            continue;
        };
        let when = git_dir(repo)
            .and_then(|git| util::mtime(&git.join("index")))
            .unwrap_or_else(Local::now);
        let mut kept = 0usize;
        // With -z, git grep separates the path and line number with NULs.
        // Only the matching text ends at a newline, which can also occur in a path.
        let mut output = out.stdout.as_str();
        while kept < 15 {
            let Some((file, rest)) = output.split_once('\0') else {
                break;
            };
            let Some((num, rest)) = rest.split_once('\0') else {
                break;
            };
            let Some((text, rest)) = rest.split_once('\n') else {
                break;
            };
            output = rest;
            if file.contains("node_modules")
                || file.contains("vendor/")
                || file.contains("third_party/")
                || Path::new(file)
                    .ancestors()
                    .skip(1)
                    .any(|dir| dir.ends_with("Pods") || dir.ends_with("Carthage/Checkouts"))
                || file.ends_with(".min.js")
                || file.ends_with(".min.css")
                || file.ends_with(".map")
            {
                continue;
            }
            let text = todo_text(text);
            if text.split_whitespace().count() < 5 {
                continue;
            }
            items.push(Item {
                source: "TODO comment".into(),
                location: format!("{}:{num}", util::tilde(&repo.join(file))),
                text: util::cut(text, 300),
                when,
                repo: Some(repo.clone()),
                weight: 0.8,
                ended_with: None,
            });
            kept += 1;
        }
    }
    items
}

/// The comment from its `TODO` or `FIXME` up to a closing `*/`, `-->`, `-}` and the like:
/// code before or after it is not part of the idea.
fn todo_text(line: &str) -> &str {
    let start = ["TODO:", "TODO(", "FIXME:", "FIXME("]
        .iter()
        .filter_map(|mark| line.find(mark))
        .min()
        .unwrap_or(0);
    let text = &line[start..];
    let end = [
        "*/", "-->", "#}", "--}}", "%>", "*)", "-}", "|#", " ?>", "*@",
    ]
    .iter()
    .filter_map(|mark| text.find(mark))
    .min()
    .unwrap_or(text.len());
    text[..end].trim_end_matches(|c: char| c == '*' || c.is_whitespace())
}

pub fn aider(repos: &[PathBuf], days: u32) -> (Vec<Item>, usize) {
    let mut items = Vec::new();
    let mut found = 0;
    for repo in repos {
        let path = repo.join(".aider.chat.history.md");
        if !path.is_file() || !util::modified_within(&path, days) {
            continue;
        }
        found += 1;
        let body = util::read_tail(&path, 512 * 1024);
        // A request is as old as the session it was typed in. Lines before the first session
        // header (the tail can start in the middle of a long file), or under a header whose time
        // cannot be read, keep the file's modified time.
        let modified = util::mtime(&path).unwrap_or_else(Local::now);
        let mut when = modified;
        let mut pending: Vec<&str> = Vec::new();
        let mut flush = |pending: &mut Vec<&str>, when: DateTime<Local>| {
            if pending.is_empty() {
                return;
            }
            let text = pending.join(" ");
            pending.clear();
            let weight = ideas::marker_weight(&text);
            if weight >= 1.5 {
                items.push(Item {
                    source: "aider session".into(),
                    location: util::tilde(&path),
                    text: util::cut(&text, 500),
                    when,
                    repo: Some(repo.clone()),
                    weight,
                    ended_with: None,
                });
            }
        };
        for line in body.lines() {
            if let Some(started) = line.strip_prefix("# aider chat started at ") {
                flush(&mut pending, when);
                when = aider_session_start(started).unwrap_or(modified);
                continue;
            }
            if let Some(text) = line.strip_prefix("#### ") {
                let part = text.trim();
                if !part.is_empty() {
                    pending.push(part);
                }
            } else {
                flush(&mut pending, when);
            }
        }
        flush(&mut pending, when);
    }
    (items, found)
}

/// The local time in aider's `# aider chat started at 2026-06-02 09:14:51` header.
fn aider_session_start(text: &str) -> Option<DateTime<Local>> {
    let started = NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S").ok()?;
    Local.from_local_datetime(&started).earliest()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, link).is_ok();
        #[cfg(windows)]
        return std::os::windows::fs::symlink_dir(target, link).is_ok()
            || Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .is_ok_and(|o| o.status.success());
    }

    #[test]
    fn one_repository_under_two_names_is_found_once() {
        let tmp = tempfile::tempdir().unwrap();
        let code = tmp.path().join("code");
        std::fs::create_dir_all(code.join("app").join(".git")).unwrap();
        let mut names = vec![code.clone()];
        let link = tmp.path().join("linked-code");
        if link_dir(&code, &link) {
            names.push(link);
        }
        // On a case-insensitive disk (macOS, Windows) this is the same folder too.
        let upper = tmp.path().join("Code");
        if upper.is_dir() {
            names.push(upper);
        }
        assert!(
            names.len() > 1,
            "could not make a second name for the folder"
        );
        let list: Vec<String> = names
            .iter()
            .map(|n| format!("{:?}", n.display().to_string()))
            .collect();
        let cfg: Config =
            toml::from_str(&format!("[sources]\nrepos = [{}]\n", list.join(", "))).unwrap();
        let found = discover(&cfg);
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn active_after_committing_in_a_linked_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("main repo");
        let worktree = tmp.path().join("linked tree");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };

        git(tmp.path(), &["init", "main repo"]);
        git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
        git(&repo, &["worktree", "add", "-b", "topic", "../linked tree"]);
        git(&worktree, &["commit", "--allow-empty", "-m", "change"]);

        assert!(active(&repo, 1));
        assert!(active(&worktree, 1));
    }

    #[test]
    fn mine_requires_an_exact_author_email() {
        let tmp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(tmp.path())
                .args(["-c", "user.name=Test"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };

        git(&["init"]);
        git(&["config", "--local", "user.email", "ann@example.test"]);
        for author in ["Test <joann@example.test>", "Test <ann@exampleXtest>"] {
            git(&[
                "commit",
                "--allow-empty",
                "--author",
                author,
                "-m",
                "other author",
            ]);
            assert!(!mine(tmp.path(), 1), "matched {author}");
        }

        git(&["commit", "--allow-empty", "-m", "my commit"]);
        assert!(mine(tmp.path(), 1));
    }

    #[test]
    fn relative_gitdir_is_resolved_from_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("tree");
        std::fs::create_dir(&repo).unwrap();
        std::fs::write(tmp.path().join("index"), "").unwrap();
        std::fs::write(repo.join(".git"), "gitdir: ..\r\n").unwrap();
        assert!(active(&repo, 1));

        std::fs::write(repo.join("HEAD"), "").unwrap();
        std::fs::write(repo.join(".git"), "gitdir: \n").unwrap();
        assert!(!active(&repo, 1));
    }

    #[test]
    fn todos_preserves_non_ascii_paths_and_caps_after_filtering() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("assets")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        for n in 1..=5 {
            std::fs::write(
                repo.join(format!("assets/icon{n}.js")),
                "// TODO: x\n// TODO: y\n// TODO: z\n",
            )
            .unwrap();
        }
        std::fs::write(
            repo.join("src/über.rs"),
            "// TODO: retry the upload when the network comes back\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("main.rs"),
            "// TODO: add exponential backoff for failed webhook requests\n",
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        let found = todos(std::slice::from_ref(&repo), 7);
        assert!(
            found.iter().any(|i| i.location.ends_with("src/über.rs:1")),
            "expected unquoted non-ASCII path in {found:?}"
        );
        assert!(
            found.iter().any(|i| i.location.ends_with("main.rs:1")),
            "expected main.rs TODO past 15 short TODOs in {found:?}"
        );
    }

    #[test]
    fn todos_drop_code_before_the_comment_and_its_closing_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(
            repo.join("main.rs"),
            "let delay = retry_delay(attempt, base_ms); // TODO: cap\n",
        )
        .unwrap();
        std::fs::write(repo.join("site.css"), "/* TODO: drop old grid */\n").unwrap();
        std::fs::write(
            repo.join("upload.rs"),
            "upload(file); // TODO: retry the upload when the network comes back\n",
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        let found = todos(std::slice::from_ref(&repo), 7);
        assert_eq!(
            found.len(),
            1,
            "expected only the upload.rs TODO in {found:?}"
        );
        assert!(found[0].location.ends_with("upload.rs:1"), "{found:?}");
        assert_eq!(
            found[0].text,
            "TODO: retry the upload when the network comes back"
        );
    }

    #[test]
    fn todos_skip_third_party_and_minified_css() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(repo.join("third_party/zlib")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(
            repo.join("third_party/zlib/inflate.c"),
            "/* TODO: handle a truncated stream at the end of the window */\n",
        )
        .unwrap();
        for dir in [
            "Pods/Alamofire",
            "ios/Carthage/Checkouts/Charts",
            #[cfg(unix)]
            "Pods/Lib\tName",
            #[cfg(unix)]
            "app:ios/Pods/Library",
            #[cfg(unix)]
            "Pods/Lib\nName",
        ] {
            let dependency = repo.join(dir);
            std::fs::create_dir_all(&dependency).unwrap();
            std::fs::write(
                dependency.join("Library.swift"),
                "// TODO: remove the deprecated API in the next release\n",
            )
            .unwrap();
        }
        std::fs::write(
            repo.join("theme.min.css"),
            "/* TODO: remove the legacy grid fallback for old browsers */\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("dist")).unwrap();
        std::fs::write(
            repo.join("dist/app.js.map"),
            r#"{"version":3,"sources":["../src/app.ts"],"sourcesContent":["// TODO: cache the parsed config between calls to load\n"],"mappings":"AAAA"}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("main.rs"),
            "// TODO: add exponential backoff for failed webhook requests\n",
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        let found = todos(std::slice::from_ref(&repo), 7);
        assert_eq!(
            found.len(),
            1,
            "expected only the main.rs TODO in {found:?}"
        );
        assert!(found[0].location.ends_with("main.rs:1"), "{found:?}");
    }

    #[test]
    fn todo_text_starts_at_the_marker_and_drops_a_closing_mark() {
        assert_eq!(
            todo_text("x = 1; # FIXME(me): handle the empty list here"),
            "FIXME(me): handle the empty list here"
        );
        assert_eq!(
            todo_text("/* TODO: move the grid to the new layout */"),
            "TODO: move the grid to the new layout"
        );
        assert_eq!(
            todo_text("<!-- TODO: link the pricing page from here -->"),
            "TODO: link the pricing page from here"
        );
        assert_eq!(
            todo_text("{/* TODO: move the grid into the new layout */}"),
            "TODO: move the grid into the new layout"
        );
        assert_eq!(
            todo_text("/** TODO: drop the old grid after the launch **/ grid();"),
            "TODO: drop the old grid after the launch"
        );
        assert_eq!(
            todo_text("{# TODO: add pagination to the archive list #}"),
            "TODO: add pagination to the archive list"
        );
        assert_eq!(
            todo_text("{{!-- TODO: show the author avatar next to the name --}}"),
            "TODO: show the author avatar next to the name"
        );
        assert_eq!(
            todo_text("<%# TODO: move the footer links into a partial %>"),
            "TODO: move the footer links into a partial"
        );
        assert_eq!(
            todo_text("{- TODO: replace the fold with a monad -}"),
            "TODO: replace the fold with a monad"
        );
        assert_eq!(
            todo_text("#| TODO: split this macro in two |# (defmacro x)"),
            "TODO: split this macro in two"
        );
        assert_eq!(
            todo_text("<?php /* TODO: escape the title */ ?>"),
            "TODO: escape the title"
        );
        assert_eq!(
            todo_text("<?php // TODO: escape the title ?>"),
            "TODO: escape the title"
        );
        assert_eq!(
            todo_text("// TODO: accept a List<String?> here as well"),
            "TODO: accept a List<String?> here as well"
        );
        assert_eq!(
            todo_text("@* TODO: move the header into a layout *@"),
            "TODO: move the header into a layout"
        );
        assert_eq!(
            todo_text("(* TODO: handle the empty list case in the parser *)"),
            "TODO: handle the empty list case in the parser"
        );
    }

    #[test]
    fn aider_multiline_request_is_joined_before_scoring() {
        let (items, _) = aider_items(
            "\n# aider chat started at 2026-12-15 22:10:00\n\n#### we should build a plugin system for the exporters  \n#### so that people can add their own formats  \n#### without touching the core crate\n\nSure, here is a plan.\n\n#### maybe we should also export CSV files later\n",
        );
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].text,
            "we should build a plugin system for the exporters so that people can add their own formats without touching the core crate"
        );
        assert_eq!(items[1].text, "maybe we should also export CSV files later");
    }

    fn aider_items(history: &str) -> (Vec<Item>, DateTime<Local>) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(&repo).unwrap();
        let path = repo.join(".aider.chat.history.md");
        std::fs::write(&path, history).unwrap();
        let (items, found) = aider(&[repo], 30);
        assert_eq!(found, 1);
        (items, util::mtime(&path).unwrap())
    }

    fn day(when: DateTime<Local>) -> String {
        when.format("%Y-%m-%d").to_string()
    }

    #[test]
    fn aider_requests_are_dated_by_their_session_header() {
        let (items, _) = aider_items(
            "
# aider chat started at 2026-06-02 09:14:51

#### we should add a dark mode toggle to the settings page later

# aider chat started at 2026-12-14 10:02:11

#### add a retry to the upload, and later we should build an offline queue
",
        );
        let found: Vec<(&str, String)> = items
            .iter()
            .map(|i| (i.text.as_str(), day(i.when)))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "we should add a dark mode toggle to the settings page later",
                    "2026-06-02".to_string()
                ),
                (
                    "add a retry to the upload, and later we should build an offline queue",
                    "2026-12-14".to_string()
                ),
            ]
        );
        assert_eq!(
            items[0].when.naive_local().to_string(),
            "2026-06-02 09:14:51"
        );
    }

    #[test]
    fn aider_request_before_any_session_header_keeps_the_file_time() {
        let (items, modified) = aider_items(
            "#### we should add a dark mode toggle to the settings page later

# aider chat started at 2026-06-02 09:14:51

#### add a retry to the upload, and later we should build an offline queue
",
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].when, modified);
        assert_eq!(day(items[1].when), "2026-06-02");
    }

    #[test]
    fn aider_session_start_is_read_as_local_time() {
        let start = aider_session_start("2026-06-02 09:14:51").unwrap();
        assert_eq!(start.naive_local().to_string(), "2026-06-02 09:14:51");
        assert!(aider_session_start("yesterday").is_none());
    }
}
