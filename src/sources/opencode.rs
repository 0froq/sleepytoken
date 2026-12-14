//! OpenCode sessions in its SQLite database, `opencode.db`.
//!
//! OpenCode 1.2 moved sessions from `storage/**/*.json` into `opencode.db`, in the tables
//! `session`, `message` and `part`. OpenCode 2 keeps them in `session_v2`, `session_message` and
//! `session_part`, and a database upgraded from 1.x can hold both. The database is opened
//! read-only with the SQLite built into sleepytoken: OpenCode 2 has no `opencode db` query command,
//! and `sqlite3` may not be installed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, TimeZone};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;

use super::Item;
use super::sessions::{Session, absorb, db_items};
use crate::agents::Agent;
use crate::util;

/// How long `opencode debug paths db` may take before it is stopped.
const CLI_LIMIT: Duration = Duration::from_secs(15);
/// How long the queries on one database may run before SQLite interrupts them.
const QUERY_LIMIT: Duration = Duration::from_secs(30);
/// How long a query waits on a database OpenCode is writing to.
const BUSY_WAIT: Duration = Duration::from_secs(5);
/// The most turns kept from one query, so a huge database cannot fill memory. A turn the checks
/// below drop, like a tool-only or empty message, does not count: long sessions are full of them.
const MAX_ROWS: usize = 50_000;

/// OpenCode's data folder: `$XDG_DATA_HOME/opencode`, or `~/.local/share/opencode` on every
/// platform, Windows and macOS included, as `opencode debug paths` prints it.
pub fn data_dir(env: &impl Fn(&str) -> Option<String>, home: &Path) -> PathBuf {
    match env("XDG_DATA_HOME").filter(|v| !v.trim().is_empty()) {
        Some(dir) => PathBuf::from(dir).join("opencode"),
        None => home.join(".local").join("share").join("opencode"),
    }
}

/// The database `OPENCODE_DB` names: an absolute path as it is, a relative one inside the data
/// folder. `:memory:` is a database that is never on disk.
fn env_db(env: &impl Fn(&str) -> Option<String>, data: &Path) -> Option<PathBuf> {
    let raw = env("OPENCODE_DB").filter(|v| !v.trim().is_empty())?;
    if raw == ":memory:" {
        return None;
    }
    let path = PathBuf::from(raw);
    Some(if path.is_absolute() {
        path
    } else {
        data.join(path)
    })
}

/// Every OpenCode database on disk: the one `OPENCODE_DB` names, the one `cli` reports, then
/// `opencode.db` and the `opencode-<channel>.db` of other release channels in the data folder.
/// `cli` runs only when the data folder exists, since OpenCode creates its folders when it starts.
pub fn databases(
    env: &impl Fn(&str) -> Option<String>,
    home: &Path,
    cli: impl FnOnce() -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let data = data_dir(env, home);
    let mut found: Vec<PathBuf> = env_db(env, &data).into_iter().collect();
    if data.is_dir() {
        found.extend(cli());
        found.push(data.join("opencode.db"));
        let mut channels: Vec<PathBuf> = std::fs::read_dir(&data)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("opencode-") && n.ends_with(".db"))
            })
            .collect();
        channels.sort();
        found.extend(channels);
    }
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|p| p.is_file())
        .filter(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect()
}

/// The database path `opencode debug paths db` prints (OpenCode 2). It follows the release
/// channel the installed OpenCode was built for. OpenCode 1 has no such command.
pub fn cli_db_path(bin: &Path) -> Option<PathBuf> {
    let argv = util::launcher(bin);
    let (program, first) = argv.split_first()?;
    let out = util::run_capture(
        Command::new(program)
            .args(first)
            .args(["debug", "paths", "db"]),
        CLI_LIMIT,
    )?;
    if !out.ok {
        return None;
    }
    parse_cli_path(&out.stdout)
}

/// One line holding an absolute path to a `.db` file. Anything else, like the full table of
/// paths an older OpenCode prints, is not an answer.
fn parse_cli_path(stdout: &str) -> Option<PathBuf> {
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let path = PathBuf::from(line);
    (path.is_absolute() && path.extension().is_some_and(|e| e == "db")).then_some(path)
}

/// The OpenCode databases (OpenCode 1.2 and later) on this machine, read next to the older
/// `storage` files.
pub fn agent_databases(agent: &Agent) -> Vec<PathBuf> {
    let env = |key: &str| std::env::var(key).ok();
    // A custom command, like a wrapper script, may not answer `debug paths db`.
    let cli = || {
        agent
            .path
            .as_deref()
            .filter(|p| p.file_stem().is_some_and(|s| s == "opencode"))
            .and_then(cli_db_path)
    };
    databases(&env, &util::home(), cli)
}

/// The ideas in the databases `dbs`, how many sessions gave them, and the databases that could
/// not be read: those are reported, not taken for databases without sessions.
pub fn items(
    agent: &str,
    dbs: &[PathBuf],
    days: u32,
    skip_under: &Path,
) -> (Vec<Item>, usize, Vec<String>) {
    let (mut items, mut files, mut problems) = (Vec::new(), 0, Vec::new());
    for db in dbs {
        match read(db, days) {
            Ok(found) => {
                let (more, n) = db_items(agent, db, found, skip_under);
                items.extend(more);
                files += n;
            }
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    (items, files, problems)
}

/// One user or assistant turn, as the queries return it.
#[derive(Debug, Clone, PartialEq)]
struct Turn {
    session: String,
    directory: Option<String>,
    /// When the session was created, in milliseconds: sessions are kept in this order.
    started: i64,
    user: bool,
    text: String,
    /// When the message was created, in milliseconds.
    at: i64,
}

/// The sessions in `db` with messages from the last `days`, newest first.
pub fn read(db: &Path, days: u32) -> Result<Vec<(DateTime<Local>, Session)>> {
    let since = (Local::now().timestamp() - i64::from(days) * 86_400) * 1000;
    let turns = query(db, since).with_context(|| format!("could not read {}", util::tilde(db)))?;
    Ok(sessions(turns))
}

fn open(db: &Path) -> rusqlite::Result<Connection> {
    // Read-only, and without SQLITE_OPEN_CREATE: a missing file is an error, never a new database.
    // The WAL is read too, so a session OpenCode has not checkpointed yet is still seen.
    let mut conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_WAIT)?;
    let start = Instant::now();
    conn.progress_handler(10_000, Some(move || start.elapsed() > QUERY_LIMIT))?;
    Ok(conn)
}

fn query(db: &Path, since: i64) -> Result<Vec<Turn>> {
    let conn = open(db)?;
    // One read transaction for the table check and every read: OpenCode commits a revert between
    // two queries, and a session is read from one snapshot of its messages.
    let tx = conn.unchecked_transaction()?;
    let tables: HashSet<String> = tx
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let has = |names: &[&str]| names.iter().all(|n| tables.contains(*n));
    let v2 = has(&["session_v2", "session_message"]);
    let v1 = has(&["session", "message", "part"]);
    // OpenCode 2 databases from before forks have no `fork_session_id` to match a copy on.
    let forks = v2
        && tx
            .prepare(
                "SELECT count(*) FROM pragma_table_info('session_v2') \
                 WHERE name = 'fork_session_id'",
            )?
            .query_row([], |r| r.get::<_, i64>(0))?
            > 0;
    let mut turns = Vec::new();
    if v2 {
        let not_copied = if forks { NOT_A_FORK_COPY } else { "" };
        let assistant = if tables.contains("session_part") {
            V2_ASSISTANT_PARTS
        } else {
            V2_ASSISTANT
        };
        for sql in [V2_USERS, assistant] {
            turns.extend(rows(
                &tx,
                &format!("{sql}{not_copied}{NEWEST_FIRST}"),
                since,
            )?);
        }
    }
    if v1 {
        // A session OpenCode 2 has moved to `session_v2` is read there only.
        let sql = if v2 {
            format!(
                "{V1_TURNS} AND NOT EXISTS (SELECT 1 FROM session_message sm WHERE sm.session_id = s.id)"
            )
        } else {
            V1_TURNS.to_string()
        };
        turns.extend(rows(&tx, &format!("{sql}{NEWEST_FIRST_V1}"), since)?);
    }
    tx.commit()?;
    Ok(turns)
}

fn rows(conn: &Connection, sql: &str, since: i64) -> rusqlite::Result<Vec<Turn>> {
    let mut stmt = conn.prepare(sql)?;
    let mut found = stmt.query_map([since], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<i64>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in found.by_ref() {
        if out.len() >= MAX_ROWS {
            break;
        }
        let (session, directory, started, role, text, at) = row?;
        let (Some(session), Some(role), Some(text), Some(at)) = (session, role, text, at) else {
            continue;
        };
        if !matches!(role.as_str(), "user" | "assistant") || text.trim().is_empty() {
            continue;
        }
        out.push(Turn {
            session,
            directory: directory.filter(|d| !d.trim().is_empty()),
            started: started.unwrap_or(at),
            user: role == "user",
            text,
            at,
        });
    }
    // Oldest first again, so turns that share a time stay in the order they were written.
    out.reverse();
    Ok(out)
}

/// `$col` when it is valid JSON, NULL otherwise: `json_extract` on malformed JSON is an error
/// that would end the whole query, and SQLite does not promise to test `json_valid` first in a
/// `WHERE`, while `CASE` does test in order.
macro_rules! valid {
    ($col:literal) => {
        concat!("(CASE WHEN json_valid(", $col, ") THEN ", $col, " END)")
    };
}

/// Sessions the user started: subagent sessions (with a parent) hold prompts the main agent
/// wrote, and archived ones are put away, as Bear's archived notes are.
macro_rules! started_by_user {
    () => {
        "s.parent_id IS NULL AND s.time_archived IS NULL"
    };
}

/// The text parts of an OpenCode 2 assistant message kept in `data.content`, joined. Reasoning
/// and tool parts, with their output, stay in the database.
macro_rules! inline_text {
    () => {
        "(SELECT group_concat(json_extract(c.value, '$.text'), char(10)) FROM json_each(CASE \
           WHEN NOT json_valid(m.data) THEN '[]' \
           WHEN json_type(m.data, '$.content') = 'array' THEN json_extract(m.data, '$.content') \
           ELSE '[]' END) c \
         WHERE (CASE WHEN c.type = 'object' THEN json_extract(c.value, '$.type') END) = 'text')"
    };
}

macro_rules! v2_messages {
    ($type:literal) => {
        concat!(
            " FROM session_message m JOIN session_v2 s ON s.id = m.session_id WHERE m.type = '",
            $type,
            "' AND m.time_created >= ?1 AND ",
            started_by_user!()
        )
    };
}

/// A fork copies its parent's messages, `seq`, type and times included, and names the parent in
/// `fork_session_id`; its own messages come after the copies in `seq`. A copy is not the fork's
/// own work, whether or not the parent is read itself: a fork of an archived session keeps only
/// what was added after the fork. The parent goes on after the fork, so a time alone can match a
/// message the fork never copied. The lookup uses OpenCode's `(session_id, time_created)` index
/// on `session_message`.
const NOT_A_FORK_COPY: &str = " AND NOT EXISTS (SELECT 1 FROM session_message pm \
     WHERE pm.session_id = s.fork_session_id AND pm.time_created = m.time_created \
     AND pm.seq = m.seq AND pm.type = m.type)";

/// Newest first, so the row budget keeps the newest turns of a database too large to read whole;
/// `sessions` puts them back in order.
const NEWEST_FIRST: &str = " ORDER BY s.time_created DESC, s.id DESC, m.seq DESC";
const NEWEST_FIRST_V1: &str =
    " ORDER BY s.time_created DESC, s.id DESC, m.time_created DESC, m.id DESC";

/// What the user typed. Messages OpenCode adds itself have types of their own (`synthetic`,
/// `system`, `compaction`), and tool output lives in assistant messages.
const V2_USERS: &str = concat!(
    "SELECT s.id, s.directory, s.time_created, 'user', json_extract(",
    valid!("m.data"),
    ", '$.text'), m.time_created",
    v2_messages!("user")
);

const V2_ASSISTANT: &str = concat!(
    "SELECT s.id, s.directory, s.time_created, 'assistant', ",
    inline_text!(),
    ", m.time_created",
    v2_messages!("assistant")
);

/// OpenCode 2 can keep an assistant message's parts in `session_part`, leaving `data.content`
/// empty: the text parts there come first, the inline ones otherwise.
const V2_ASSISTANT_PARTS: &str = concat!(
    "SELECT s.id, s.directory, s.time_created, 'assistant', coalesce(\
     (SELECT group_concat(t, char(10)) FROM (SELECT json_extract(p.data, '$.text') AS t \
       FROM session_part p WHERE p.message_id = m.id AND p.type = 'text' AND json_valid(p.data) \
       ORDER BY p.ordinal)), ",
    inline_text!(),
    "), m.time_created",
    v2_messages!("assistant")
);

/// OpenCode 1: the role is in `message.data`, the words in its `text` parts. A part OpenCode
/// added (`synthetic`) or left out of the conversation (`ignored`) is not the user's, and an
/// assistant `summary` message is a compaction summary, not a reply.
const V1_TURNS: &str = concat!(
    "SELECT s.id, s.directory, s.time_created, json_extract(",
    valid!("m.data"),
    ", '$.role'), (SELECT group_concat(t, char(10)) FROM (SELECT json_extract(",
    valid!("p.data"),
    ", '$.text') AS t FROM part p WHERE p.message_id = m.id AND json_extract(",
    valid!("p.data"),
    ", '$.type') = 'text' AND json_type(",
    valid!("p.data"),
    ", '$.synthetic') IS NOT 'true' AND json_type(",
    valid!("p.data"),
    ", '$.ignored') IS NOT 'true' ORDER BY p.id)), m.time_created \
     FROM message m JOIN session s ON s.id = m.session_id WHERE m.time_created >= ?1 AND ",
    started_by_user!(),
    " AND json_type(",
    valid!("m.data"),
    ", '$.summary') IS NOT 'true'"
);

/// Turns grouped into sessions, newest first. A prompt already seen with the same text and time is
/// a copy: a fork copies its parent's messages, times included, and a session moved from the
/// OpenCode 1 tables to the OpenCode 2 ones keeps them too.
fn sessions(mut turns: Vec<Turn>) -> Vec<(DateTime<Local>, Session)> {
    turns.sort_by(|a, b| {
        (a.started, &a.session, a.at, !a.user).cmp(&(b.started, &b.session, b.at, !b.user))
    });
    let mut seen: HashSet<(i64, String)> = HashSet::new();
    let mut out: Vec<(String, i64, Session)> = Vec::new();
    for turn in turns {
        if out.last().is_none_or(|(id, _, _)| *id != turn.session) {
            out.push((turn.session.clone(), turn.at, Session::default()));
        }
        let Some((_, when, session)) = out.last_mut() else {
            continue;
        };
        if session.cwd.is_none() {
            session.cwd = turn.directory.as_deref().map(PathBuf::from);
        }
        *when = (*when).max(turn.at);
        if turn.user && !seen.insert((turn.at, turn.text.trim().to_string())) {
            continue;
        }
        let role = if turn.user { "user" } else { "assistant" };
        absorb(&json!({ "role": role, "content": turn.text }), session, 0);
    }
    let mut found: Vec<(DateTime<Local>, Session)> = out
        .into_iter()
        .filter(|(_, _, s)| !s.users.is_empty() && !s.scripted)
        .filter_map(|(_, when, s)| Some((Local.timestamp_millis_opt(when).single()?, s)))
        .collect();
    found.sort_by_key(|(when, _)| std::cmp::Reverse(*when));
    found
}

#[cfg(test)]
#[path = "opencode_tests.rs"]
mod tests;
