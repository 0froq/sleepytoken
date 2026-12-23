use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;
use walkdir::WalkDir;

use super::{Item, git_root, opencode};
use crate::agents::Agent;
use crate::ideas;
use crate::util;

#[derive(Debug, Default)]
pub struct Session {
    pub scripted: bool,
    pub users: Vec<String>,
    pub last_assistant: Option<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(PartialEq)]
enum Role {
    User,
    Assistant,
}

/// The ideas in `agent`'s sessions from the last `days`, how many session files (or database
/// sessions) they came from, and what could not be read.
pub fn read_agent(agent: &Agent, days: u32, skip_under: &Path) -> (Vec<Item>, usize, Vec<String>) {
    let dbs = if agent.name == "opencode" {
        opencode::agent_databases(agent)
    } else {
        Vec::new()
    };
    read_agent_with(agent, days, skip_under, &dbs)
}

/// [`read_agent`], with the session databases to read next to the session folders.
pub(super) fn read_agent_with(
    agent: &Agent,
    days: u32,
    skip_under: &Path,
    dbs: &[PathBuf],
) -> (Vec<Item>, usize, Vec<String>) {
    let (mut items, mut files, problems) = opencode::items(&agent.name, dbs, days, skip_under);
    for dir in &agent.sessions {
        let root = util::expand(&dir.dir);
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(&root).max_depth(7).into_iter().flatten() {
            let path = entry.path();
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| dir.exts.iter().any(|x| x == e));
            if !ext_ok || !entry.file_type().is_file() {
                continue;
            }
            // Folder filters like "/chats/" are written with `/`; Windows paths use `\`. Elsewhere a
            // `\` is part of a name, so it stays.
            let shown = if cfg!(windows) {
                path.to_string_lossy().replace('\\', "/")
            } else {
                path.to_string_lossy().into_owned()
            };
            if shown.contains("/subagents/") {
                continue;
            }
            if let Some(needle) = &dir.contains
                && !shown.contains(needle.as_str())
            {
                continue;
            }
            // Gemini CLI keeps a subagent's chat in a folder named after its parent session,
            // inside `chats/`. Its user turns are prompts the main agent wrote, not yours.
            if dir.contains.as_deref() == Some("/chats/")
                && shown
                    .rsplit_once("/chats/")
                    .is_some_and(|(_, rest)| rest.contains('/'))
            {
                continue;
            }
            if !util::modified_within(path, days) {
                continue;
            }
            if path.extension().is_some_and(|e| e == "db") {
                let (more, n) = db_items(&agent.name, path, goose_db(path, days), skip_under);
                items.extend(more);
                files += n;
                continue;
            }
            let Some(session) = read_file(path) else {
                continue;
            };
            if session
                .cwd
                .as_deref()
                .is_some_and(|c| c.starts_with(skip_under))
            {
                continue;
            }
            files += 1;
            let when = util::mtime(path).unwrap_or_else(Local::now);
            items.extend(session_items(
                &agent.name,
                &util::tilde(path),
                when,
                session,
            ));
        }
    }
    (items, files, problems)
}

/// The ideas in sessions read from the database at `db`, and how many sessions gave them. A
/// session in the output folder is one of sleepytoken's own runs.
pub(super) fn db_items(
    agent: &str,
    db: &Path,
    found: Vec<(DateTime<Local>, Session)>,
    skip_under: &Path,
) -> (Vec<Item>, usize) {
    let location = util::tilde(db);
    let mut items = Vec::new();
    let mut n = 0;
    for (when, session) in found {
        if session
            .cwd
            .as_deref()
            .is_some_and(|c| c.starts_with(skip_under))
        {
            continue;
        }
        n += 1;
        items.extend(session_items(agent, &location, when, session));
    }
    (items, n)
}

fn session_items(agent: &str, location: &str, when: DateTime<Local>, s: Session) -> Vec<Item> {
    let repo = s.cwd.as_deref().and_then(git_root);
    let source = format!("{agent} session");
    let location = location.to_string();
    let mut out = Vec::new();
    let mut first = true;
    for text in s.users {
        let weight = ideas::marker_weight(&text);
        if first {
            out.push(Item {
                source: source.clone(),
                location: location.clone(),
                text: util::cut(&text, 600),
                when,
                repo: repo.clone(),
                weight: weight.max(1.0),
                ended_with: s.last_assistant.as_deref().map(|t| util::cut(t, 240)),
            });
            first = false;
        } else if weight >= 2.0 && text.chars().count() >= 40 {
            out.push(Item {
                source: source.clone(),
                location: location.clone(),
                text: util::cut(&text, 600),
                when,
                repo: repo.clone(),
                weight,
                ended_with: None,
            });
        }
    }
    out
}

/// The sessions in goose's `sessions.db` (goose 1.10 and later) with messages from the last
/// `days`, read with `sqlite3`, newest message time first. Only sessions the user ran
/// (`session_type` `user`) count: subagent and scheduled sessions hold no idea of theirs.
fn goose_db(path: &Path, days: u32) -> Vec<(DateTime<Local>, Session)> {
    if util::which("sqlite3").is_none() {
        return Vec::new();
    }
    let since = Local::now().timestamp() - i64::from(days) * 86_400;
    let query = format!(
        "select s.id as s, s.working_dir as d, m.role as r, m.content_json as c, \
         m.created_timestamp as t from messages m join sessions s on s.id = m.session_id \
         where s.session_type = 'user' and m.created_timestamp >= {since} \
         and coalesce(m.metadata_json, '') not like '%\"userVisible\":false%' \
         order by s.id, m.id"
    );
    let Some(out) = util::run_capture(
        Command::new("sqlite3").args(["-readonly", "-json", &path.to_string_lossy(), &query]),
        Duration::from_secs(20),
    ) else {
        return Vec::new();
    };
    if !out.ok {
        return Vec::new();
    }
    parse_goose_rows(&out.stdout)
}

fn parse_goose_rows(raw: &str) -> Vec<(DateTime<Local>, Session)> {
    // `sqlite3 -json` prints nothing at all when no row matches.
    let Ok(rows) = serde_json::from_str::<Vec<Value>>(raw) else {
        return Vec::new();
    };
    let mut sessions: Vec<(String, DateTime<Local>, Session)> = Vec::new();
    for row in &rows {
        let id = row.get("s").and_then(Value::as_str).unwrap_or_default();
        if sessions.last().is_none_or(|(last, _, _)| last != id) {
            sessions.push((
                id.to_string(),
                DateTime::<Local>::MIN_UTC.into(),
                Session::default(),
            ));
        }
        let Some((_, when, session)) = sessions.last_mut() else {
            continue;
        };
        if let Some(dir) = row
            .get("d")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
        {
            session.cwd = Some(PathBuf::from(dir));
        }
        if let Some(t) = row
            .get("t")
            .and_then(Value::as_i64)
            .and_then(|t| Local.timestamp_opt(t, 0).single())
        {
            *when = (*when).max(t);
        }
        let content = row
            .get("c")
            .and_then(Value::as_str)
            .and_then(|c| serde_json::from_str::<Value>(c).ok())
            .unwrap_or(Value::Null);
        let role = row.get("r").cloned().unwrap_or(Value::Null);
        absorb(
            &serde_json::json!({ "role": role, "content": content }),
            session,
            0,
        );
    }
    let mut out: Vec<(DateTime<Local>, Session)> = sessions
        .into_iter()
        .filter(|(_, _, s)| !s.users.is_empty() && !s.scripted)
        .map(|(_, when, s)| (when, s))
        .collect();
    out.sort_by_key(|(when, _)| std::cmp::Reverse(*when));
    out
}

pub fn read_file(path: &Path) -> Option<Session> {
    let mut session = Session::default();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext == "json" {
        let text = util::read_text(path, 30 * 1024 * 1024)?;
        let value: Value = serde_json::from_str(&text).ok()?;
        absorb(&value, &mut session, 0);
    } else if ext == "zst" {
        let text = util::read_text(path, 100 * 1024 * 1024)?;
        for line in text.lines() {
            absorb_line(line, &mut session);
        }
    } else {
        let file = std::fs::File::open(path).ok()?;
        for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
            if line.len() > 2 * 1024 * 1024 {
                continue;
            }
            absorb_line(&String::from_utf8_lossy(&line), &mut session);
        }
    }
    (!session.users.is_empty() && !session.scripted).then_some(session)
}

fn absorb_line(line: &str, session: &mut Session) {
    let interesting = line.contains("\"user\"")
        || line.contains("\"assistant\"")
        || line.contains("\"gemini\"")
        || line.contains("\"model\"")
        || line.contains("\"USER_INPUT\"")
        || line.contains("\"PLANNER_RESPONSE\"")
        || line.contains("\"session_meta\"")
        || (session.cwd.is_none()
            && (line.contains("\"cwd\"") || line.contains("\"working_dir\"")));
    if !interesting || line.contains("\"isSidechain\":true") {
        return;
    }
    if line.contains("\"entrypoint\":\"sdk") {
        session.scripted = true;
        return;
    }
    if let Ok(value) = serde_json::from_str::<Value>(line) {
        if value["type"] == "session_meta" && value["payload"]["source"]["subagent"].is_object() {
            session.scripted = true;
            return;
        }
        // Codex writes a `compacted` line when it compacts a session, and its
        // `replacement_history` repeats the turns the file already holds. Claude Code writes the
        // request it sent to the API as an `api-request-blob` line, which repeats them too, along
        // with the text it injected, unmarked.
        if matches!(
            value.get("type").and_then(Value::as_str),
            Some("compacted" | "api-request-blob")
        ) {
            return;
        }
        if session.cwd.is_none()
            && let Some(cwd) = find_str(&value, "cwd", 0).or_else(|| {
                // Goose session header only: a line with no role/type is
                // metadata, not a message or tool record.
                let header = value.get("role").is_none() && value.get("type").is_none();
                value
                    .get("working_dir")
                    .and_then(Value::as_str)
                    .filter(|d| header && !d.is_empty())
            })
        {
            session.cwd = Some(PathBuf::from(cwd));
        }
        // Claude Code marks the user lines it writes itself with `isMeta`: skill and slash command
        // bodies, hook feedback, system reminders, image placeholders and notices from other
        // sessions. None of them is something the user asked for, but one can still say the
        // session was scheduled, so it is read only for that.
        if value.get("isMeta") == Some(&Value::Bool(true)) {
            let mut injected = Session::default();
            absorb(&value, &mut injected, 0);
            session.scripted |= injected.scripted;
            return;
        }
        absorb(&value, session, 0);
    }
}

fn find_str<'a>(value: &'a Value, key: &str, depth: usize) -> Option<&'a str> {
    if depth > 3 {
        return None;
    }
    match value {
        Value::Object(map) => map
            .get(key)
            .and_then(Value::as_str)
            .or_else(|| map.values().find_map(|v| find_str(v, key, depth + 1))),
        _ => None,
    }
}

fn role_of(map: &serde_json::Map<String, Value>) -> Option<Role> {
    for key in ["role", "type", "author", "speaker"] {
        if let Some(r) = map.get(key).and_then(Value::as_str) {
            match r {
                "user" | "human" | "USER_INPUT" => return Some(Role::User),
                "assistant" | "gemini" | "model" | "ai" | "bot" | "PLANNER_RESPONSE" => {
                    return Some(Role::Assistant);
                }
                _ => {}
            }
        }
    }
    None
}

pub(super) fn absorb(value: &Value, session: &mut Session, depth: usize) {
    if depth > 8 {
        return;
    }
    match value {
        Value::Object(map) => {
            if let Some(role) = role_of(map) {
                if let Some(Value::Object(inner)) = map.get("message")
                    && role_of(inner).is_some()
                {
                    absorb(&map["message"], session, depth + 1);
                    return;
                }
                let raw_text = text_of(map);
                let is_agy_user = map.get("type").and_then(Value::as_str) == Some("USER_INPUT");
                let text = if is_agy_user {
                    unwrap_user_request(&raw_text)
                } else {
                    raw_text.as_str()
                };
                if role == Role::User
                    && (text.contains("[SCHEDULED TASK")
                        || text.contains("Rules for this unattended run (the user is asleep")
                        || text.contains(
                            "You are choosing work for an unattended overnight run of coding agents.",
                        ))
                {
                    session.scripted = true;
                }
                let clean = clean_text(text);
                if !clean.is_empty() {
                    match role {
                        Role::User => {
                            if session.users.len() < 200 && session.users.last() != Some(&clean) {
                                session.users.push(clean);
                            }
                        }
                        Role::Assistant => session.last_assistant = Some(clean),
                    }
                }
                return;
            }
            for v in map.values() {
                absorb(v, session, depth + 1);
            }
        }
        Value::Array(items) => {
            for v in items {
                absorb(v, session, depth + 1);
            }
        }
        _ => {}
    }
}

fn text_of(map: &serde_json::Map<String, Value>) -> String {
    for key in ["content", "text", "message", "parts"] {
        match map.get(key) {
            Some(Value::String(s)) => return s.clone(),
            Some(Value::Array(parts)) => {
                let texts: Vec<&str> = parts
                    .iter()
                    .filter(|p| {
                        let kind = p.get("type").and_then(Value::as_str).unwrap_or("text");
                        matches!(kind, "text" | "input_text" | "output_text")
                    })
                    .filter_map(|p| p.get("text").and_then(Value::as_str).or_else(|| p.as_str()))
                    .collect();
                if !texts.is_empty() {
                    return texts.join("\n");
                }
            }
            _ => {}
        }
    }
    String::new()
}

const RELAYED: &str = "The user sent a new message while you were working:";
const RELAYED_END: &str = "This is how Claude Code surfaces messages";

fn unwrap_user_request(text: &str) -> &str {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    if let Some(start) = text.find(OPEN)
        && let Some(end) = text[start + OPEN.len()..].find(CLOSE)
    {
        return &text[start + OPEN.len()..start + OPEN.len() + end];
    }
    text
}

pub fn clean_text(text: &str) -> String {
    let mut stripped = strip_tagged_blocks(text);
    if let Some(i) = stripped.find(RELAYED) {
        stripped = stripped[i + RELAYED.len()..].to_string();
        if let Some(end) = stripped.find(RELAYED_END) {
            stripped.truncate(end);
        }
    }
    let trimmed = stripped.trim();
    let noise = [
        "[Request interrupted",
        "[SCHEDULED TASK",
        "Caveat: The messages below",
        "This session is being continued",
        "Base directory for this skill",
        "The summarized conversation",
        "Your response above was cut off",
        "Tool loaded",
        // Codex writes a repository's AGENTS.md into the session as a user message.
        "# AGENTS.md instructions for ",
    ];
    if trimmed.chars().count() < 16 || noise.iter().any(|n| trimmed.starts_with(n)) {
        return String::new();
    }
    trimmed.chars().take(3000).collect()
}

fn find_open_tag_end(tail: &str) -> Option<(usize, bool)> {
    let mut quote: Option<char> = None;
    for (idx, ch) in tail.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '<' => return None,
            '>' => {
                let self_closing = tail[..idx].trim_end().ends_with('/');
                return Some((idx, self_closing));
            }
            _ => {}
        }
    }
    None
}

pub fn strip_tagged_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let name_end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(after.len());
        if name_end == 0 {
            out.push('<');
            rest = after;
            continue;
        }
        let name = &after[..name_end];
        let tail = &after[name_end..];
        if !tail.starts_with(['>', ' ', '\n', '/']) {
            out.push('<');
            rest = after;
            continue;
        }
        let Some((open_end, self_closing)) = find_open_tag_end(tail) else {
            out.push('<');
            rest = after;
            continue;
        };
        let body = &tail[open_end + 1..];
        if self_closing {
            rest = body;
            continue;
        }
        let close = format!("</{name}>");
        match body.find(&close) {
            Some(end) => rest = &body[end + close.len()..],
            None => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_reminders_but_keeps_comparisons() {
        let t = "<system-reminder>\nnoise\n</system-reminder>build a thing where a < b";
        assert_eq!(strip_tagged_blocks(t), "build a thing where a < b");
        assert_eq!(
            strip_tagged_blocks("<command-name>/clear</command-name>"),
            ""
        );
        assert_eq!(
            strip_tagged_blocks(
                "<item id=\"1\" />Please refactor the auth module<item id=\"2\">meta</item>"
            ),
            "Please refactor the auth module"
        );
        assert_eq!(
            strip_tagged_blocks("fix sort when a <b and render <b>bold</b>"),
            "fix sort when a <b and render "
        );
        let a = "make parse_line return Option<String> from parse_line";
        assert_eq!(strip_tagged_blocks(a), a);
        let b = "the sort is wrong when a <b and b <c, fix the comparator";
        assert_eq!(strip_tagged_blocks(b), b);
        assert_eq!(
            strip_tagged_blocks("<ide_opened_file path=\"a.rs\">a.rs</ide_opened_file>fix it"),
            "fix it"
        );
    }

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn reads_goose_jsonl_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"id":"s1","working_dir":"/home/me/app","name":"New session","created_at":"2026-12-14T08:00:00Z"}"#,
            r#"{"role":"user","created":1,"content":[{"type":"text","text":"add a dark mode toggle to the settings page"}]}"#,
            r#"{"role":"assistant","created":2,"content":[{"type":"text","text":"Added the toggle in settings.tsx."}]}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "g.jsonl", &body)).unwrap();
        assert_eq!(s.users, ["add a dark mode toggle to the settings page"]);
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));
    }

    #[test]
    fn goose_working_dir_ignored_on_tool_records() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"role":"tool","working_dir":"/tmp/output/task"}"#,
            r#"{"type":"tool_use","working_dir":"/tmp/output/task"}"#,
            r#"{"role":"user","cwd":"/home/me/app","content":[{"type":"text","text":"add a dark mode toggle to the settings page"}]}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "t.jsonl", &body)).unwrap();
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));
    }

    #[test]
    fn goose_working_dir_is_top_level_and_non_empty() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"payload":{"working_dir":"/tmp/output/task"}}"#,
            r#"{"role":"user","cwd":"/home/me/app","content":[{"type":"text","text":"add a dark mode toggle to the settings page"}]}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "n.jsonl", &body)).unwrap();
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));
        let body = [
            r#"{"id":"s1","working_dir":""}"#,
            r#"{"role":"user","cwd":"/home/me/app","content":[{"type":"text","text":"add a dark mode toggle to the settings page"}]}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "e.jsonl", &body)).unwrap();
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));
    }

    #[test]
    fn claude_lines_it_wrote_itself_are_not_read_as_requests() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"user","cwd":"/tmp/x","message":{"role":"user","content":"add a dark mode toggle to the settings page"}}"#,
            r##"{"type":"user","isMeta":true,"message":{"role":"user","content":"# Release Command\n\nRun the release script for this repository, then tag it."}}"##,
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Stop hook feedback: You are the coordinator for the release work."}}"#,
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"[Image: source: /tmp/screenshot-of-the-settings-page.png]"}]}}"#,
        ]
        .join("\n");

        let s = read_file(&write(dir.path(), "meta.jsonl", &body)).unwrap();

        assert_eq!(s.users, ["add a dark mode toggle to the settings page"]);
    }

    #[test]
    fn the_copy_of_a_claude_api_request_is_not_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"user","cwd":"/tmp/x","message":{"role":"user","content":"add a dark mode toggle to the settings page"}}"#,
            r#"{"type":"api-request-blob","message":{"role":"user","content":[{"type":"text","text":"Run the release script for this repository, then tag it."}]}}"#,
        ]
        .join("\n");

        let s = read_file(&write(dir.path(), "blob.jsonl", &body)).unwrap();

        assert_eq!(s.users, ["add a dark mode toggle to the settings page"]);
    }

    #[test]
    fn a_claude_line_it_wrote_itself_still_marks_a_scheduled_session() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"[SCHEDULED TASK: nightly] check the backups and report"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"add a dark mode toggle to the settings page"}}"#,
        ]
        .join("\n");

        assert!(read_file(&write(dir.path(), "scheduled.jsonl", &body)).is_none());
    }

    #[test]
    fn reads_claude_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"user","cwd":"/tmp/x","message":{"role":"user","content":"<system-reminder>skip</system-reminder>I want to build a token tracker someday"}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Sure, here is a plan for the tracker."}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ignored tool output here"}]}}"#,
            r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"sidechain prompt that is long"}}"#,
        ]
        .join("\n");
        let scripted = format!(
            "{body}\n{}",
            r#"{"type":"user","entrypoint":"sdk-cli","message":{"role":"user","content":"x"}}"#
        );
        assert!(read_file(&write(dir.path(), "b.jsonl", &scripted)).is_none());
        let s = read_file(&write(dir.path(), "a.jsonl", &body)).unwrap();
        assert_eq!(s.users, ["I want to build a token tracker someday"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Sure, here is a plan for the tracker.")
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/tmp/x")));

        let tagged = r#"{"type":"user","message":{"role":"user","content":"Fix handling of <USER_REQUEST>test</USER_REQUEST> in the XML parser."}}"#;
        let s = read_file(&write(dir.path(), "tagged.jsonl", tagged)).unwrap();
        assert_eq!(s.users, ["Fix handling of  in the XML parser."]);
    }

    #[test]
    fn reads_codex_rollout() {
        let dir = tempfile::tempdir().unwrap();
        let ask = r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"research how other agents report usage limits"}]}"#;
        let idea = r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"We should eventually look into caching the invoice totals per month"}]}"#;
        let reply = r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Here is what I found about usage limits."}]}"#;
        let summary = r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"An older reply kept in the summary."}]}"#;
        let body = [
            r#"{"type":"session_meta","payload":{"cwd":"/tmp/y","id":"1","source":"cli"}}"#.to_string(),
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /tmp/y\n\n<INSTRUCTIONS>\nUse pnpm, not npm.\n</INSTRUCTIONS>"}]}}"##.to_string(),
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#.to_string(),
            format!(r#"{{"type":"response_item","payload":{ask}}}"#),
            format!(r#"{{"type":"response_item","payload":{idea}}}"#),
            format!(r#"{{"type":"response_item","payload":{reply}}}"#),
            // Each compaction repeats the prompts so far; they are not new turns.
            format!(
                r#"{{"type":"compacted","payload":{{"message":"","replacement_history":[{ask},{idea},{summary}]}}}}"#
            ),
            format!(
                r#"{{"type":"compacted","payload":{{"message":"","replacement_history":[{ask},{idea}]}}}}"#
            ),
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "r.jsonl", &body)).unwrap();
        assert_eq!(
            s.users,
            [
                "research how other agents report usage limits",
                "We should eventually look into caching the invoice totals per month",
            ]
        );
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Here is what I found about usage limits.")
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/tmp/y")));

        let child = [
            r#"{"type":"session_meta","payload":{"id":"child","cwd":"/home/me/app","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent","depth":1}}}}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Read src/invoices/ and list every function that builds a table row"}]}}"#,
        ];
        for metadata in [
            child[0].to_string(),
            child[0].replace(r#""cwd":"/home/me/app","#, ""),
        ] {
            let body = [metadata.as_str(), child[1]].join("\n");
            assert!(read_file(&write(dir.path(), "child.jsonl", &body)).is_none());
        }
    }

    #[test]
    fn reads_gemini_chat_json() {
        let dir = tempfile::tempdir().unwrap();
        let body = r#"{"sessionId":"s","messages":[{"type":"user","content":"make a small landing page for my app"},{"type":"gemini","content":"Done, created index.html."}]}"#;
        let s = read_file(&write(dir.path(), "c.json", body)).unwrap();
        assert_eq!(s.users, ["make a small landing page for my app"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Done, created index.html.")
        );
    }

    #[test]
    fn reads_gemini_chat_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"sessionId":"s","projectHash":"h","startTime":"2026-12-14T08:00:00.000Z","kind":"main"}"#,
            r#"{"id":"1","timestamp":"2026-12-14T08:00:01.000Z","type":"user","content":[{"text":"make a small landing page for my app"}]}"#,
            r#"{"id":"2","timestamp":"2026-12-14T08:00:09.000Z","type":"gemini","content":"Done, created index.html."}"#,
            r#"{"$set":{"lastUpdated":"2026-12-14T08:00:09.000Z"}}"#,
        ]
        .join("\n");
        let s = read_file(&write(
            dir.path(),
            "session-2026-12-14T08-00-abcd1234.jsonl",
            &body,
        ))
        .unwrap();
        assert_eq!(s.users, ["make a small landing page for my app"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Done, created index.html.")
        );
    }

    #[test]
    fn gemini_reads_jsonl_chats_but_not_subagent_chats() {
        let root = tempfile::tempdir().unwrap();
        let chats = root.path().join("proj").join("chats");
        let sub = chats.join("abcd1234-parent");
        std::fs::create_dir_all(&sub).unwrap();
        let line = |text: &str| format!(r#"{{"id":"1","type":"user","content":"{text}"}}"#);
        write(
            &chats,
            "session-new.jsonl",
            &line("make a small landing page for my app"),
        );
        write(
            &chats,
            "session-old.json",
            r#"{"sessionId":"s","messages":[{"type":"user","content":"write a tiny cli to rename my photos"}]}"#,
        );
        write(
            &sub,
            "helper.jsonl",
            &line("Search the repo for every caller of parse_config"),
        );
        let mut agent = crate::agents::all(&crate::config::Config::default())
            .into_iter()
            .find(|a| a.name == "gemini")
            .unwrap();
        for s in &mut agent.sessions {
            s.dir = root.path().display().to_string();
        }
        let (items, files, _) = read_agent(&agent, 21, &root.path().join("nights"));
        assert_eq!(
            files, 2,
            "the new .jsonl chat and the old .json one, not the subagent's"
        );
        assert!(items.iter().all(|i| !i.text.contains("parse_config")));
    }

    #[test]
    fn reads_qwen_project_chats() {
        let root = tempfile::tempdir().unwrap();
        let chats = root
            .path()
            .join("projects")
            .join("-home-me-app")
            .join("chats");
        std::fs::create_dir_all(&chats).unwrap();
        let body = [
            r#"{"uuid":"u1","parentUuid":null,"sessionId":"s","timestamp":"2026-12-14T08:00:01.000Z","type":"user","cwd":"/home/me/app","version":"0.5.0","message":{"role":"user","parts":[{"text":"add a dark mode toggle to the settings page"}]}}"#,
            r#"{"uuid":"u2","parentUuid":"u1","sessionId":"s","timestamp":"2026-12-14T08:00:02.000Z","type":"tool_result","cwd":"/home/me/app","message":{"role":"user","parts":[{"functionResponse":{"name":"read_file","response":{"output":"..."}}}]}}"#,
            r#"{"uuid":"u3","parentUuid":"u2","sessionId":"s","timestamp":"2026-12-14T08:00:09.000Z","type":"assistant","cwd":"/home/me/app","message":{"role":"model","parts":[{"text":"Added the toggle in settings.tsx."}]}}"#,
        ]
        .join("\n");
        write(&chats, "s.jsonl", &body);
        let s = read_file(&chats.join("s.jsonl")).unwrap();
        assert_eq!(s.users, ["add a dark mode toggle to the settings page"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Added the toggle in settings.tsx.")
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));

        let mut agent = crate::agents::all(&crate::config::Config::default())
            .into_iter()
            .find(|a| a.name == "qwen")
            .unwrap();
        for s in &mut agent.sessions {
            s.dir = s
                .dir
                .replacen("~/.qwen", &root.path().display().to_string(), 1);
        }
        let (items, files, _) = read_agent(&agent, 21, &root.path().join("nights"));
        assert_eq!(files, 1);
        assert_eq!(items[0].text, "add a dark mode toggle to the settings page");
    }

    #[test]
    fn reads_goose_sessions_db() {
        if util::which("sqlite3").is_none() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("sessions.db");
        let now = Local::now().timestamp();
        let old = now - 40 * 86_400;
        let text = |t: &str| format!(r#"[{{"type":"text","text":"{t}"}}]"#);
        let sql = format!(
            "create table sessions (id text primary key, session_type text not null default 'user', working_dir text not null);
             create table messages (id integer primary key autoincrement, message_id text, session_id text not null, role text not null, content_json text not null, created_timestamp integer not null, metadata_json text);
             insert into sessions values ('20261214_1', 'user', '/home/me/app'), ('20261214_2', 'sub_agent', '/home/me/app'), ('20261101_1', 'user', '/home/me/old');
             insert into messages (session_id, role, content_json, created_timestamp, metadata_json) values
               ('20261214_1', 'user', '{a}', {now}, '{{\"userVisible\":true,\"agentVisible\":true}}'),
               ('20261214_1', 'user', '{h}', {now}, '{{\"userVisible\":false,\"agentVisible\":true}}'),
               ('20261214_1', 'assistant', '{b}', {now}, null),
               ('20261214_2', 'user', '{c}', {now}, null),
               ('20261101_1', 'user', '{d}', {old}, null);",
            a = text("add a dark mode toggle to the settings page"),
            h = text("a hidden note the agent added for itself"),
            b = text("Added the toggle in settings.tsx."),
            c = text("search the repo for every caller of parse_config"),
            d = text("an idea from last month that is out of the window"),
        );
        let made = Command::new("sqlite3").arg(&db).arg(&sql).output().unwrap();
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );

        let found = goose_db(&db, 21);
        assert_eq!(found.len(), 1, "only the user's session in the window");
        let s = &found[0].1;
        assert_eq!(s.users, ["add a dark mode toggle to the settings page"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Added the toggle in settings.tsx.")
        );
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));

        let mut agent = crate::agents::all(&crate::config::Config::default())
            .into_iter()
            .find(|a| a.name == "goose")
            .unwrap();
        for s in &mut agent.sessions {
            s.dir = root.path().display().to_string();
        }
        let (items, files, _) = read_agent(&agent, 21, &root.path().join("nights"));
        assert_eq!(files, 1);
        assert_eq!(items[0].text, "add a dark mode toggle to the settings page");
        assert!(items[0].location.ends_with("sessions.db"));
        // An empty database is no session, not an error.
        assert!(parse_goose_rows("").is_empty());
    }

    #[test]
    fn folder_filters_match_on_every_platform() {
        let root = tempfile::tempdir().unwrap();
        let chat = r#"{"sessionId":"s","messages":[{"type":"user","content":"make a small landing page for my app"}]}"#;
        for dir in ["proj/chats", "proj/logs", "proj/subagents/chats"] {
            let dir = dir
                .split('/')
                .fold(root.path().to_path_buf(), |p, part| p.join(part));
            std::fs::create_dir_all(&dir).unwrap();
            write(&dir, "s.json", chat);
        }
        let agent = Agent {
            name: "gemini".into(),
            command: vec![],
            limit_patterns: vec![],
            sessions: vec![crate::agents::SessionDir {
                dir: root.path().display().to_string(),
                exts: vec!["json".into()],
                contains: Some("/chats/".into()),
            }],
            usage: crate::agents::UsageKind::None,
            reserve_percent: None,
            daily_requests: None,
            stop: None,
            path: None,
            like: None,
            env: Vec::new(),
        };
        let elsewhere = root.path().join("nights");
        let (items, files, _) = read_agent(&agent, 21, &elsewhere);
        assert_eq!(
            files, 1,
            "only proj/chats/s.json is a chat outside subagents"
        );
        assert!(items[0].location.contains("chats"));
    }

    #[test]
    fn reads_agy_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nbuild a menu bar monitor for leftover quota\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n2026-12-09\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nignored\n</USER_SETTINGS_CHANGE>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command"}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"should be ignored tool output"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Drafted the menu bar monitor plan."}"#,
        ]
        .join("\n");
        let s = read_file(&write(dir.path(), "transcript.jsonl", &body)).unwrap();
        assert_eq!(s.users, ["build a menu bar monitor for leftover quota"]);
        assert_eq!(
            s.last_assistant.as_deref(),
            Some("Drafted the menu bar monitor plan.")
        );

        let scripted = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nRead TASK.md.\nRules for this unattended run (the user is asleep and will read your work in the morning):\n</USER_REQUEST>"}"#;
        assert!(read_file(&write(dir.path(), "scripted.jsonl", scripted)).is_none());
    }
}
