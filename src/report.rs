use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Local};

use crate::night::AgentState;
use crate::tasks::{Status, Task};
use crate::util;

fn status_word(t: &Task) -> &'static str {
    match t.status {
        Status::Done => "done",
        Status::Failed => "gave up",
        _ if t.runs == 0 => "not started",
        _ if t.state_file("SPEC.md").is_file() => "in progress",
        _ => "grilled halfway",
    }
}

/// `1 run`, `3 runs`: the count with its noun, plural unless the count is one.
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn excerpt(path: &Path, lines: usize) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let excerpt = text
        .lines()
        .skip_while(|line| line.trim().is_empty())
        .take(lines)
        .collect::<Vec<_>>()
        .join("\n");
    (!excerpt.is_empty()).then_some(excerpt)
}

fn strip_marks(line: &str) -> String {
    line.replace("**", "")
        .trim()
        .trim_start_matches(['#', '>', '-', '*', ' '])
        .trim_end_matches(['*', ' '])
        .to_string()
}

/// Where the bracket that ends `text` opens, matching nested brackets: `(` in `a? (b (c))`.
fn closing_bracket_start(text: &str) -> Option<usize> {
    if !text.ends_with(')') {
        return None;
    }
    let mut depth = 0usize;
    for (i, c) in text.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn question_text(line: &str) -> Option<String> {
    let mut t = strip_marks(line);
    // `1. Which stack? (decides the rest)`: a note in brackets after the question mark. The
    // note is the whole bracket that closes the line, nested brackets included.
    if !t.ends_with('?')
        && let Some(open) = closing_bracket_start(&t)
        && t[..open].trim_end().ends_with('?')
    {
        t = strip_marks(t[..open].trim_end());
    }
    if !t.ends_with('?') {
        return None;
    }
    let rest = t.strip_prefix(['Q', 'q']).unwrap_or(&t);
    let digits = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let t = if digits.len() < rest.len() {
        // `1.`, `1)`, `Q1:`, `1/`, and dashes: `### Q1 — Who is it for?`, `5 - Who pays?`.
        digits.trim_start_matches(['.', ')', ':', '/', '-', '\u{2013}', '\u{2014}', ' '])
    } else {
        t.as_str()
    };
    Some(t.trim().to_string())
}

fn guess_note(line: &str) -> Option<String> {
    // Agents write the mark in many ways: `**Source:** guess`, `*Source:* guess`,
    // `Source: _guess_ — ask …`. Emphasis is skipped on both sides of the colon.
    let emphasis = ['*', '_'];
    let t = strip_marks(line);
    let t = t.trim_start_matches(emphasis);
    let head = t.get(..6)?;
    if !head.eq_ignore_ascii_case("source") {
        return None;
    }
    let value = t[6..]
        .trim_start_matches(emphasis)
        .strip_prefix(':')?
        .trim_start_matches(|c: char| emphasis.contains(&c) || c.is_whitespace());
    // The whole first word decides: `guess`, `guessed` or `none`, but not a file such as
    // `guesses.md` or `nonexistent.md`.
    let word_len = value
        .find(|c: char| !c.is_alphanumeric())
        .unwrap_or(value.len());
    let word = value[..word_len].to_lowercase();
    if !matches!(word.as_str(), "guess" | "guessed" | "guesswork" | "none") {
        return None;
    }
    let after = &value[word_len..];
    if after.starts_with(['.', '/']) && after[1..].starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    // `_guess_notes.md_` is a file name in emphasis: the `_` after the word joins it to more
    // of the name instead of closing the mark.
    let unmarked = after.trim_start_matches(emphasis);
    if unmarked.len() < after.len() && unmarked.starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    let trimmed = unmarked
        .trim_start_matches(|c: char| {
            [',', ':', ';', '.', '-', '\u{2013}', '\u{2014}'].contains(&c) || c.is_whitespace()
        })
        .trim_end_matches(|c: char| ['*', '_'].contains(&c) || c.is_whitespace());
    let note = if let Some(inner) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        inner.trim()
    } else {
        trimmed
    };
    Some(note.to_string())
}

/// Answers in a GRILL.md marked `Source: guess`, each with the question it answers and what would settle it.
pub(crate) fn guesses(grill: &str) -> Vec<(Option<String>, String)> {
    let mut found = Vec::new();
    let mut question = None;
    // The open fence's (marker char, run length): a 4-backtick block only ends at 4+ backticks
    // with nothing but whitespace after them, and inline ```code``` never opens a fence.
    let mut fence: Option<(char, usize)> = None;
    for line in grill.lines() {
        let trimmed = line.trim_start();
        if let Some((open_ch, open_width)) = fence {
            let run = trimmed.chars().take_while(|&c| c == open_ch).count();
            if run >= open_width && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(first) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') {
            let run = trimmed.chars().take_while(|&c| c == first).count();
            let rest = &trimmed[run..];
            if run >= 3 && (first == '~' || !rest.contains('`')) {
                fence = Some((first, run));
                continue;
            }
        }
        // A `Source:` line can end in a question of its own (`Source: guess, which stack?`):
        // it is still the source of the answer above, not the next question.
        if let Some(note) = guess_note(line) {
            found.push((question.clone(), note));
        } else if let Some(q) = question_text(line) {
            question = Some(q);
        }
    }
    found
}

fn agent_end_state(a: &AgentState, end: DateTime<Local>) -> String {
    if a.retired {
        if a.failures_in_row >= 3 {
            "stopped after failures".to_string()
        } else if let Some(note) = &a.stop_note {
            note.clone()
        } else {
            "kept its morning reserve".to_string()
        }
    } else if let Some(note) = &a.stop_note {
        note.clone()
    } else if let Some(u) = a.blocked_until.filter(|u| *u > end) {
        // A weekly window can reset days after the night: then the day is named too, so
        // `until Wed 09:00` does not read as this morning.
        if u.date_naive() == end.date_naive() {
            format!("at its limit until {}", u.format("%H:%M"))
        } else {
            format!("at its limit until {}", u.format("%a %H:%M"))
        }
    } else {
        "had budget left".to_string()
    }
}

/// What `## Work` says when the night picked nothing, so the report is not a bare heading.
const NOTHING_PICKED: &str = "\nNothing was picked tonight. Pin something with `sleepytoken pin \"...\"` or add ideas to your notes.\n";

pub fn write(
    night: &Path,
    tasks: &[Task],
    agents: &[AgentState],
    start: DateTime<Local>,
    end: DateTime<Local>,
) -> Result<String> {
    let done = tasks.iter().filter(|t| t.status == Status::Done).count();
    let progress = tasks
        .iter()
        .filter(|t| t.status == Status::Pending && t.runs > 0)
        .count();
    let gave_up = tasks.iter().filter(|t| t.status == Status::Failed).count();
    // A night where every task gave up must not read like one with nothing to do.
    let gave_up = if gave_up > 0 {
        format!(", {gave_up} gave up")
    } else {
        String::new()
    };
    let runs: u32 = agents.iter().map(|a| a.runs).sum();
    let limits: u32 = agents.iter().map(|a| a.limits).sum();
    let runs = count(runs as usize, "run", "runs");
    let limits = count(limits as usize, "limit hit", "limits hit");
    let mut s = format!(
        "# sleepytoken · night of {}\n\n{} → {} · {} · {runs} · {limits} · {done} done, {progress} in progress{gave_up}\n\n",
        start.format("%Y-%m-%d"),
        start.format("%H:%M"),
        end.format("%H:%M"),
        count(agents.len(), "agent", "agents"),
    );
    let mut guessed = 0;
    let mut section = String::new();
    for t in tasks {
        let grill_path = t.state_file("GRILL.md");
        let Ok(grill) = std::fs::read_to_string(&grill_path) else {
            continue;
        };
        let list = guesses(&grill);
        if list.is_empty() {
            continue;
        }
        guessed += list.len();
        section.push_str(&format!(
            "\n{} (`{}`):\n\n",
            t.title,
            util::tilde(&grill_path)
        ));
        for (q, note) in list {
            let q = q.unwrap_or_else(|| "an answer with no question above it".into());
            if note.is_empty() {
                section.push_str(&format!("- {q}\n"));
            } else {
                section.push_str(&format!("- {q} Would settle it: {note}\n"));
            }
        }
    }
    if guessed > 0 {
        s.push_str(&format!(
            "## Guessed answers\n\nNothing in your notes, sessions or files backed {}, so the agent decided on its own. Check {} first.\n{section}\n",
            if guessed == 1 { "this answer" } else { "these answers" },
            if guessed == 1 { "it" } else { "them" },
        ));
    }
    s.push_str("## Agents\n\n| Agent | Runs | Minutes | Limits hit | At the end |\n|---|---|---|---|---|\n");
    for a in agents {
        let state = agent_end_state(a, end);
        let minutes = (a.worked.num_seconds() + 30) / 60;
        s.push_str(&format!(
            "| {} | {} | {minutes} | {} | {} |\n",
            a.agent.name, a.runs, a.limits, state
        ));
    }
    s.push_str("\n## Work\n");
    if tasks.is_empty() {
        s.push_str(NOTHING_PICKED);
    }
    for (n, t) in tasks.iter().enumerate() {
        s.push_str(&format!(
            "\n### {}. {} ({})\n\n",
            n + 1,
            t.title,
            status_word(t)
        ));
        if !t.why.is_empty() {
            s.push_str(&format!("- Why: {}\n", t.why));
        }
        if !t.from.is_empty() {
            s.push_str(&format!("- Came from: {}\n", t.from.join(", ")));
        }
        s.push_str(&format!("- Folder: `{}`\n", util::tilde(&t.dir)));
        if let (Some(b), Some(repo)) = (&t.branch, &t.repo) {
            s.push_str(&format!(
                "- Branch: `{b}` in `{}` (local only, nothing pushed)\n",
                util::tilde(repo)
            ));
        }
        if !t.agents.is_empty() {
            s.push_str(&format!(
                "- Worked on by: {} ({})\n",
                t.agents.join(", "),
                count(t.runs as usize, "run", "runs")
            ));
        }
        let summary = excerpt(&t.state_file("DONE.md"), 20)
            .or_else(|| excerpt(&t.state_file("NOTES.md"), 12));
        if let Some(sum) = summary {
            s.push('\n');
            for line in sum.lines() {
                s.push_str(&format!("> {line}\n"));
            }
        }
        s.push('\n');
        match (&t.branch, &t.repo) {
            (Some(b), Some(repo)) => s.push_str(&format!(
                "Keep: `git -C {repo} log {b}` and merge it yourself (its checkpoint commits skipped your `pre-commit` and `commit-msg` hooks, so run those checks before you merge) · Continue: `sleepytoken pin \"continue {task}\"` · Discard: `git -C {repo} worktree remove {dir} && git -C {repo} branch -D {b}`, and after your last fix there delete the `.sleepytoken/` line from its `.git/info/exclude`\n",
                repo = util::shell_path(repo),
                // Continue sits in double quotes, where single quotes would become part of the
                // path, so it takes the plain path as a build task does.
                task = util::tilde(&t.dir),
                dir = util::shell_path(&t.dir),
            )),
            _ => s.push_str(&format!(
                "Keep: it is already in the folder · Continue: `sleepytoken pin \"continue {dir}\"` · Discard: delete `{dir}`\n",
                dir = util::tilde(&t.dir),
            )),
        }
    }
    let path = night.join("REPORT.md");
    std::fs::write(&path, s)?;
    let to_check = if guessed > 0 {
        format!(", {} to check", count(guessed, "guess", "guesses"))
    } else {
        String::new()
    };
    Ok(format!(
        "{done} done, {progress} in progress{gave_up}, {runs}, {limits}{to_check} · {}",
        util::tilde(&path)
    ))
}

pub(crate) fn valid_notify_url(url: &str) -> Option<&str> {
    let url = url.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        Some(url)
    } else {
        None
    }
}

pub fn notify(summary: &str, notify_url: Option<&str>) -> bool {
    if std::env::var_os("SLEEPYTOKEN_NO_NOTIFY").is_none() && !cfg!(test) {
        if cfg!(target_os = "macos") && util::which("osascript").is_some() {
            let _ = util::run_capture(
                Command::new("osascript").args([
                    "-e",
                    "on run argv",
                    "-e",
                    r#"display notification (item 1 of argv) with title "sleepytoken""#,
                    "-e",
                    "end run",
                    "--",
                    summary,
                ]),
                Duration::from_secs(10),
            );
        } else if cfg!(target_os = "linux") && util::which("notify-send").is_some() {
            let _ = util::run_capture(
                Command::new("notify-send").args(["--", "sleepytoken", summary]),
                Duration::from_secs(10),
            );
        }
    }
    let Some(url) = notify_url.and_then(valid_notify_url) else {
        return false;
    };
    let ok = util::which("curl").is_some()
        && util::run_capture(
            Command::new("curl").args([
                "--fail",
                "-sS",
                "--max-time",
                "10",
                "-H",
                "Title: sleepytoken",
                "--data-binary",
                summary,
                "--",
                url,
            ]),
            Duration::from_secs(15),
        )
        .is_some_and(|out| out.ok);
    if !ok {
        eprintln!("could not send the summary to {url}");
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn agent_state(name: &str, runs: u32, limits: u32) -> AgentState {
        AgentState {
            agent: crate::agents::Agent {
                name: name.into(),
                command: vec![],
                limit_patterns: vec![],
                sessions: vec![],
                usage: crate::agents::UsageKind::None,
                reserve_percent: None,
                daily_requests: None,
                stop: None,
                path: None,
                like: None,
                env: Vec::new(),
            },
            usage: crate::usage::Usage::default(),
            blocked_until: None,
            stop_until: None,
            stop_next_check: None,
            stop_note: None,
            runs,
            limits,
            failures_in_row: 0,
            retired: false,
            worked: chrono::Duration::zero(),
        }
    }

    #[test]
    fn a_limit_that_lifts_on_another_day_names_the_day() {
        let end = Local::now();
        let mut later = agent_state("codex", 2, 1);
        let days = end + chrono::Duration::days(3);
        later.blocked_until = Some(days);
        assert_eq!(
            agent_end_state(&later, end),
            format!("at its limit until {}", days.format("%a %H:%M"))
        );
        let mut soon = agent_state("claude", 2, 1);
        let same_day = end.date_naive().and_hms_opt(23, 59, 0).unwrap();
        let same_day = chrono::TimeZone::from_local_datetime(&Local, &same_day)
            .earliest()
            .unwrap();
        if same_day > end {
            soon.blocked_until = Some(same_day);
            assert_eq!(agent_end_state(&soon, end), "at its limit until 23:59");
        }
    }

    #[test]
    fn counts_of_one_are_singular() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now();
        let summary = write(dir.path(), &[], &[agent_state("solo", 1, 1)], now, now).unwrap();
        assert!(
            summary.starts_with("0 done, 0 in progress, 1 run, 1 limit hit · "),
            "{summary}"
        );
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        let header = report.lines().nth(2).unwrap();
        assert!(
            header.ends_with(" · 1 agent · 1 run · 1 limit hit · 0 done, 0 in progress"),
            "{header}"
        );

        let two = [agent_state("a", 2, 0), agent_state("b", 1, 2)];
        let summary = write(dir.path(), &[], &two, now, now).unwrap();
        assert!(
            summary.starts_with("0 done, 0 in progress, 3 runs, 2 limits hit · "),
            "{summary}"
        );
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        assert!(
            report
                .lines()
                .nth(2)
                .unwrap()
                .contains(" · 2 agents · 3 runs · 2 limits hit · "),
            "{report}"
        );
        let summary = write(dir.path(), &[], &[], now, now).unwrap();
        assert!(summary.contains(", 0 runs, 0 limits hit · "), "{summary}");
    }

    #[test]
    fn a_task_that_gave_up_is_counted_in_the_header_and_the_summary() {
        let dir = tempfile::tempdir().unwrap();
        let task_dir = dir.path().join("haiku");
        std::fs::create_dir(&task_dir).unwrap();
        let task = |status, slug: &str| Task {
            slug: slug.into(),
            title: slug.into(),
            kind: "build".into(),
            why: String::new(),
            brief: String::new(),
            repo: None,
            from: vec![],
            dir: task_dir.clone(),
            branch: None,
            status,
            agents: vec!["broken".into()],
            last_agent: None,
            runs: 3,
            stop_runs: 0,
            failures: 3,
            note: String::new(),
            limited_by: vec![],
        };
        let now = Local::now();
        let agents = [agent_state("broken", 3, 0)];
        let summary = write(
            dir.path(),
            &[task(Status::Failed, "haiku")],
            &agents,
            now,
            now,
        )
        .unwrap();
        assert!(
            summary.starts_with("0 done, 0 in progress, 1 gave up, 3 runs, 0 limits hit · "),
            "{summary}"
        );
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        let header = report.lines().nth(2).unwrap();
        assert!(
            header.ends_with(" · 0 done, 0 in progress, 1 gave up"),
            "{header}"
        );
        assert!(report.contains("### 1. haiku (gave up)"), "{report}");

        let two = [task(Status::Failed, "one"), task(Status::Failed, "two")];
        let summary = write(dir.path(), &two, &agents, now, now).unwrap();
        assert!(
            summary.starts_with("0 done, 0 in progress, 2 gave up, "),
            "{summary}"
        );

        // A night where nothing gave up reads as before.
        let summary = write(dir.path(), &[task(Status::Done, "ok")], &agents, now, now).unwrap();
        assert!(!summary.contains("gave up"), "{summary}");
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        assert!(
            !report.lines().nth(2).unwrap().contains("gave up"),
            "{report}"
        );
    }

    #[test]
    fn minutes_round_the_total_time_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now();
        let mut slow = agent_state("slow", 0, 0);
        let mut fast = agent_state("fast", 0, 0);
        for _ in 0..2 {
            slow.record_run(chrono::Duration::seconds(50));
            fast.record_run(chrono::Duration::seconds(40));
        }

        write(dir.path(), &[], &[slow, fast], now, now).unwrap();
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        assert!(report.contains("| Agent | Runs | Minutes |"), "{report}");
        assert!(report.contains("| slow | 2 | 2 | 0 |"), "{report}");
        assert!(report.contains("| fast | 2 | 1 | 0 |"), "{report}");
    }

    #[test]
    fn report_distinguishes_reserve_from_failure_retirement() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now();
        let cases = [
            ("reserved-at-start", 0, 0, "kept its morning reserve"),
            (
                "reserved-after-one-failure",
                1,
                1,
                "kept its morning reserve",
            ),
            (
                "reserved-after-two-failures",
                2,
                2,
                "kept its morning reserve",
            ),
            ("failed", 3, 3, "stopped after failures"),
        ];
        let agents: Vec<_> = cases
            .iter()
            .map(|(name, runs, failures, _)| {
                let mut state = agent_state(name, *runs, 0);
                state.failures_in_row = *failures;
                state.retired = true;
                state
            })
            .collect();

        write(dir.path(), &[], &agents, now, now).unwrap();
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        for (name, runs, _, expected) in cases {
            assert!(
                report.contains(&format!("| {name} | {runs} | 0 | 0 | {expected} |\n")),
                "{report}"
            );
        }
    }

    #[test]
    fn guesses_pair_each_guess_with_its_question() {
        let grill = "# Round 1\n\n1. Who is it for?\nYou, from the March note.\nSource: notes/ideas.md\n\n**Q2. Which language?**\nRust, like your other tools.\n**Source:** guess, ask which stack you want\n\n### 3) How is it priced?\n- Free.\n- Source: none (no note mentions money)\n\n```\nSource: guess inside a fence\n```\n";
        assert_eq!(
            guesses(grill),
            vec![
                (
                    Some("Which language?".into()),
                    "ask which stack you want".into()
                ),
                (
                    Some("How is it priced?".into()),
                    "no note mentions money".into()
                ),
            ]
        );
        assert!(guesses("1. Who?\nSource: TASK.md, the second note\n").is_empty());
        assert_eq!(guesses("Source: guess"), vec![(None, String::new())]);
    }

    #[test]
    fn guess_marks_read_the_way_agents_write_them() {
        let note = |mark: &str| {
            guesses(&format!("1. Which stack?\nRust.\n{mark}\n"))
                .into_iter()
                .map(|(_, n)| n)
                .collect::<Vec<_>>()
        };
        // Dashes, single-star and underscore emphasis are marks, not part of the note.
        assert_eq!(
            note("Source: guess \u{2014} ask which stack"),
            ["ask which stack"]
        );
        assert_eq!(
            note("- **Source**: guess \u{2013} ask which stack"),
            ["ask which stack"]
        );
        assert_eq!(
            note("*Source:* guess, ask which stack"),
            ["ask which stack"]
        );
        assert_eq!(
            note("Source: _guess_ (ask which stack)"),
            ["ask which stack"]
        );
        assert_eq!(
            note("_Source_: *guess*: ask which stack"),
            ["ask which stack"]
        );
        assert_eq!(
            note("Source: Guessed. Ask which stack"),
            ["Ask which stack"]
        );
        // A file whose name starts like the mark is a source, not a guess.
        assert!(note("Source: nonexistent.md").is_empty());
        assert!(note("Source: guesses.md in the repo").is_empty());
        assert!(note("Source: guess/notes.md").is_empty());
        assert!(note("Source: _guess_notes.md_").is_empty());
        // A tab after the colon is whitespace like a space.
        assert_eq!(note("Source:\tguess, ask which stack"), ["ask which stack"]);
        assert_eq!(note("Source: guess,\task which stack"), ["ask which stack"]);
    }

    #[test]
    fn guesses_skip_tilde_fences_too() {
        // A ~~~ block is a code block too, and a ``` inside it does not end it.
        let grill = "1. Which stack?\nRust.\nSource: notes.md\n\n~~~text\nSource: guess, an example\n```\nSource: guess, still the example\n~~~\n\n2. Which name?\nKip.\nSource: guess, ask\n";
        assert_eq!(
            guesses(grill),
            vec![(Some("Which name?".to_string()), "ask".to_string())]
        );
    }

    #[test]
    fn question_numbers_with_dashes_and_notes_after_the_mark() {
        for (line, want) in [
            ("### Q1 \u{2014} Who is it for?", "Who is it for?"),
            ("**Q2 \u{2013} Which language?**", "Which language?"),
            ("#### 5 - Who pays?", "Who pays?"),
            ("4/ Who pays?", "Who pays?"),
            ("1. Which stack? (scope)", "Which stack?"),
            ("**1. Which stack?** (decides the rest)", "Which stack?"),
        ] {
            assert_eq!(question_text(line).as_deref(), Some(want), "{line}");
        }
        // The guess belongs to the question it follows, not the one before it.
        let grill = "1. Who is it for?\nYou.\nSource: notes.md\n\n**2. Which stack?** (decides the rest)\nRust.\nSource: guess, ask\n";
        assert_eq!(guesses(grill)[0].0.as_deref(), Some("Which stack?"));
        // An answer is still not a question.
        assert_eq!(
            question_text("Rust, like your other tools (see notes)."),
            None
        );
        // The note is the whole closing bracket; a `?` inside it does not start it.
        assert_eq!(
            question_text("1. Which stack? (Rust or Go? (choose one))").as_deref(),
            Some("Which stack?")
        );
        assert_eq!(question_text("Probably Rust (or Go? (unsure))"), None);
        // A source line that ends in a question is still the guess of the question above.
        let grill = "1. Which stack?\nRust.\nSource: guess, which stack? (ask the user)\n";
        let found = guesses(grill);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0.as_deref(), Some("Which stack?"));
    }

    #[test]
    fn a_night_with_no_tasks_says_so_under_work() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now();
        write(dir.path(), &[], &[agent_state("solo", 0, 0)], now, now).unwrap();
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        assert!(
            report.ends_with(
                "\n## Work\n\nNothing was picked tonight. Pin something with `sleepytoken pin \"...\"` or add ideas to your notes.\n"
            ),
            "{report}"
        );
    }

    #[test]
    fn report_falls_back_to_notes_when_done_is_blank() {
        let padded_done = format!("{}Finished.\n", " \t\n".repeat(20));
        for (done, notes, expected_excerpt) in [
            ("", "Notes from the run.\n", Some("> Notes from the run.")),
            (
                " \t\n\n",
                "Notes from the run.\n",
                Some("> Notes from the run."),
            ),
            (" \t\n", "\n   \n", None),
            ("Finished.\n", "Notes from the run.\n", Some("> Finished.")),
            (
                padded_done.as_str(),
                "Notes from the run.\n",
                Some("> Finished."),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let task_dir = dir.path().join("sample-task");
            std::fs::create_dir(&task_dir).unwrap();
            std::fs::write(task_dir.join("DONE.md"), done).unwrap();
            std::fs::write(task_dir.join("NOTES.md"), notes).unwrap();
            let task = Task {
                slug: "sample-task".into(),
                title: "Sample task".into(),
                kind: "build".into(),
                why: String::new(),
                brief: String::new(),
                repo: None,
                from: vec![],
                dir: task_dir,
                branch: None,
                status: Status::Done,
                agents: vec!["solo".into()],
                last_agent: None,
                runs: 1,
                stop_runs: 0,
                failures: 0,
                note: String::new(),
                limited_by: vec![],
            };
            let now = Local::now();
            write(dir.path(), &[task], &[agent_state("solo", 1, 0)], now, now).unwrap();
            let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
            let (attribution, excerpt) =
                report.split_once("- Worked on by: solo (1 run)\n").unwrap();
            assert!(attribution.contains("## Work"), "{report}");
            let block = excerpt.lines().find(|line| line.starts_with("> "));
            assert_eq!(block, expected_excerpt, "{report}");
        }
    }

    #[test]
    fn report_lists_guessed_answers_first() {
        let dir = tempfile::tempdir().unwrap();
        let task_dir = dir.path().join("grok-adapter");
        std::fs::create_dir(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("GRILL.md"),
            "1. Which models?\nGrok 4.\nSource: guess, check which model you pay for\n",
        )
        .unwrap();
        let task = Task {
            slug: "grok-adapter".into(),
            title: "Grok adapter".into(),
            kind: "build".into(),
            why: String::new(),
            brief: String::new(),
            repo: None,
            from: vec![],
            dir: task_dir,
            branch: None,
            status: Status::Done,
            agents: vec!["codex".into()],
            last_agent: None,
            runs: 1,
            stop_runs: 0,
            failures: 0,
            note: String::new(),
            limited_by: vec![],
        };
        let now = Local::now();
        let summary = write(dir.path(), &[task], &[agent_state("codex", 1, 0)], now, now).unwrap();
        assert!(
            summary.starts_with("1 done, 0 in progress, 1 run, 0 limits hit, 1 guess to check · "),
            "{summary}"
        );
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        let guessed = report.find("## Guessed answers").expect(&report);
        assert!(guessed < report.find("## Agents").unwrap(), "{report}");
        assert!(
            report.contains("- Which models? Would settle it: check which model you pay for\n"),
            "{report}"
        );
        assert!(report.contains("backed this answer"), "{report}");
        assert!(
            report.contains("- Worked on by: codex (1 run)\n"),
            "{report}"
        );
    }

    #[test]
    fn keep_line_for_a_fix_branch_says_checkpoints_skipped_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let task_dir = dir.path().join("fix-login");
        std::fs::create_dir(&task_dir).unwrap();
        let task = Task {
            slug: "fix-login".into(),
            title: "Fix login".into(),
            kind: "fix".into(),
            why: String::new(),
            brief: String::new(),
            repo: Some(dir.path().join("app")),
            from: vec![],
            dir: task_dir,
            branch: Some("sleepytoken/2026-12-16-fix-login".into()),
            status: Status::Done,
            agents: vec!["codex".into()],
            last_agent: None,
            runs: 1,
            stop_runs: 0,
            failures: 0,
            note: String::new(),
            limited_by: vec![],
        };
        let now = Local::now();
        write(dir.path(), &[task], &[agent_state("codex", 1, 0)], now, now).unwrap();
        let report = std::fs::read_to_string(dir.path().join("REPORT.md")).unwrap();
        let keep = report
            .lines()
            .find(|l| l.starts_with("Keep: "))
            .expect(&report);
        assert!(
            keep.contains("skipped your `pre-commit` and `commit-msg` hooks, so run those checks before you merge"),
            "{keep}"
        );
    }

    #[test]
    fn continue_line_for_a_fix_in_a_folder_with_a_space_has_no_single_quotes() {
        let dir = tempfile::tempdir().unwrap();
        let night = dir.path().join("My Nights");
        let task_dir = night.join("fix-login");
        std::fs::create_dir_all(&task_dir).unwrap();
        let task = Task {
            slug: "fix-login".into(),
            title: "Fix login".into(),
            kind: "fix".into(),
            why: String::new(),
            brief: String::new(),
            repo: Some(dir.path().join("app")),
            from: vec![],
            dir: task_dir.clone(),
            branch: Some("sleepytoken/2026-12-16-fix-login".into()),
            status: Status::Done,
            agents: vec!["codex".into()],
            last_agent: None,
            runs: 1,
            stop_runs: 0,
            failures: 0,
            note: String::new(),
            limited_by: vec![],
        };
        let now = Local::now();
        write(&night, &[task], &[agent_state("codex", 1, 0)], now, now).unwrap();
        let report = std::fs::read_to_string(night.join("REPORT.md")).unwrap();
        let keep = report
            .lines()
            .find(|l| l.starts_with("Keep: "))
            .expect(&report);
        let expected = format!(
            "Continue: `sleepytoken pin \"continue {}\"`",
            util::tilde(&task_dir)
        );
        assert!(keep.contains(&expected), "{keep}");
        // Discard is not in double quotes and stays quoted for the shell.
        assert!(
            keep.contains(&format!("worktree remove {}", util::shell_path(&task_dir))),
            "{keep}"
        );
    }

    #[test]
    fn valid_notify_url_requires_http_scheme() {
        assert_eq!(
            valid_notify_url("https://ntfy.sh/sleepytoken"),
            Some("https://ntfy.sh/sleepytoken")
        );
        assert_eq!(
            valid_notify_url(" http://127.0.0.1:8080/hook "),
            Some("http://127.0.0.1:8080/hook")
        );
        assert_eq!(valid_notify_url("file:///etc/passwd"), None);
        assert_eq!(valid_notify_url(""), None);
    }

    #[test]
    fn notify_url_posts_summary_to_http_endpoint() {
        if util::which("curl").is_none() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let url = format!("http://{addr}/sleepytoken");
        assert!(notify("2 done, 0 in progress", Some(&url)));
        let req = handle.join().unwrap();
        assert!(req.contains("Title: sleepytoken"), "{req}");
        assert!(req.contains("2 done, 0 in progress"), "{req}");
    }

    #[test]
    fn notify_url_returns_false_when_post_fails_or_gets_404() {
        if util::which("curl").is_none() {
            return;
        }
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed.local_addr().unwrap();
        drop(closed);
        assert!(!notify(
            "2 done, 0 in progress",
            Some(&format!("http://{closed_addr}/sleepytoken"))
        ));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ =
                stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nnot found");
        });
        let url = format!("http://{addr}/missing");
        assert!(!notify("2 done, 0 in progress", Some(&url)));
        handle.join().unwrap();
    }

    #[test]
    fn guesses_keep_trailing_parens_and_respect_fence_width() {
        let grill = concat!(
            "1. Which stack?\n",
            "Rust.\n",
            "Source: guess, ask which stack (Rust or Go)\n",
            "\n",
            "````markdown\n",
            "```\n",
            "Source: guess, example inside outer fence\n",
            "```\n",
            "````\n",
            "\n",
            "```inline``` text\n",
            "2. Which DB?\n",
            "SQLite.\n",
            "Source: guess (confirm SQLite vs Postgres)\n",
        );
        assert_eq!(
            guesses(grill),
            vec![
                (
                    Some("Which stack?".into()),
                    "ask which stack (Rust or Go)".into()
                ),
                (
                    Some("Which DB?".into()),
                    "confirm SQLite vs Postgres".into()
                ),
            ]
        );
    }
}
