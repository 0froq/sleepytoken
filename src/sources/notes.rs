use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;
use walkdir::WalkDir;

use super::{Item, bear_lines_with_ideas, lines_with_ideas, plain_lines_with_ideas};
use crate::config::Config;
use crate::util;

const DEFAULT_DIRS: &[&str] = &[
    "~/notes",
    "~/Notes",
    "~/Documents/notes",
    "~/Documents/Notes",
    "~/Obsidian",
    "~/Documents/Obsidian",
    "~/Library/Mobile Documents/iCloud~md~obsidian/Documents",
    "~/Library/Mobile Documents/iCloud~com~logseq~logseq/Documents",
    "~/Documents/logseq",
    "~/logseq",
    "~/Library/Application Support/Claude/side-session-notes",
];

const REPO_NOTE_FILES: &[&str] = &[
    "TODO.md",
    "IDEAS.md",
    "ROADMAP.md",
    "BACKLOG.md",
    "NOTES.md",
    "PLAN.md",
];

/// Claude Code keeps its files in `$CLAUDE_CONFIG_DIR` instead of `~/.claude` when that is
/// set, so its project folders follow it, as the session folders do.
fn claude_projects_dir(env: impl Fn(&str) -> Option<String>) -> PathBuf {
    util::expand(&crate::agents::moved_home("~/.claude/projects", env))
}

/// The `memory` folder of each Claude project, wherever Claude keeps its files.
fn claude_memory_dirs(env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let Ok(projects) = std::fs::read_dir(claude_projects_dir(env)) else {
        return Vec::new();
    };
    projects
        .flatten()
        .map(|p| p.path().join("memory"))
        .collect()
}

fn note_dirs(cfg: &Config) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = cfg
        .sources
        .markdown
        .iter()
        .map(|d| util::expand(d))
        .collect();
    if cfg.sources.markdown.is_empty() {
        dirs.extend(DEFAULT_DIRS.iter().map(|d| util::expand(d)));
        if let Some(config_dir) = dirs::config_dir() {
            dirs.extend(obsidian_vault_dirs(
                &config_dir.join("obsidian/obsidian.json"),
            ));
        }
        dirs.extend(claude_memory_dirs(|key| std::env::var(key).ok()));
    }
    dirs.retain(|d| d.is_dir());
    dirs.sort();
    // `~/notes` and `~/Notes` are one folder on a case-insensitive disk, and a link is one folder
    // under two names: keep the first spelling of each real folder.
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(std::fs::canonicalize(d).unwrap_or_else(|_| d.clone())));
    dirs
}

/// Single Markdown files listed by name in `sources.markdown`, as `sources.org` takes them.
fn note_files(cfg: &Config) -> Vec<PathBuf> {
    cfg.sources
        .markdown
        .iter()
        .map(|d| util::expand(d))
        .filter(|p| p.is_file() && is_markdown(p))
        .collect()
}

fn obsidian_vault_dirs(registry: &Path) -> Vec<PathBuf> {
    if !registry.is_file() {
        return Vec::new();
    }
    let Some(config) = util::read_text(registry, 2 * 1024 * 1024)
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Vec::new();
    };
    let Some(vaults) = config.get("vaults").and_then(Value::as_object) else {
        return Vec::new();
    };
    vaults
        .values()
        .filter_map(|vault| vault.get("path").and_then(Value::as_str))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

/// `ideas.md`, `ideas.markdown` and `TODO.MD` are all Markdown notes.
fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

fn templates_dir_from(vault: &Path, settings: &Path, key: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(settings).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&text).ok()?;
    let folder = parsed.get(key)?.as_str()?.trim().trim_matches(['/', '\\']);
    if folder.is_empty() {
        return None;
    }
    Some(vault.join(folder))
}

/// Template folders of both Obsidian's core Templates plugin and the Templater plugin, so
/// placeholders like `<% tp.file.title %>` are not read as ideas (#313).
fn obsidian_templates_dirs(vault: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        templates_dir_from(vault, &vault.join(".obsidian/templates.json"), "folder"),
        templates_dir_from(
            vault,
            &vault.join(".obsidian/plugins/templater-obsidian/data.json"),
            "templates_folder",
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    dirs.dedup();
    dirs
}

/// The Daily notes template file named in `.obsidian/daily-notes.json`. Obsidian stores the
/// vault-relative path without `.md`, and the file need not sit in the Templates folder.
fn obsidian_daily_template_file(vault: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(vault.join(".obsidian/daily-notes.json")).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&text).ok()?;
    let template = parsed
        .get("template")?
        .as_str()?
        .trim()
        .trim_matches(['/', '\\']);
    if template.is_empty() {
        return None;
    }
    Some(vault.join(format!("{template}.md")))
}

/// Whether `path` is the daily-notes template file. The name in `daily-notes.json` may differ
/// in case from the file on disk (`meta/daily template` for `Meta/Daily template.md`), so an
/// exact path comparison would let the template through. Compare canonical paths where both
/// sides resolve — that also catches a link to the template — and fall back to a
/// case-insensitive comparison when one side does not resolve, as a differently cased name
/// does not on a case-sensitive disk. Two distinct files that differ only in case both resolve
/// to different canonical paths, so the non-template one is still read.
fn is_daily_template_file(path: &Path, template: &Path) -> bool {
    let same_name_ignoring_case = {
        let mut path_parts = path.components();
        let mut template_parts = template.components();
        loop {
            match (path_parts.next(), template_parts.next()) {
                (None, None) => break true,
                (Some(a), Some(b)) => {
                    let (a, b) = (a.as_os_str(), b.as_os_str());
                    let equal = match (a.to_str(), b.to_str()) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        _ => a == b,
                    };
                    if !equal {
                        break false;
                    }
                }
                _ => break false,
            }
        }
    };
    // Only a Markdown file can be collected as a note, so only those need the canonical
    // comparison when the names differ by more than case.
    if !same_name_ignoring_case && !is_markdown(path) {
        return false;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(template)) {
        (Ok(path), Ok(template)) => {
            path == template || (same_name_ignoring_case && same_file(&path, &template))
        }
        _ => same_name_ignoring_case,
    }
}

/// Whether two canonical paths name the same file even when their spelling differs in case,
/// as canonicalisation may keep the requested case on a case-insensitive disk.
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    // Distinct files differing only in case cannot sit side by side on the usual
    // case-insensitive disks here, so a case-insensitive match is the same file.
    a.to_str()
        .zip(b.to_str())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

pub fn markdown(cfg: &Config, repos: &[PathBuf]) -> (Vec<Item>, usize) {
    let max_age = (cfg.days() * 8).max(60);
    let mut files: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for dir in note_dirs(cfg) {
        let mut skipped_templates: Vec<PathBuf> = obsidian_templates_dirs(&dir);
        let mut skipped_template_files: Vec<PathBuf> =
            obsidian_daily_template_file(&dir).into_iter().collect();
        // Within one folder, a subfolder reached through several links (or a link back up
        // the tree) is walked once, as in the Org source. Each configured folder keeps its
        // own depth allowance. Remember the shallowest depth each folder was walked at: a
        // folder first reached near the depth limit had its contents truncated, so a later,
        // shallower route to it must be walked again or notes below it are lost.
        let mut visited: std::collections::HashMap<PathBuf, usize> =
            std::collections::HashMap::new();
        for entry in WalkDir::new(&dir)
            .max_depth(super::org::MAX_DEPTH)
            .follow_links(true)
            // Sorted, so which route reaches a folder first (and which spelling of a
            // linked note is kept) does not depend on filesystem entry order.
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                if super::org::is_archive_dir(e) {
                    return false;
                }
                // Exclusions apply to where a link points, not only to its spelling:
                // `alias -> Templates` (or a hidden folder, `node_modules`, Logseq's
                // internal folder) must not smuggle excluded notes back in.
                let real = e
                    .file_type()
                    .is_dir()
                    .then(|| std::fs::canonicalize(e.path()).ok())
                    .flatten();
                let target_name = real
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(|n| n.to_string_lossy());
                // The graph itself can be named logseq too. Only its internal folder holds backups.
                if e.file_type().is_dir()
                    && e.path().join("config.edn").is_file()
                    && (name == "logseq" || target_name.as_deref() == Some("logseq"))
                {
                    return false;
                }
                if e.file_type().is_dir()
                    && skipped_templates.iter().any(|tpl| {
                        e.path() == tpl
                            || e.path().starts_with(tpl)
                            || real.as_deref().is_some_and(|real| {
                                let tpl =
                                    std::fs::canonicalize(tpl).unwrap_or_else(|_| tpl.clone());
                                real == tpl || real.starts_with(&tpl)
                            })
                    })
                {
                    return false;
                }
                // A link straight into a nested vault's templates folder, reached before
                // that vault itself was walked and its templates registered above.
                if e.depth() > 0
                    && e.path_is_symlink()
                    && let Some(real) = &real
                    && real.ancestors().skip(1).any(|vault| {
                        obsidian_templates_dirs(vault).into_iter().any(|tpl| {
                            let tpl = std::fs::canonicalize(&tpl).unwrap_or(tpl);
                            real == &tpl || real.starts_with(&tpl)
                        })
                    })
                {
                    return false;
                }
                if skipped_template_files
                    .iter()
                    .any(|tpl| is_daily_template_file(e.path(), tpl))
                {
                    return false;
                }
                let is_obsidian = e.path().join(".obsidian").is_dir();
                let project = e.depth() > 0
                    && e.file_type().is_dir()
                    && (["package.json", "Cargo.toml", "pyproject.toml", "go.mod"]
                        .iter()
                        .any(|m| e.path().join(m).exists())
                        || (e.path().join(".git").exists() && !is_obsidian));
                let target_excluded = e.depth() > 0
                    && target_name
                        .as_deref()
                        .is_some_and(|target| target.starts_with('.') || target == "node_modules");
                let keep = !(name.starts_with('.') && e.depth() > 0)
                    && name != "node_modules"
                    && !target_excluded
                    && !project;
                if keep && e.file_type().is_dir() {
                    let real = real.unwrap_or_else(|| e.path().into());
                    // Skip only if an earlier walk had at least as much depth left; a
                    // shallower route re-walks (files are de-duplicated below). Each
                    // re-walk is strictly shallower, so link cycles still terminate.
                    if visited.get(&real).is_some_and(|&depth| depth <= e.depth()) {
                        return false;
                    }
                    visited.insert(real, e.depth());
                }
                if keep && e.depth() > 0 && e.file_type().is_dir() && is_obsidian {
                    skipped_templates.extend(obsidian_templates_dirs(e.path()));
                    if let Some(tpl) = obsidian_daily_template_file(e.path()) {
                        skipped_template_files.push(tpl);
                    }
                }
                keep
            })
            .flatten()
        {
            let p = entry.path();
            if is_markdown(p) && util::modified_within(p, max_age) {
                files.push((p.to_path_buf(), None));
            }
        }
    }
    for file in note_files(cfg) {
        if util::modified_within(&file, max_age) {
            files.push((file, None));
        }
    }
    for repo in repos {
        // List the folder and compare names without regard to case, so `todo.md` is read on any
        // disk, under the name it has there (#208).
        let Ok(entries) = std::fs::read_dir(repo) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let is_note = name
                .to_str()
                .is_some_and(|n| REPO_NOTE_FILES.iter().any(|f| f.eq_ignore_ascii_case(n)));
            let p = entry.path();
            if is_note && p.is_file() && util::modified_within(&p, max_age) {
                files.push((p, Some(repo.clone())));
            }
        }
    }
    files.sort();
    // A file listed by name and also found in a listed folder is read once. When one of the
    // entries carries its repo, the surviving entry keeps it, so the file's tasks keep their
    // repo whichever spelling was found first.
    let mut seen: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    let mut deduped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for (path, repo) in files {
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        match seen.get(&key) {
            Some(&at) => {
                if deduped[at].1.is_none() {
                    deduped[at].1 = repo;
                }
            }
            None => {
                seen.insert(key, deduped.len());
                deduped.push((path, repo));
            }
        }
    }
    let files = deduped;
    let mut items = Vec::new();
    let mut read = 0usize;
    for (path, repo) in &files {
        let Some(body) = util::read_text(path, 2 * 1024 * 1024) else {
            continue;
        };
        read += 1;
        let when = util::mtime(path).unwrap_or_else(Local::now);
        items.extend(lines_with_ideas(
            &body,
            "markdown",
            &util::tilde(path),
            when,
            repo.clone(),
        ));
    }
    (items, read)
}

pub fn bear() -> Option<(Vec<Item>, usize)> {
    let db = util::home().join(
        "Library/Group Containers/9K33E3U3T4.net.shinyfrog.bear/Application Data/database.sqlite",
    );
    if !db.is_file() || util::which("sqlite3").is_none() {
        return None;
    }
    let out = util::run_capture(
        Command::new("sqlite3").args([
            "-readonly",
            "-json",
            &db.to_string_lossy(),
            "select ZTITLE as t, ZTEXT as b, ZMODIFICATIONDATE as m from ZSFNOTE where ZTRASHED = 0 and ZARCHIVED = 0 order by ZMODIFICATIONDATE desc limit 300",
        ]),
        Duration::from_secs(20),
    )?;
    bear_rows(out.ok, &out.stdout, Local::now())
}

/// What `sqlite3` printed, if it succeeded. A failed run (no permission, a locked database, a
/// changed schema) prints its error on stderr and nothing on stdout, which would read as no notes.
fn bear_rows(ok: bool, raw: &str, now: DateTime<Local>) -> Option<(Vec<Item>, usize)> {
    if !ok {
        return None;
    }
    parse_bear_rows(raw, now)
}

/// Bear notes, as `sqlite3 -json` prints them, changed in the last 120 days: the same window as
/// Apple Notes and what the README says (#95). Bear stores dates as seconds since 2001-01-01.
fn parse_bear_rows(raw: &str, now: DateTime<Local>) -> Option<(Vec<Item>, usize)> {
    // `sqlite3 -json` prints nothing at all, not `[]`, when no row matches: Bear is there with
    // no notes to read, which is 0 notes, not a missing source.
    if raw.trim().is_empty() {
        return Some((Vec::new(), 0));
    }
    let rows: Vec<Value> = serde_json::from_str(raw).ok()?;
    let cutoff = now - chrono::Duration::days(120);
    let mut items = Vec::new();
    let mut notes = 0;
    for row in &rows {
        let title = row.get("t").and_then(Value::as_str).unwrap_or("untitled");
        let body = row.get("b").and_then(Value::as_str).unwrap_or("");
        let when = row
            .get("m")
            .and_then(Value::as_f64)
            .and_then(|s| Local.timestamp_opt(s as i64 + 978_307_200, 0).single())
            .unwrap_or(now);
        if when < cutoff {
            continue;
        }
        notes += 1;
        items.extend(bear_lines_with_ideas(
            body,
            "Bear",
            &format!("Bear: {title}"),
            when,
            None,
        ));
    }
    Some((items, notes))
}

pub fn apple_notes() -> Option<(Vec<Item>, usize)> {
    if !cfg!(target_os = "macos") || util::which("osascript").is_none() {
        return None;
    }
    let script = r#"const app = Application("Notes");
const cutoff = new Date(Date.now() - 120 * 86400000);
const out = [];
for (const n of app.notes()) {
  if (out.length >= 150) break;
  const m = n.modificationDate();
  if (m < cutoff) continue;
  out.push({ t: n.name(), b: n.plaintext().slice(0, 6000), m: m.toISOString() });
}
JSON.stringify(out);"#;
    let out = util::run_capture(
        Command::new("osascript").args(["-l", "JavaScript", "-e", script]),
        Duration::from_secs(90),
    )?;
    if !out.ok {
        return None;
    }
    let rows: Vec<Value> = serde_json::from_str(out.stdout.trim()).ok()?;
    let mut items = Vec::new();
    for row in &rows {
        let title = row.get("t").and_then(Value::as_str).unwrap_or("untitled");
        let body = row.get("b").and_then(Value::as_str).unwrap_or("");
        let when = row
            .get("m")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
            .unwrap_or_else(Local::now);
        items.extend(plain_lines_with_ideas(
            body,
            "Apple Notes",
            &format!("Apple Notes: {title}"),
            when,
            None,
        ));
    }
    Some((items, rows.len()))
}

pub fn apple_reminders() -> Option<(Vec<Item>, usize)> {
    if !cfg!(target_os = "macos") || util::which("osascript").is_none() {
        return None;
    }
    let script = r#"const app = Application("Reminders");
const out = [];
for (const list of app.lists()) {
  if (out.length >= 300) break;
  const listName = list.name() || "Reminders";
  let items = [];
  try {
    items = list.reminders.whose({ completed: false })();
  } catch (_) {
    continue;
  }
  for (const r of items) {
    if (out.length >= 300) break;
    let due = null;
    try {
      const d = r.dueDate();
      if (d) due = d.toISOString();
    } catch (_) {}
    let mod = null;
    try {
      const m = r.modificationDate();
      if (m) mod = m.toISOString();
    } catch (_) {}
    let body = "";
    try {
      body = r.body() || "";
    } catch (_) {}
    out.push({ l: listName, t: r.name() || "", b: body.slice(0, 2000), m: mod, d: due });
  }
}
JSON.stringify(out);"#;
    let out = util::run_capture(
        Command::new("osascript").args(["-l", "JavaScript", "-e", script]),
        Duration::from_secs(60),
    )?;
    if !out.ok {
        return None;
    }
    parse_apple_reminders(out.stdout.trim(), Local::now())
}

fn parse_apple_reminders(raw: &str, now: DateTime<Local>) -> Option<(Vec<Item>, usize)> {
    let rows: Vec<Value> = serde_json::from_str(raw).ok()?;
    let week_ago = now - chrono::Duration::days(7);
    let mut items = Vec::new();
    for row in &rows {
        if let Some(due) = row
            .get("d")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
            && due >= week_ago
            && due <= now
        {
            continue;
        }
        let list = row.get("l").and_then(Value::as_str).unwrap_or("Reminders");
        let title = row
            .get("t")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let body = row
            .get("b")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let combined = if body.is_empty() || body.eq_ignore_ascii_case(title) {
            title.to_string()
        } else if title.is_empty() {
            body.to_string()
        } else {
            format!("{title} — {body}")
        };
        let text = util::cut(&combined, 500);
        if text.trim().len() < 6 {
            continue;
        }
        let when = row
            .get("m")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
            .unwrap_or(now);
        items.push(Item {
            source: "Apple Reminders".into(),
            location: format!("Apple Reminders: {list}"),
            text,
            when,
            repo: None,
            weight: 1.5,
            ended_with: None,
        });
    }
    Some((items, rows.len()))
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
    fn memory_folders_follow_claude_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("claude-config");
        for project in ["-work-app", "-other-app"] {
            std::fs::create_dir_all(config.join("projects").join(project).join("memory")).unwrap();
        }
        // A trailing slash on the moved home does not double up.
        let moved = format!("{}/", config.display());
        let env = |key: &str| (key == "CLAUDE_CONFIG_DIR").then(|| moved.clone());
        assert_eq!(claude_projects_dir(env), config.join("projects"));
        let mut dirs = claude_memory_dirs(env);
        dirs.sort();
        assert_eq!(
            dirs,
            [
                config.join("projects/-other-app/memory"),
                config.join("projects/-work-app/memory"),
            ]
        );
        // Unset or blank, the usual folder.
        let usual = util::home().join(".claude/projects");
        assert_eq!(claude_projects_dir(|_| None), usual);
        assert_eq!(claude_projects_dir(|_| Some(" ".into())), usual);
        assert_eq!(claude_projects_dir(|_| Some("".into())), usual);
    }

    #[test]
    fn one_folder_under_two_names_is_read_once() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(
            notes.join("todo.md"),
            "- [ ] Write a changelog generator for my notes app\n",
        )
        .unwrap();
        let mut names = vec![notes.clone()];
        let link = tmp.path().join("linked-notes");
        if link_dir(&notes, &link) {
            names.push(link);
        }
        // On a case-insensitive disk (macOS, Windows) this is the same folder too.
        let upper = tmp.path().join("NOTES");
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
            toml::from_str(&format!("[sources]\nmarkdown = [{}]\n", list.join(", "))).unwrap();
        assert_eq!(note_dirs(&cfg).len(), 1);
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
    }

    #[test]
    fn linked_subfolder_is_read_once_and_a_link_back_up_does_not_loop() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        let work = tmp.path().join("work-notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            notes.join("todo.md"),
            "- [ ] Write the release notes for the beta\n",
        )
        .unwrap();
        std::fs::write(
            work.join("ideas.md"),
            "- [ ] Build a tiny menu bar token meter\n",
        )
        .unwrap();
        if !link_dir(&work, &notes.join("work")) {
            return;
        }
        // The same folder under a second name, and a link back up to the notes folder:
        // neither may make a note be read twice (or the walk loop).
        link_dir(&work, &notes.join("work-again"));
        link_dir(&notes, &notes.join("up"));
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ))
        .unwrap();
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (2, 2));
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts.iter().any(|t| t.contains("release notes")));
        assert_eq!(
            texts
                .iter()
                .filter(|t| t.contains("menu bar token meter"))
                .count(),
            1
        );
    }

    #[test]
    fn folder_first_reached_at_the_depth_limit_is_rewalked_via_a_shallow_link() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        let shared = tmp.path().join("shared-notes");
        std::fs::create_dir_all(shared.join("sub")).unwrap();
        std::fs::write(
            shared.join("sub/ideas.md"),
            "- [ ] Build a tiny menu bar token meter\n",
        )
        .unwrap();
        // The deep route puts the shared folder at the depth limit, where the walk stops, so its
        // subfolder is never entered from there. Named to sort before the shallow link
        // below, so it is the route taken first.
        let deep = notes.join("a/b/c/d/e/f/g");
        std::fs::create_dir_all(&deep).unwrap();
        if !link_dir(&shared, &deep.join("deep-link")) {
            return;
        }
        link_dir(&shared, &notes.join("z-shared"));
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ))
        .unwrap();
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("menu bar token meter"));
    }

    #[test]
    fn logseq_backups_do_not_count_as_notes() {
        let tmp = tempfile::tempdir().unwrap();
        let graph = tmp.path().join("logseq");
        let internal = graph.join("logseq");
        // Joined part by part: the location is compared as text, and on Windows a `/` inside a
        // joined part stays a `/` while the reader's path has `\`.
        let page = graph.join("pages").join("ideas.md");
        std::fs::create_dir_all(graph.join("pages")).unwrap();
        std::fs::create_dir_all(internal.join("bak/pages/ideas")).unwrap();
        std::fs::create_dir_all(internal.join("version-files/base/pages")).unwrap();
        std::fs::write(internal.join("config.edn"), "").unwrap();
        std::fs::write(&page, "- [ ] Build a tiny menu bar token meter\n").unwrap();
        std::fs::copy(&page, internal.join("bak/pages/ideas/backup.md")).unwrap();
        std::fs::copy(&page, internal.join("version-files/base/pages/ideas.md")).unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(graph.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert_eq!(items[0].location, format!("{}:1", util::tilde(&page)));
    }

    #[test]
    fn archive_folders_below_a_notes_folder_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        std::fs::create_dir_all(notes.join("Archive").join("2025")).unwrap();
        std::fs::create_dir_all(notes.join("archives")).unwrap();
        std::fs::create_dir_all(notes.join("Archived")).unwrap();
        std::fs::write(
            notes.join("todo.md"),
            "- [ ] Write the release notes for the beta\n",
        )
        .unwrap();
        std::fs::write(
            notes.join("Archive").join("2025").join("blog.md"),
            "- [ ] Port the old blog to Jekyll\n",
        )
        .unwrap();
        std::fs::write(
            notes.join("archives").join("wiki.md"),
            "- [ ] Port the old wiki to Markdown\n",
        )
        .unwrap();
        // Only the exact names are archive folders.
        std::fs::write(
            notes.join("Archived").join("kept.md"),
            "- [ ] Sort the photo library by year\n",
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(notes.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        let text = format!("{items:?}");
        assert_eq!((items.len(), files), (2, 2), "{text}");
        assert!(text.contains("release notes"), "{text}");
        assert!(
            !text.contains("old blog") && !text.contains("old wiki"),
            "{text}"
        );

        // A folder listed in `sources.markdown` is read even when it is named `Archive`.
        let mut cfg = Config::default();
        cfg.sources
            .markdown
            .push(notes.join("Archive").display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(format!("{items:?}").contains("old blog"));
    }

    #[test]
    fn default_dirs_include_logseq_icloud_graphs() {
        let logseq_icloud = "~/Library/Mobile Documents/iCloud~com~logseq~logseq/Documents";
        assert!(
            DEFAULT_DIRS.contains(&logseq_icloud),
            "DEFAULT_DIRS is missing the Logseq iCloud folder {logseq_icloud}"
        );
    }

    #[test]
    fn git_synced_obsidian_vault_is_walked_while_code_repo_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Obsidian");
        std::fs::create_dir_all(root.join("Work/.obsidian")).unwrap();
        std::fs::create_dir_all(root.join("Personal/.obsidian")).unwrap();
        std::fs::create_dir_all(root.join("Personal/.git")).unwrap();
        std::fs::create_dir_all(root.join("code-proj/.git")).unwrap();

        std::fs::write(
            root.join("Work/todo.md"),
            "- [ ] Write the release notes for the beta\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Personal/ideas.md"),
            "- [ ] Build a tiny menu bar token meter\n",
        )
        .unwrap();
        std::fs::write(
            root.join("code-proj/README.md"),
            "- [ ] Internal code project task that must be skipped\n",
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(root.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (2, 2));
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts.iter().any(|t| t.contains("release notes")));
        assert!(texts.iter().any(|t| t.contains("menu bar token meter")));
        assert!(!texts.iter().any(|t| t.contains("code project task")));
    }

    #[test]
    fn obsidian_templates_folder_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::create_dir_all(vault.join("Templates")).unwrap();
        std::fs::write(
            vault.join(".obsidian/templates.json"),
            r#"{"folder":"Templates"}"#,
        )
        .unwrap();
        std::fs::write(
            vault.join("Templates/Daily.md"),
            "# {{date}}\n- [ ] {{title}} follow-up\n",
        )
        .unwrap();
        std::fs::write(
            vault.join("ideas.md"),
            "- [ ] Ship a lightweight SQLite viewer\n",
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(vault.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("SQLite viewer"));
    }

    #[test]
    fn links_into_excluded_folders_do_not_smuggle_notes_back_in() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        for dir in [
            ".obsidian",
            "Templates",
            ".hidden",
            "node_modules/pkg",
            "logseq/bak",
        ] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        std::fs::write(
            vault.join(".obsidian/templates.json"),
            r#"{"folder":"Templates"}"#,
        )
        .unwrap();
        std::fs::write(vault.join("logseq/config.edn"), "").unwrap();
        for note in [
            "Templates/Daily.md",
            ".hidden/secret.md",
            "node_modules/pkg/readme.md",
            "logseq/bak/backup.md",
        ] {
            std::fs::write(
                vault.join(note),
                "- [ ] Excluded note that must stay excluded\n",
            )
            .unwrap();
        }
        std::fs::write(
            vault.join("ideas.md"),
            "- [ ] Ship a lightweight SQLite viewer\n",
        )
        .unwrap();
        // Differently named links into each excluded folder.
        for (target, link) in [
            ("Templates", "alias-templates"),
            (".hidden", "alias-hidden"),
            ("node_modules", "alias-modules"),
            ("logseq", "alias-logseq"),
        ] {
            if !link_dir(&vault.join(target), &vault.join(link)) {
                return;
            }
        }
        let mut cfg = Config::default();
        cfg.sources.markdown.push(vault.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("SQLite viewer"));
    }

    #[test]
    fn a_linked_repository_note_keeps_its_repository() {
        let tmp = tempfile::tempdir().unwrap();
        // Named so the notes-folder spelling sorts before the repository one.
        let notes = tmp.path().join("a-notes");
        let repo = tmp.path().join("z-repo");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("TODO.md"),
            "- [ ] Write the import script for old notes\n",
        )
        .unwrap();
        if !link_dir(&repo.join("TODO.md"), &notes.join("linked.md")) {
            return;
        }
        let mut cfg = Config::default();
        cfg.sources.markdown.push(notes.display().to_string());
        let (items, files) = markdown(&cfg, std::slice::from_ref(&repo));
        assert_eq!((items.len(), files), (1, 1));
        assert_eq!(items[0].repo.as_deref(), Some(repo.as_path()));
    }

    #[test]
    fn obsidian_daily_notes_template_outside_templates_folder_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::create_dir_all(vault.join("Meta")).unwrap();
        std::fs::write(
            vault.join(".obsidian/daily-notes.json"),
            r#"{"folder":"Daily","template":"Meta/Daily template"}"#,
        )
        .unwrap();
        std::fs::write(
            vault.join("Meta/Daily template.md"),
            "# {{date}}\n- [ ] Review the inbox and plan the day\n- [ ] {{title}} follow-up\n",
        )
        .unwrap();
        std::fs::write(
            vault.join("ideas.md"),
            "- [ ] Ship a lightweight SQLite viewer\n",
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(vault.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("SQLite viewer"));
    }

    #[test]
    fn obsidian_daily_notes_template_with_differently_cased_name_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::create_dir_all(vault.join("Meta")).unwrap();
        std::fs::write(
            vault.join(".obsidian/daily-notes.json"),
            r#"{"folder":"Daily","template":"meta/daily template"}"#,
        )
        .unwrap();
        std::fs::write(
            vault.join("Meta/Daily template.md"),
            "# {{date}}\n- [ ] Review the inbox and plan the day\n- [ ] {{title}} follow-up\n",
        )
        .unwrap();
        std::fs::write(
            vault.join("ideas.md"),
            "- [ ] Ship a lightweight SQLite viewer\n",
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(vault.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("SQLite viewer"));
    }

    #[test]
    fn obsidian_daily_notes_template_in_nested_vault_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Obsidian");
        let vault = root.join("Work");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::create_dir_all(vault.join("Meta")).unwrap();
        std::fs::write(
            vault.join(".obsidian/daily-notes.json"),
            r#"{"folder":"Daily","template":"Meta/Daily template"}"#,
        )
        .unwrap();
        std::fs::write(
            vault.join("Meta/Daily template.md"),
            "# {{date}}\n- [ ] {{title}} follow-up\n",
        )
        .unwrap();
        std::fs::write(
            vault.join("ideas.md"),
            "- [ ] Ship a lightweight SQLite viewer\n",
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.sources.markdown.push(root.display().to_string());
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("SQLite viewer"));
    }

    #[test]
    fn daily_template_match_does_not_conflate_distinct_files_differing_only_in_case() {
        let tmp = tempfile::tempdir().unwrap();
        let template = tmp.path().join("meta/daily template.md");
        let other = tmp.path().join("Meta/Daily template.md");
        std::fs::create_dir_all(template.parent().unwrap()).unwrap();
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&template, "template\n").unwrap();
        std::fs::write(&other, "a real note\n").unwrap();
        // On a case-insensitive disk both names are the one file, so there is nothing to tell apart.
        if std::fs::canonicalize(&template).unwrap() != std::fs::canonicalize(&other).unwrap() {
            assert!(is_daily_template_file(&template, &template));
            assert!(!is_daily_template_file(&other, &template));
        }
    }

    #[test]
    fn obsidian_daily_template_file_ignores_missing_empty_and_bad_config() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        assert_eq!(obsidian_daily_template_file(&vault), None);
        for config in [r#"{"template":""}"#, "not json"] {
            std::fs::write(vault.join(".obsidian/daily-notes.json"), config).unwrap();
            assert_eq!(obsidian_daily_template_file(&vault), None);
        }
    }

    #[test]
    fn templater_templates_folder_is_skipped() {
        // Both when the vault itself is walked and when it is found below the walked folder.
        for nested in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let walked = tmp.path().join("walked");
            let vault = if nested {
                walked.join("vault")
            } else {
                walked.clone()
            };
            std::fs::create_dir_all(vault.join(".obsidian/plugins/templater-obsidian")).unwrap();
            std::fs::create_dir_all(vault.join("Meta/Templates")).unwrap();
            std::fs::write(
                vault.join(".obsidian/plugins/templater-obsidian/data.json"),
                r#"{"templates_folder":"Meta/Templates"}"#,
            )
            .unwrap();
            std::fs::write(
                vault.join("Meta/Templates/Daily.md"),
                "# <% tp.date.now() %>\n- [ ] <% tp.file.title %> follow-up\n",
            )
            .unwrap();
            std::fs::write(
                vault.join("ideas.md"),
                "- [ ] Ship a lightweight SQLite viewer\n",
            )
            .unwrap();

            let mut cfg = Config::default();
            cfg.sources.markdown.push(walked.display().to_string());
            let (items, files) = markdown(&cfg, &[]);
            assert_eq!((items.len(), files), (1, 1), "nested={nested}");
            assert!(items[0].text.contains("SQLite viewer"));
        }
    }

    #[test]
    fn markdown_extensions_ignore_case() {
        for name in ["a.md", "b.markdown", "C.MD", "d.Markdown"] {
            assert!(is_markdown(Path::new(name)), "{name}");
        }
        for name in ["e.txt", "f.mdx", "md", "g.md.bak"] {
            assert!(!is_markdown(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn markdown_notes_are_read_whatever_their_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(
            notes.join("a.md"),
            "- [ ] Add a weekly digest of finished tasks\n",
        )
        .unwrap();
        std::fs::write(
            notes.join("b.markdown"),
            "- [ ] Build a tiny menu bar token meter\n",
        )
        .unwrap();
        std::fs::write(
            notes.join("C.MD"),
            "- [ ] Write a changelog generator for my notes\n",
        )
        .unwrap();
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ))
        .unwrap();
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!(files, 3);
        assert_eq!(items.len(), 3);
    }

    #[test]
    fn markdown_notes_seven_folders_deep_are_read() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        let deep = notes.join("Areas/Work/Clients/Acme/2026/Q4");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(
            deep.join("kickoff.md"),
            "- [ ] Send Acme the new invoice template\n",
        )
        .unwrap();
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ))
        .unwrap();
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert_eq!(items[0].text, "Send Acme the new invoice template");
    }

    #[test]
    fn markdown_notes_over_2mb_are_not_counted_as_read() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(
            notes.join("small.md"),
            "- [ ] Add a weekly digest of finished tasks\n",
        )
        .unwrap();
        let huge = format!(
            "- [ ] Sort the web clippings into folders\n{}",
            "A long web clipping pasted into the note.\n".repeat(60_000)
        );
        assert!(huge.len() > 2 * 1024 * 1024);
        std::fs::write(notes.join("huge.md"), huge).unwrap();
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ))
        .unwrap();
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
    }

    #[test]
    fn a_single_markdown_file_listed_in_sources_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let plans = tmp.path().join("plans");
        std::fs::create_dir_all(&plans).unwrap();
        let todo = plans.join("TODO.md");
        std::fs::write(&todo, "- [ ] Write the release notes for the beta\n").unwrap();
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            todo.display().to_string()
        ))
        .unwrap();
        let (items, files) = markdown(&cfg, &[]);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("release notes"));
        assert_eq!(items[0].location, format!("{}:1", util::tilde(&todo)));

        // Listed by name and also found in its repo, the file is still read once, and its
        // tasks keep the repo.
        let (items, files) = markdown(&cfg, std::slice::from_ref(&plans));
        assert_eq!((items.len(), files), (1, 1));
        assert_eq!(items[0].repo.as_deref(), Some(plans.as_path()));
    }

    #[test]
    fn repo_note_files_are_found_whatever_their_case() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("todo.md"),
            "- TODO: write the import script for old notes\n",
        )
        .unwrap();
        // An empty notes folder, so no default folder of the machine is read.
        let notes = tmp.path().join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let cfg: Config = toml::from_str(&format!(
            "[sources]\nmarkdown = [{:?}]\n",
            notes.display().to_string()
        ))
        .unwrap();
        let (items, _) = markdown(&cfg, &[repo]);
        let todo: Vec<_> = items
            .iter()
            .filter(|i| i.text.contains("import script"))
            .collect();
        assert_eq!(todo.len(), 1);
        assert!(
            todo[0].location.ends_with("todo.md:1"),
            "{}",
            todo[0].location
        );
    }

    #[test]
    fn parse_bear_rows_reads_no_output_as_no_notes() {
        // What `sqlite3 -json` prints when every note is trashed or archived.
        let (items, notes) = parse_bear_rows("", Local::now()).unwrap();
        assert!(items.is_empty());
        assert_eq!(notes, 0);
        assert!(parse_bear_rows("\n", Local::now()).is_some());
        // Output that is not JSON still means the read failed.
        assert!(parse_bear_rows("[{\"t\": \"cut off", Local::now()).is_none());
    }

    #[test]
    fn bear_rows_leaves_bear_out_when_sqlite3_fails() {
        // A failed `sqlite3` prints its error on stderr and nothing on stdout.
        assert!(bear_rows(false, "", Local::now()).is_none());
        // A run that succeeds with no rows is Bear with 0 notes.
        let (items, notes) = bear_rows(true, "", Local::now()).unwrap();
        assert!(items.is_empty());
        assert_eq!(notes, 0);
    }

    #[test]
    fn parse_bear_rows_skips_notes_older_than_four_months() {
        let now = Local.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap();
        let bear = |t: DateTime<Local>| (t.timestamp() - 978_307_200) as f64;
        let old = Local.with_ymd_and_hms(2025, 1, 15, 12, 0, 0).unwrap();
        let json = serde_json::json!([
            {
                "t": "New ideas",
                "b": "- [ ] Build a tiny menu bar token meter",
                "m": bear(now - chrono::Duration::days(1))
            },
            {
                "t": "Last summer",
                "b": "- [ ] Write a changelog generator for my notes",
                "m": bear(now - chrono::Duration::days(119))
            },
            {
                "t": "Old ideas",
                "b": "- [ ] Port my blog to a static site generator",
                "m": bear(old)
            }
        ])
        .to_string();

        let (items, notes) = parse_bear_rows(&json, now).unwrap();
        assert_eq!(notes, 2);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Build a tiny menu bar token meter",
                "Write a changelog generator for my notes"
            ]
        );
        assert_eq!(items[0].source, "Bear");
        assert_eq!(items[0].location, "Bear: New ideas:1");
    }

    #[test]
    fn bear_notes_keep_a_trailing_caret_word() {
        // Bear has no Obsidian block IDs: `^ERROR` is literal text.
        let now = Local.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap();
        let json = serde_json::json!([{
            "t": "Log ideas",
            "b": "- [ ] Match lines starting with ^ERROR",
            "m": (now.timestamp() - 978_307_200) as f64
        }])
        .to_string();
        let (items, notes) = parse_bear_rows(&json, now).unwrap();
        assert_eq!(notes, 1);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(texts, ["Match lines starting with ^ERROR"]);
    }

    #[test]
    fn bear_notes_keep_double_percent_as_text() {
        let now = Local.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap();
        let json = serde_json::json!([{
            "t": "Windows scripts",
            "b": "# Windows scripts\n- [ ] Rename the photos with for %%f in (*.jpg) in the batch file\n- [ ] Port the backup script from batch to PowerShell\n- [ ] Add a log file to the nightly backup job",
            "m": (now.timestamp() - 978_307_200) as f64
        }])
        .to_string();
        let (items, notes) = parse_bear_rows(&json, now).unwrap();
        assert_eq!(notes, 1);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Windows scripts\") Rename the photos with for %%f in (*.jpg) in the batch file",
                "(under \"Windows scripts\") Port the backup script from batch to PowerShell",
                "(under \"Windows scripts\") Add a log file to the nightly backup job",
            ]
        );
    }

    #[test]
    fn parse_apple_reminders_keeps_ideas_and_skips_past_week_chores() {
        let now = Local.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
        let three_days_ago = (now - chrono::Duration::days(3)).to_rfc3339();
        let month_ago = (now - chrono::Duration::days(30)).to_rfc3339();
        let next_week = (now + chrono::Duration::days(7)).to_rfc3339();
        let json = serde_json::json!([
            {
                "l": "Someday",
                "t": "Build a menu bar token monitor",
                "b": "Show remaining Codex and Claude windows",
                "m": month_ago,
                "d": null
            },
            {
                "l": "Errands",
                "t": "Buy milk and eggs from the store",
                "b": "",
                "m": three_days_ago,
                "d": three_days_ago
            },
            {
                "l": "Projects",
                "t": "Prototype local voice notes transcriber",
                "b": "",
                "m": now.to_rfc3339(),
                "d": next_week
            }
        ])
        .to_string();

        let (items, total) = parse_apple_reminders(&json, now).unwrap();
        assert_eq!(total, 3);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].source, "Apple Reminders");
        assert_eq!(items[0].location, "Apple Reminders: Someday");
        assert!(items[0].text.contains("Build a menu bar token monitor"));
        assert!(items[0].text.contains("Show remaining Codex"));
        assert_eq!(items[1].location, "Apple Reminders: Projects");
        assert!(items.iter().all(|i| !i.text.contains("Buy milk")));
    }
}
