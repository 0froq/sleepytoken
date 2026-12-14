use std::cell::Cell;
use std::collections::HashMap;

use rusqlite::params;

use super::*;
use crate::sources::sessions::read_agent_with;

const DAY_MS: i64 = 86_400_000;

fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

/// The OpenCode 2 tables, with the columns sleepytoken reads, named and typed as OpenCode 2.5
/// creates them.
const V2_SCHEMA: &str = "
    CREATE TABLE session_v2 (id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
      fork_session_id text, fork_boundary text, slug text NOT NULL, directory text NOT NULL,
      title text, version text NOT NULL, time_created integer NOT NULL,
      time_updated integer NOT NULL, time_archived integer);
    CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL, type text NOT NULL,
      seq integer NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL,
      data text NOT NULL);
    CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL,
      ordinal integer NOT NULL, type text NOT NULL, call_id text, time_created integer NOT NULL,
      time_updated integer NOT NULL, data text NOT NULL,
      CONSTRAINT session_part_pk PRIMARY KEY(message_id, ordinal));";

/// The OpenCode 1 tables as its first database migration creates them.
const V1_SCHEMA: &str = "
    CREATE TABLE session (id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
      slug text NOT NULL, directory text NOT NULL, title text NOT NULL, version text NOT NULL,
      share_url text, summary_additions integer, summary_deletions integer, summary_files integer,
      summary_diffs text, revert text, permission text, time_created integer NOT NULL,
      time_updated integer NOT NULL, time_compacting integer, time_archived integer);
    CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL,
      time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
    CREATE TABLE part (id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
      time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);";

struct Db {
    _dir: tempfile::TempDir,
    path: PathBuf,
    conn: Connection,
}

fn db(schema: &str) -> Db {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(schema).unwrap();
    Db {
        _dir: dir,
        path,
        conn,
    }
}

struct V2Session<'a> {
    id: &'a str,
    dir: &'a str,
    created: i64,
    parent: Option<&'a str>,
    fork_of: Option<&'a str>,
    archived: Option<i64>,
}

impl Db {
    fn v2_session(&self, s: V2Session) {
        self.conn
            .execute(
                "INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, slug, directory, \
                 version, time_created, time_updated, time_archived) \
                 VALUES (?1, 'p', ?2, ?3, 'slug', ?4, '2.5.1', ?5, ?5, ?6)",
                params![s.id, s.parent, s.fork_of, s.dir, s.created, s.archived],
            )
            .unwrap();
    }

    fn v2_message(&self, id: &str, session: &str, kind: &str, seq: i64, at: i64, data: &str) {
        self.conn
            .execute(
                "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                params![id, session, kind, seq, at, data],
            )
            .unwrap();
    }

    fn v2_part(&self, message: &str, session: &str, ordinal: i64, kind: &str, data: &str) {
        self.conn
            .execute(
                "INSERT INTO session_part VALUES (?1, ?2, ?3, ?4, NULL, 0, 0, ?5)",
                params![message, session, ordinal, kind, data],
            )
            .unwrap();
    }

    fn v1_session(
        &self,
        id: &str,
        dir: &str,
        created: i64,
        parent: Option<&str>,
        archived: Option<i64>,
    ) {
        self.conn
            .execute(
                "INSERT INTO session (id, project_id, parent_id, slug, directory, title, version, \
                 time_created, time_updated, time_archived) \
                 VALUES (?1, 'p', ?2, 'slug', ?3, 'title', '1.19.6', ?4, ?4, ?5)",
                params![id, parent, dir, created, archived],
            )
            .unwrap();
    }

    fn v1_message(&self, id: &str, session: &str, at: i64, data: &str) {
        self.conn
            .execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
                params![id, session, at, data],
            )
            .unwrap();
    }

    fn v1_part(&self, id: &str, message: &str, session: &str, data: &str) {
        self.conn
            .execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, 0, 0, ?4)",
                params![id, message, session, data],
            )
            .unwrap();
    }
}

fn user(text: &str) -> String {
    json!({ "time": { "created": 0 }, "text": text, "files": [], "agents": [] }).to_string()
}

fn assistant(content: serde_json::Value) -> String {
    json!({ "time": { "created": 0 }, "agent": "build", "content": content }).to_string()
}

fn by_cwd(found: &[(DateTime<Local>, Session)]) -> HashMap<String, &Session> {
    found
        .iter()
        .map(|(_, s)| (s.cwd.as_ref().unwrap().display().to_string(), s))
        .collect()
}

#[test]
fn reads_opencode_2_sessions() {
    let d = db(V2_SCHEMA);
    let t = now_ms() - 3_600_000;
    let main = |id, dir, created| V2Session {
        id,
        dir,
        created,
        parent: None,
        fork_of: None,
        archived: None,
    };
    d.v2_session(main("ses_a", "/home/me/app", t));
    d.v2_message(
        "m1",
        "ses_a",
        "user",
        1,
        t + 1,
        &user("add a dark mode toggle to the settings page"),
    );
    d.v2_message(
        "m2",
        "ses_a",
        "synthetic",
        2,
        t + 2,
        r#"{"time":{"created":0},"text":"Instructions from: /home/me/app/AGENTS.md and a long rule"}"#,
    );
    d.v2_message(
        "m3",
        "ses_a",
        "system",
        3,
        t + 3,
        r#"{"time":{"created":0},"text":"Today's date is now: Mon Dec 14 2026"}"#,
    );
    d.v2_message(
        "m4",
        "ses_a",
        "assistant",
        4,
        t + 4,
        &assistant(json!([
            { "type": "reasoning", "text": "thinking about where the settings live" },
            { "type": "tool", "id": "call_1", "name": "read", "state": { "output": "TOOL OUTPUT the user never typed" } },
            { "type": "text", "text": "Added the toggle in settings.tsx." }
        ])),
    );
    d.v2_message(
        "m5",
        "ses_a",
        "user",
        5,
        t + 5,
        &user("also make the toggle remember the choice"),
    );
    // OpenCode 2.4 and later keep the parts of an assistant message in `session_part`.
    d.v2_message("m6", "ses_a", "assistant", 6, t + 6, &assistant(json!([])));
    d.v2_part(
        "m6",
        "ses_a",
        0,
        "reasoning",
        r#"{"type":"reasoning","text":"hidden thought"}"#,
    );
    d.v2_part(
        "m6",
        "ses_a",
        1,
        "tool",
        r#"{"type":"tool","id":"c2","state":{"output":"TOOL OUTPUT again"}}"#,
    );
    d.v2_part(
        "m6",
        "ses_a",
        2,
        "text",
        r#"{"type":"text","text":"Saved the choice in localStorage."}"#,
    );

    // A newer session, in a Windows folder.
    d.v2_session(main("ses_b", "C:/Users/me/code/site", t + 100));
    d.v2_message(
        "b1",
        "ses_b",
        "user",
        1,
        t + 101,
        &user("write a tiny cli to rename my photos"),
    );
    // Malformed and empty rows are skipped, not errors.
    d.v2_message("b2", "ses_b", "user", 2, t + 102, "{not json");
    d.v2_message("b3", "ses_b", "user", 3, t + 103, &user(""));
    d.v2_message(
        "b4",
        "ses_b",
        "assistant",
        4,
        t + 104,
        r#"{"content":"not a list"}"#,
    );
    d.v2_message(
        "b5",
        "ses_b",
        "assistant",
        5,
        t + 105,
        r#"{"content":[1,"x",null]}"#,
    );

    let found = read(&d.path, 21).unwrap();
    assert_eq!(found.len(), 2);
    let (newest, _) = &found[0];
    assert_eq!(
        found[0].1.cwd.as_deref(),
        Some(Path::new("C:/Users/me/code/site"))
    );
    assert!(*newest > found[1].0, "newest first");

    let s = by_cwd(&found);
    let a = s["/home/me/app"];
    assert_eq!(
        a.users,
        [
            "add a dark mode toggle to the settings page",
            "also make the toggle remember the choice"
        ]
    );
    assert_eq!(
        a.last_assistant.as_deref(),
        Some("Saved the choice in localStorage.")
    );
    let b = s["C:/Users/me/code/site"];
    assert_eq!(b.users, ["write a tiny cli to rename my photos"]);
    assert_eq!(b.last_assistant, None);
    let all = format!("{found:?}");
    for hidden in [
        "TOOL OUTPUT",
        "thinking about",
        "hidden thought",
        "Instructions from",
        "Today's date",
    ] {
        assert!(!all.contains(hidden), "{hidden}");
    }
}

#[test]
fn skips_subagents_archived_forks_and_old_sessions() {
    let d = db(V2_SCHEMA);
    let t = now_ms() - 3_600_000;
    let prompt = "add a dark mode toggle to the settings page";
    let session = |id, parent, fork_of, archived, created| V2Session {
        id,
        dir: "/home/me/app",
        created,
        parent,
        fork_of,
        archived,
    };
    d.v2_session(session("ses_main", None, None, None, t));
    d.v2_message("m1", "ses_main", "user", 1, t + 1, &user(prompt));
    d.v2_message(
        "m2",
        "ses_main",
        "assistant",
        2,
        t + 2,
        &assistant(json!([{ "type": "text", "text": "Done." }])),
    );

    // A fork copies its parent's messages, times included, and adds its own.
    d.v2_session(session("ses_fork", None, Some("ses_main"), None, t + 10));
    d.v2_message("f1", "ses_fork", "user", 1, t + 1, &user(prompt));
    d.v2_message(
        "f2",
        "ses_fork",
        "assistant",
        2,
        t + 2,
        &assistant(json!([{ "type": "text", "text": "Done." }])),
    );
    d.v2_message(
        "f3",
        "ses_fork",
        "user",
        3,
        t + 20,
        &user("try the toggle as a switch instead"),
    );
    // A fork with nothing new is no session of its own.
    d.v2_session(session("ses_fork2", None, Some("ses_main"), None, t + 30));
    d.v2_message("g1", "ses_fork2", "user", 1, t + 1, &user(prompt));

    // The parent is archived, but its fork is still open: the copies stay out too, which the
    // archived parent's own exclusion from the queries cannot show.
    d.v2_session(session("ses_arch_main", None, None, Some(t + 100), t + 70));
    d.v2_message(
        "h1",
        "ses_arch_main",
        "user",
        1,
        t + 71,
        &user("an archived idea with a live fork"),
    );
    d.v2_message(
        "h2",
        "ses_arch_main",
        "assistant",
        2,
        t + 72,
        &assistant(json!([{ "type": "text", "text": "Answered before archiving." }])),
    );
    d.v2_session(session(
        "ses_fork3",
        None,
        Some("ses_arch_main"),
        None,
        t + 110,
    ));
    d.v2_message(
        "h3",
        "ses_fork3",
        "user",
        1,
        t + 71,
        &user("an archived idea with a live fork"),
    );
    d.v2_message(
        "h4",
        "ses_fork3",
        "assistant",
        2,
        t + 72,
        &assistant(json!([{ "type": "text", "text": "Answered before archiving." }])),
    );
    d.v2_message(
        "h5",
        "ses_fork3",
        "user",
        3,
        t + 120,
        &user("continue from the archived idea"),
    );

    d.v2_session(session("ses_sub", Some("ses_main"), None, None, t + 40));
    d.v2_message(
        "s1",
        "ses_sub",
        "user",
        1,
        t + 41,
        &user("search the repo for every caller of parse_config"),
    );
    d.v2_session(session("ses_arch", None, None, Some(t + 60), t + 50));
    d.v2_message(
        "a1",
        "ses_arch",
        "user",
        1,
        t + 51,
        &user("an archived idea the user put away"),
    );
    let old = now_ms() - 40 * DAY_MS;
    d.v2_session(session("ses_old", None, None, None, old));
    d.v2_message(
        "o1",
        "ses_old",
        "user",
        1,
        old,
        &user("an idea from last month, out of the window"),
    );

    let found = read(&d.path, 21).unwrap();
    let users: Vec<&String> = found.iter().flat_map(|(_, s)| &s.users).collect();
    assert_eq!(
        users,
        [
            &"continue from the archived idea".to_string(),
            &"try the toggle as a switch instead".to_string(),
            &prompt.to_string()
        ],
        "each fork's own prompt, newest session first, and the parent's prompt once"
    );
    let fork3 = found
        .iter()
        .map(|(_, s)| s)
        .find(|s| {
            s.users
                .iter()
                .any(|u| u == "continue from the archived idea")
        })
        .expect("the fork of the archived session");
    assert_eq!(
        fork3.last_assistant, None,
        "the copied reply is not the new prompt's ending"
    );
    assert!(
        !format!("{found:?}").contains("an archived idea with a live fork"),
        "the archived parent's prompt, copied into its fork, is skipped"
    );
    // The window counts days: with 60 the old session is in it.
    assert_eq!(read(&d.path, 60).unwrap().len(), 4);
}

#[test]
fn keeps_a_fork_prompt_that_shares_a_time_with_a_parent_message() {
    let d = db(V2_SCHEMA);
    let t = now_ms() - 3_600_000;
    let session = |id, fork_of, created| V2Session {
        id,
        dir: "/home/me/app",
        created,
        parent: None,
        fork_of,
        archived: None,
    };
    d.v2_session(session("ses_main", None, t));
    d.v2_message(
        "m1",
        "ses_main",
        "user",
        1,
        t + 1,
        &user("plan the export of the photo library"),
    );
    // The parent goes on after the fork.
    d.v2_message(
        "m2",
        "ses_main",
        "user",
        2,
        t + 20,
        &user("the parent's own follow-up"),
    );
    d.v2_message(
        "m3",
        "ses_main",
        "user",
        3,
        t + 30,
        &user("the parent's next prompt"),
    );
    d.v2_session(session("ses_fork", Some("ses_main"), t + 10));
    d.v2_message(
        "f1",
        "ses_fork",
        "user",
        1,
        t + 1,
        &user("plan the export of the photo library"),
    );
    // The fork's own prompt, in the same millisecond as a different parent message.
    d.v2_message(
        "f2",
        "ses_fork",
        "user",
        2,
        t + 30,
        &user("export to csv instead"),
    );

    let found = read(&d.path, 21).unwrap();
    let users: Vec<&String> = found.iter().flat_map(|(_, s)| &s.users).collect();
    assert!(
        users.contains(&&"export to csv instead".to_string()),
        "the fork's own prompt is not a copy: {users:?}"
    );
    assert_eq!(
        users
            .iter()
            .filter(|u| **u == "plan the export of the photo library")
            .count(),
        1,
        "the copied prompt is still skipped"
    );
}

#[test]
fn ends_with_the_later_of_two_replies_at_one_time() {
    let d = db(V2_SCHEMA);
    let t = now_ms() - 3_600_000;
    d.v2_session(V2Session {
        id: "ses_a",
        dir: "/home/me/app",
        created: t,
        parent: None,
        fork_of: None,
        archived: None,
    });
    d.v2_message("m1", "ses_a", "user", 1, t + 1, &user("rename the photos"));
    for (id, seq, text) in [
        ("m2", 2, "the first reply in this turn"),
        ("m3", 3, "the second reply in this turn"),
    ] {
        d.v2_message(
            id,
            "ses_a",
            "assistant",
            seq,
            t + 2,
            &assistant(json!([{ "type": "text", "text": text }])),
        );
    }

    let found = read(&d.path, 21).unwrap();
    assert_eq!(
        found[0].1.last_assistant.as_deref(),
        Some("the second reply in this turn")
    );
}

#[test]
fn reads_opencode_1_sessions() {
    let d = db(V1_SCHEMA);
    let t = now_ms() - 3_600_000;
    d.v1_session("ses_a", "/home/me/app", t, None, None);
    d.v1_message("msg_1", "ses_a", t + 1, r#"{"role":"user","time":{"created":0},"agent":"build","summary":{"title":"Toggle","diffs":[]}}"#);
    d.v1_part(
        "prt_1",
        "msg_1",
        "ses_a",
        r#"{"type":"text","text":"add a dark mode toggle to the settings page"}"#,
    );
    d.v1_part(
        "prt_2",
        "msg_1",
        "ses_a",
        r#"{"type":"text","text":"Called the Read tool with the file content","synthetic":true}"#,
    );
    d.v1_part(
        "prt_3",
        "msg_1",
        "ses_a",
        r#"{"type":"file","url":"file:///home/me/app/a.ts"}"#,
    );
    d.v1_message(
        "msg_2",
        "ses_a",
        t + 2,
        r#"{"role":"assistant","time":{"created":0},"parentID":"msg_1"}"#,
    );
    d.v1_part(
        "prt_4",
        "msg_2",
        "ses_a",
        r#"{"type":"reasoning","text":"hidden thought"}"#,
    );
    d.v1_part(
        "prt_5",
        "msg_2",
        "ses_a",
        r#"{"type":"tool","tool":"read","state":{"output":"TOOL OUTPUT"}}"#,
    );
    d.v1_part(
        "prt_6",
        "msg_2",
        "ses_a",
        r#"{"type":"text","text":"Added the toggle in settings.tsx."}"#,
    );
    d.v1_message(
        "msg_3",
        "ses_a",
        t + 3,
        r#"{"role":"user","time":{"created":0}}"#,
    );
    d.v1_part(
        "prt_7",
        "msg_3",
        "ses_a",
        r#"{"type":"text","text":"a prompt the user left out of the chat","ignored":true}"#,
    );
    d.v1_message(
        "msg_4",
        "ses_a",
        t + 4,
        r#"{"role":"assistant","summary":true}"#,
    );
    d.v1_part(
        "prt_8",
        "msg_4",
        "ses_a",
        r#"{"type":"text","text":"Summary of the conversation so far"}"#,
    );
    d.v1_message("msg_5", "ses_a", t + 5, "malformed");
    d.v1_part("prt_9", "msg_5", "ses_a", "{also malformed");

    d.v1_session("ses_sub", "/home/me/app", t, Some("ses_a"), None);
    d.v1_message("msg_s", "ses_sub", t + 6, r#"{"role":"user"}"#);
    d.v1_part(
        "prt_s",
        "msg_s",
        "ses_sub",
        r#"{"type":"text","text":"search the repo for every caller of parse_config"}"#,
    );
    d.v1_session("ses_arch", "/home/me/old", t, None, Some(t));
    d.v1_message("msg_r", "ses_arch", t + 7, r#"{"role":"user"}"#);
    d.v1_part(
        "prt_r",
        "msg_r",
        "ses_arch",
        r#"{"type":"text","text":"an archived idea the user put away"}"#,
    );

    let found = read(&d.path, 21).unwrap();
    assert_eq!(found.len(), 1);
    let s = &found[0].1;
    assert_eq!(s.users, ["add a dark mode toggle to the settings page"]);
    assert_eq!(
        s.last_assistant.as_deref(),
        Some("Added the toggle in settings.tsx.")
    );
    assert_eq!(s.cwd.as_deref(), Some(Path::new("/home/me/app")));
}

#[test]
fn a_migrated_database_gives_each_session_once() {
    let d = db(&format!("{V1_SCHEMA}{V2_SCHEMA}"));
    let t = now_ms() - 3_600_000;
    let prompt = "add a dark mode toggle to the settings page";
    // OpenCode 2 moved ses_a into its own tables and left the OpenCode 1 rows behind.
    d.v1_session("ses_a", "/home/me/app", t, None, None);
    d.v1_message("msg_1", "ses_a", t + 1, r#"{"role":"user"}"#);
    d.v1_part(
        "prt_1",
        "msg_1",
        "ses_a",
        &json!({ "type": "text", "text": prompt }).to_string(),
    );
    d.v2_session(V2Session {
        id: "ses_a",
        dir: "/home/me/app",
        created: t,
        parent: None,
        fork_of: None,
        archived: None,
    });
    d.v2_message("m1", "ses_a", "user", 1, t + 1, &user(prompt));
    // The OpenCode 2 tables are the session's history now: a row only the old tables still hold,
    // like a message reverted since, is not read.
    d.v1_message("msg_0", "ses_a", t + 2, r#"{"role":"user"}"#);
    d.v1_part(
        "prt_0",
        "msg_0",
        "ses_a",
        r#"{"type":"text","text":"a message reverted after the move"}"#,
    );
    // ses_b is only in the OpenCode 1 tables.
    d.v1_session("ses_b", "/home/me/site", t + 10, None, None);
    d.v1_message("msg_2", "ses_b", t + 11, r#"{"role":"user"}"#);
    d.v1_part(
        "prt_2",
        "msg_2",
        "ses_b",
        r#"{"type":"text","text":"write a tiny cli to rename my photos"}"#,
    );

    let found = read(&d.path, 21).unwrap();
    let users: Vec<&String> = found.iter().flat_map(|(_, s)| &s.users).collect();
    assert_eq!(
        users,
        [
            &"write a tiny cli to rename my photos".to_string(),
            &prompt.to_string()
        ]
    );
}

#[test]
fn reads_a_live_wal_database_without_changing_it() {
    let d = db(V2_SCHEMA);
    d.conn
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    let t = now_ms() - 60_000;
    d.v2_session(V2Session {
        id: "ses_live",
        dir: "/home/me/app",
        created: t,
        parent: None,
        fork_of: None,
        archived: None,
    });
    d.v2_message(
        "m1",
        "ses_live",
        "user",
        1,
        t,
        &user("a prompt still only in the WAL file"),
    );
    let wal = d.path.with_extension("db-wal");
    assert!(wal.metadata().unwrap().len() > 0, "not checkpointed yet");
    let before = std::fs::read(&d.path).unwrap();

    let found = read(&d.path, 21).unwrap();
    assert_eq!(found[0].1.users, ["a prompt still only in the WAL file"]);
    assert_eq!(
        std::fs::read(&d.path).unwrap(),
        before,
        "the database is not written"
    );
}

#[test]
fn a_missing_or_foreign_database_is_an_error_and_never_created() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("opencode.db");
    let err = read(&missing, 21).unwrap_err();
    assert!(format!("{err:#}").contains("could not read"));
    assert!(!missing.exists());

    let not_db = dir.path().join("opencode-beta.db");
    std::fs::write(&not_db, "this is not a database").unwrap();
    assert!(read(&not_db, 21).is_err());

    // A database without session tables yet holds no session.
    let empty = db("CREATE TABLE kv (key text PRIMARY KEY, value text NOT NULL);");
    assert!(read(&empty.path, 21).unwrap().is_empty());
}

#[test]
fn finds_databases_without_creating_opencode_folders() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let vars = |pairs: &[(&str, String)]| {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        move |key: &str| map.get(key).cloned()
    };
    let called = Cell::new(false);
    let cli = || {
        called.set(true);
        None
    };

    // No data folder: OpenCode never ran here, so its CLI is not started (it would make folders).
    assert!(databases(&vars(&[]), &home, cli).is_empty());
    assert!(!called.get());
    assert!(!home.join(".local").exists());

    let data = home.join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&data).unwrap();
    for name in [
        "opencode.db",
        "opencode-beta.db",
        "opencode-local.db",
        "notes.db",
    ] {
        std::fs::write(data.join(name), "").unwrap();
    }
    let found = databases(&vars(&[]), &home, cli);
    assert!(called.get());
    let names: Vec<String> = found
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        ["opencode.db", "opencode-beta.db", "opencode-local.db"]
    );

    // The path the CLI reports comes first, and is not listed twice.
    let reported = data.join("opencode-local.db");
    let found = databases(&vars(&[]), &home, || Some(reported.clone()));
    assert_eq!(found[0], reported);
    assert_eq!(found.len(), 3);

    // `XDG_DATA_HOME` moves the data folder; an empty value is unset.
    let xdg = root.path().join("xdg");
    std::fs::create_dir_all(xdg.join("opencode")).unwrap();
    std::fs::write(xdg.join("opencode").join("opencode.db"), "").unwrap();
    let found = databases(
        &vars(&[("XDG_DATA_HOME", xdg.display().to_string())]),
        &home,
        || None,
    );
    assert_eq!(found, [xdg.join("opencode").join("opencode.db")]);
    let found = databases(&vars(&[("XDG_DATA_HOME", String::new())]), &home, || None);
    assert_eq!(found.len(), 3);

    // `OPENCODE_DB`: an absolute path as it is, a relative one in the data folder.
    let custom = root.path().join("elsewhere.db");
    std::fs::write(&custom, "").unwrap();
    let found = databases(
        &vars(&[("OPENCODE_DB", custom.display().to_string())]),
        &home,
        || None,
    );
    assert_eq!(found[0], custom);
    std::fs::write(data.join("work.db"), "").unwrap();
    let found = databases(&vars(&[("OPENCODE_DB", "work.db".into())]), &home, || None);
    assert_eq!(found[0], data.join("work.db"));
    let found = databases(&vars(&[("OPENCODE_DB", ":memory:".into())]), &home, || None);
    assert_eq!(found.len(), 3);
    // A custom database is found even where OpenCode has no data folder.
    let bare = root.path().join("bare-home");
    std::fs::create_dir(&bare).unwrap();
    let found = databases(
        &vars(&[("OPENCODE_DB", custom.display().to_string())]),
        &bare,
        || None,
    );
    assert_eq!(found, [custom]);
}

#[test]
fn reads_the_path_opencode_debug_paths_prints() {
    let abs = if cfg!(windows) {
        r"C:\Users\me\.local\share\opencode\opencode.db"
    } else {
        "/home/me/.local/share/opencode/opencode.db"
    };
    assert_eq!(
        parse_cli_path(&format!("{abs}\n")),
        Some(PathBuf::from(abs))
    );
    assert_eq!(parse_cli_path(""), None);
    assert_eq!(parse_cli_path("opencode.db\n"), None);
    // An OpenCode without `debug paths <name>` prints every path, or its help.
    assert_eq!(
        parse_cli_path(&format!("home  /home/me\ndb    {abs}\n")),
        None
    );
    assert_eq!(parse_cli_path("Usage: opencode <command>\n"), None);
}

/// The whole path from the database to ideas: the output-folder check, Windows folders, the
/// older `storage` files next to the database, and a database that cannot be read.
#[test]
fn opencode_agent_reads_databases_and_storage_files() {
    let d = db(V2_SCHEMA);
    let t = now_ms() - 3_600_000;
    let (night, mine) = if cfg!(windows) {
        (
            "C:/Users/me/.sleepytoken/nights/2026-12-14/task",
            r"C:\Users\me\.sleepytoken\nights",
        )
    } else {
        (
            "/home/me/.sleepytoken/nights/2026-12-14/task",
            "/home/me/.sleepytoken/nights",
        )
    };
    let session = |id, dir, created| V2Session {
        id,
        dir,
        created,
        parent: None,
        fork_of: None,
        archived: None,
    };
    d.v2_session(session("ses_a", "/home/me/app", t));
    d.v2_message(
        "m1",
        "ses_a",
        "user",
        1,
        t + 1,
        &user("add a dark mode toggle to the settings page"),
    );
    d.v2_session(session("ses_night", night, t + 10));
    d.v2_message(
        "n1",
        "ses_night",
        "user",
        1,
        t + 11,
        &user("work through TASK.md in this folder tonight"),
    );

    let storage = tempfile::tempdir().unwrap();
    let messages = storage.path().join("message").join("ses_old");
    std::fs::create_dir_all(&messages).unwrap();
    std::fs::write(
        messages.join("msg_1.json"),
        r#"{"id":"msg_1","sessionID":"ses_old","role":"user","parts":[{"type":"text","text":"write a tiny cli to rename my photos"}]}"#,
    )
    .unwrap();
    let mut agent = crate::agents::all(&crate::config::Config::default())
        .into_iter()
        .find(|a| a.name == "opencode")
        .unwrap();
    for s in &mut agent.sessions {
        s.dir = storage.path().display().to_string();
    }
    let broken = storage.path().join("opencode-broken.db");
    std::fs::write(&broken, "not a database").unwrap();

    let (items, files, problems) =
        read_agent_with(&agent, 21, Path::new(mine), &[d.path.clone(), broken]);
    let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "add a dark mode toggle to the settings page",
            "write a tiny cli to rename my photos"
        ]
    );
    assert_eq!(files, 2);
    assert_eq!(items[0].source, "opencode session");
    assert!(items[0].location.ends_with("opencode.db"));
    assert_eq!(problems.len(), 1);
    assert!(problems[0].contains("opencode-broken.db"), "{problems:?}");
}

/// A fake `opencode` that prints `out` and exits with `code`.
fn fake_cli(dir: &Path, out: &str, code: i32) -> PathBuf {
    if cfg!(windows) {
        let path = dir.join("opencode.bat");
        let echo = if out.is_empty() {
            String::new()
        } else {
            format!("echo {out}\r\n")
        };
        std::fs::write(&path, format!("@echo off\r\n{echo}exit /b {code}\r\n")).unwrap();
        path
    } else {
        let path = dir.join("opencode");
        std::fs::write(&path, format!("#!/bin/sh\necho '{out}'\nexit {code}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

#[test]
fn a_failing_or_unexpected_opencode_cli_gives_no_path() {
    let dir = tempfile::tempdir().unwrap();
    let abs = dir.path().join("opencode.db");
    let ok = fake_cli(dir.path(), &abs.display().to_string(), 0);
    assert_eq!(cli_db_path(&ok), Some(abs.clone()));
    let failed = fake_cli(dir.path(), &abs.display().to_string(), 1);
    assert_eq!(cli_db_path(&failed), None, "a failed run is not an answer");
    let help = fake_cli(dir.path(), "Usage: opencode", 0);
    assert_eq!(cli_db_path(&help), None);
    assert_eq!(cli_db_path(&dir.path().join("missing-opencode")), None);
}
