use std::fs::OpenOptions;
use std::io::{ErrorKind, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use chrono::NaiveTime;

use crate::agents::{self, UsageKind};
use crate::config::Config;
use crate::sources::opencode;
use crate::ui;
use crate::util;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct DetectedAgent {
    pub name: String,
    pub has_usage: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub agents: Vec<DetectedAgent>,
    pub markdown_dirs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InitAnswers {
    pub wake: String,
    pub reserve_percent: Option<f64>,
    pub notify_url: Option<String>,
}

impl Default for InitAnswers {
    fn default() -> Self {
        Self {
            wake: "08:00".into(),
            reserve_percent: Some(20.0),
            notify_url: None,
        }
    }
}

pub fn validate_wake(raw: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(raw.trim(), "%H:%M")
        .with_context(|| format!("wake time {raw:?} is not HH:MM"))
}

/// `has_usage` is true only when the agent reports a percent left, which `reserve_percent` needs.
/// Claude's reader finds limit messages but no percent, so a reserve there would do nothing.
fn detected(agent: &agents::Agent) -> DetectedAgent {
    DetectedAgent {
        name: agent.name.clone(),
        has_usage: matches!(agent.usage, UsageKind::Codex | UsageKind::Agy),
    }
}

fn existing_note_dirs(candidates: &[&str]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    for candidate in candidates {
        let expanded = util::expand(candidate);
        if !expanded.is_dir() {
            continue;
        }
        let real = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        if seen.insert(real) {
            found.push((*candidate).to_string());
        }
    }
    found
}

pub fn probe_env() -> Probe {
    let agents = agents::all(&Config::default())
        .iter()
        .filter(|a| a.path.is_some())
        .map(detected)
        .collect();
    let markdown_dirs = existing_note_dirs(&[
        "~/notes",
        "~/Notes",
        "~/Documents/notes",
        "~/Documents/Notes",
    ]);
    Probe {
        agents,
        markdown_dirs,
    }
}

fn toml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
}

pub fn render_config(probe: &Probe, answers: &InitAnswers) -> String {
    let mut out = String::new();
    out.push_str(
        "# sleepytoken configuration — edit freely or run `sleepytoken config` to check.\n",
    );
    out.push_str(&format!("wake = {}\n", toml_string(&answers.wake)));
    out.push_str("max_tasks = 6\n");
    out.push_str("first_pick = 3\n");
    out.push_str("run_minutes = 90\n");
    out.push_str("retry_minutes = 45\n");
    if let Some(url) = answers
        .notify_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(&format!("notify_url = {}\n", toml_string(url)));
    } else {
        out.push_str("# notify_url = \"https://ntfy.sh/my-sleepytoken\"\n");
    }
    out.push_str("\n[sources]\n");
    out.push_str("# only = [\"markdown\", \"claude\", \"codex\"]\n");
    out.push_str("# skip = [\"apple-notes\", \"apple-reminders\"]\n");
    // Setting `markdown` replaces the default folders (Obsidian, Logseq, the Obsidian vault
    // registry, Claude's memory files), and the folders found here are defaults already.
    if !probe.markdown_dirs.is_empty() {
        out.push_str(&format!(
            "# Found notes in {}: read by default, with Obsidian, Logseq and Claude's memory.\n",
            probe.markdown_dirs.join(", ")
        ));
    }
    out.push_str("# Setting markdown replaces all the default note folders.\n");
    out.push_str("# markdown = [\"~/notes\"]\n");
    out.push_str("# repos = [\"~/code\"]\n");

    let usage_agents: Vec<&DetectedAgent> = probe.agents.iter().filter(|a| a.has_usage).collect();
    if let Some(reserve) = answers.reserve_percent.filter(|r| *r > 0.0) {
        if !usage_agents.is_empty() {
            for agent in usage_agents {
                out.push_str(&format!(
                    "\n[agents.{}]\nreserve_percent = {}\n",
                    agent.name, reserve
                ));
            }
        } else {
            out.push_str(&format!(
                "\n# [agents.codex]\n# reserve_percent = {reserve}\n"
            ));
        }
    } else {
        out.push_str("\n# [agents.codex]\n# reserve_percent = 20\n");
    }
    out
}

fn prompt_line(label: &str, default: &str) -> Result<String> {
    if default.is_empty() {
        print!("{label}: ");
    } else {
        print!("{label} [{default}]: ");
    }
    std::io::stdout().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

/// The reserve answer, a percent. The question says `%`, so `20%` reads like `20`.
fn reserve_answer(raw: &str) -> Result<f64> {
    let number = raw
        .trim()
        .strip_suffix('%')
        .unwrap_or(raw.trim())
        .trim_end();
    let reserve: f64 = number
        .parse()
        .with_context(|| format!("reserve {raw:?} is not a number"))?;
    if !(0.0..=100.0).contains(&reserve) {
        bail!("reserve must be between 0 and 100");
    }
    Ok(reserve)
}

fn notify_answer(raw: &str) -> Result<Option<String>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match crate::report::valid_notify_url(raw) {
        Some(url) => Ok(Some(url.to_string())),
        None => bail!("notify_url {raw:?} needs https:// or http://"),
    }
}

fn collect_answers() -> Result<InitAnswers> {
    let wake = prompt_line("Wake time (HH:MM)", "08:00")?;
    validate_wake(&wake)?;
    let reserve_raw = prompt_line("Morning budget reserve % (0 to disable)", "20")?;
    let reserve = reserve_answer(&reserve_raw)?;
    let notify_raw = prompt_line(
        "Optional notify_url (https://ntfy.sh/your-topic or a webhook)",
        "",
    )?;
    let notify_url = notify_answer(&notify_raw)?;
    Ok(InitAnswers {
        wake,
        reserve_percent: (reserve > 0.0).then_some(reserve),
        notify_url,
    })
}

pub fn default_config_path(explicit: Option<&Path>) -> PathBuf {
    match explicit {
        Some(p) => p.to_path_buf(),
        None => util::state_dir().join("config.toml"),
    }
}

fn write_config_file(path: &Path, rendered: &str, force: bool) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    if !force {
        let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                bail!(
                    "config already exists at {} (pass --force to overwrite)",
                    util::tilde(path)
                );
            }
            Err(err) => {
                return Err(err).with_context(|| format!("writing {}", path.display()));
            }
        };
        file.write_all(rendered.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        file.flush()
            .with_context(|| format!("writing {}", path.display()))?;
        return Ok(());
    }

    // A rename replaces a symlink itself, so write through the link to the
    // file it points to and leave the link alone.
    let linked;
    let path = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        linked = match std::fs::canonicalize(path) {
            Ok(real) => real,
            Err(_) => {
                let to = std::fs::read_link(path)
                    .with_context(|| format!("reading link {}", path.display()))?;
                path.parent().unwrap_or_else(|| Path::new(".")).join(to)
            }
        };
        linked.as_path()
    } else {
        path
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".sleepytoken-config-{}-{seq}.tmp",
        std::process::id()
    ));
    let write_res = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("writing {}", path.display()))?;
        file.write_all(rendered.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        file.flush()
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

pub fn run_init(path: &Path, yes: bool, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "config already exists at {} (pass --force to overwrite)",
            util::tilde(path)
        );
    }
    let probe = probe_env();
    let answers = if !yes && std::io::stdin().is_terminal() {
        ui::banner(env!("CARGO_PKG_VERSION"));
        if probe.agents.is_empty() {
            ui::step("no coding agents found on PATH yet — generating defaults");
        } else {
            let names: Vec<&str> = probe.agents.iter().map(|a| a.name.as_str()).collect();
            ui::step(&format!("found agents: {}", names.join(", ")));
        }
        if !probe.markdown_dirs.is_empty() {
            ui::step(&format!("found notes: {}", probe.markdown_dirs.join(", ")));
        }
        collect_answers()?
    } else {
        InitAnswers::default()
    };
    let rendered = render_config(&probe, &answers);
    let _: Config = toml::from_str(&rendered).context("generated config failed validation")?;
    write_config_file(path, &rendered, force)?;
    ui::ok(&format!("wrote {}", util::tilde(path)));
    Ok(())
}

/// The OpenCode databases `ideas` reads, for the `source` line of `config`.
fn databases_line(dbs: &[PathBuf]) -> Option<String> {
    (!dbs.is_empty()).then(|| {
        let names: Vec<String> = dbs.iter().map(|db| util::tilde(db)).collect();
        format!("opencode: {}", names.join(", "))
    })
}

pub fn format_show(cfg: &Config, explicit: Option<&Path>) -> Result<String> {
    format_show_with(cfg, explicit, &opencode::agent_databases)
}

/// [`format_show`], with how OpenCode's databases are found: tests pass their own, so the
/// output does not depend on the OpenCode installed where they run.
fn format_show_with(
    cfg: &Config,
    explicit: Option<&Path>,
    opencode_dbs: &dyn Fn(&agents::Agent) -> Vec<PathBuf>,
) -> Result<String> {
    let wake = cfg.wake.as_deref().unwrap_or("08:00");
    validate_wake(wake)?;
    cfg.check_days()?;
    cfg.check_first_pick()?;
    cfg.check_out()?;
    // `run` fails on this before the night (#147); say so here too instead of `budget 0 tasks`.
    if cfg.max_tasks == Some(0) {
        bail!("max_tasks must be at least 1");
    }
    if cfg.run_minutes == Some(0) {
        bail!("run_minutes in config must be at least 1");
    }
    cfg.check_retry_minutes()?;
    cfg.check_reserves()?;
    cfg.check_stops()?;
    cfg.check_agents()?;

    let path = default_config_path(explicit);
    let state = if path.is_file() {
        "loaded"
    } else {
        "not found (using defaults)"
    };
    let mut lines = Vec::new();
    lines.push(format!(
        "  {} {} {}",
        ui::bold("config"),
        util::tilde(&path),
        ui::dim(&format!("· {state}"))
    ));
    lines.push(format!("  {} {wake}", ui::bold("wake  ")));
    lines.push(format!(
        "  {} {}",
        ui::bold("out   "),
        util::tilde(&cfg.out_dir())
    ));
    lines.push(format!(
        "  {} {} (first pick {}) · {}m/run · {}m retry · {}d window · save at {}%",
        ui::bold("budget"),
        crate::report::count(cfg.max_tasks.unwrap_or(6), "task", "tasks"),
        cfg.first_pick.unwrap_or(3),
        cfg.run_minutes.unwrap_or(90),
        cfg.retry_minutes.unwrap_or(45),
        cfg.days(),
        cfg.save_at_percent.unwrap_or(1.0),
    ));
    if let Some(picker) = &cfg.picker {
        // A picker that cannot run is passed over at night: the usual order picks instead.
        // `agents::all` leaves out disabled agents, so check the config first: a picker
        // turned off is disabled, not unknown. A table that is neither a built-in nor
        // has a command names no agent at all, even when it says `enabled = false`.
        let disabled = agents::is_disabled(cfg, picker)
            && agents::with_disabled(cfg).iter().any(|a| &a.name == picker);
        let note = if disabled {
            format!(" {}", ui::amber("(disabled, not used)"))
        } else {
            match agents::all(cfg).iter().find(|a| &a.name == picker) {
                Some(agent) if agent.path.is_some() => String::new(),
                Some(_) => format!(" {}", ui::amber("(not installed, not used)")),
                None => format!(" {}", ui::amber("(unknown agent, not used)")),
            }
        };
        lines.push(format!("  {} {picker}{note}", ui::bold("picker")));
    }
    if let Some(url) = &cfg.notify_url {
        let note = if crate::report::valid_notify_url(url).is_some() {
            String::new()
        } else {
            format!(" {}", ui::amber("(ignored: needs https:// or http://)"))
        };
        lines.push(format!("  {} {url}{note}", ui::bold("notify")));
    }
    const SOURCES: [&str; 10] = [
        "markdown",
        "org",
        "bear",
        "apple-notes",
        "apple-reminders",
        "repos",
        "github",
        "notion",
        "linear",
        "jira",
    ];
    let agents = agents::all(cfg);
    // `agents::all` leaves out agents turned off in the config, so check for those
    // separately: they are real agents, not unknown sources (#316). A table that is
    // neither a built-in agent nor has a command is not an agent at all.
    let disabled_agent = |name: &str| {
        agents::is_disabled(cfg, name) && agents::with_disabled(cfg).iter().any(|a| a.name == name)
    };
    let marked = |names: &[String]| {
        names
            .iter()
            .map(|name| {
                if SOURCES.contains(&name.as_str()) || agents.iter().any(|a| &a.name == name) {
                    name.clone()
                } else if disabled_agent(name) {
                    format!("{name} {}", ui::amber("(agent disabled)"))
                } else {
                    format!("{name} {}", ui::amber("(unknown source)"))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut source_parts = Vec::new();
    if let Some(only) = &cfg.sources.only {
        // `only = []` turns every source off, so the night has nothing to mine.
        if only.is_empty() {
            source_parts.push(format!(
                "only: {}",
                ui::amber("nothing (no source is read, so no idea is found)")
            ));
        } else {
            source_parts.push(format!("only: {}", marked(only)));
        }
    }
    if !cfg.sources.skip.is_empty() {
        source_parts.push(format!("skip: {}", marked(&cfg.sources.skip)));
    }
    // The sources and session readers skip a missing folder without a word, so say it here
    // (#135). An `org` entry can be a file, so this checks that the path exists, not that it is
    // a folder.
    let found = |paths: &[String]| {
        paths
            .iter()
            .map(|path| {
                if util::expand(path).exists() {
                    path.clone()
                } else {
                    format!("{path} {}", ui::amber("(not found)"))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !cfg.sources.markdown.is_empty() {
        source_parts.push(format!("markdown: {}", found(&cfg.sources.markdown)));
    }
    if !cfg.sources.org.is_empty() {
        source_parts.push(format!("org: {}", found(&cfg.sources.org)));
    }
    if !cfg.sources.repos.is_empty() {
        source_parts.push(format!("repos: {}", found(&cfg.sources.repos)));
    }
    // These files sit outside the agent's session folders, so name the ones `ideas` will read.
    if let Some(agent) = agents.iter().find(|a| a.name == "opencode")
        && crate::sources::reads_sessions(cfg, agent)
        && let Some(dbs) = databases_line(&opencode_dbs(agent))
    {
        source_parts.push(dbs);
    }
    if !source_parts.is_empty() {
        lines.push(format!(
            "  {} {}",
            ui::bold("source"),
            source_parts.join(" · ")
        ));
    }
    if !cfg.agents.is_empty() {
        lines.push(String::new());
        for (name, over) in &cfg.agents {
            let mut notes = Vec::new();
            if over.enabled == Some(false) {
                notes.push("disabled".to_string());
            }
            if let Some(daily) = over.daily_requests
                && daily > 0
            {
                // Only Gemini's usage reader reads `daily_requests` (#318), so say so
                // instead of showing it as applied on every other agent. Decide by the
                // configured usage kind, not `agents::all`: that drops disabled agents,
                // so a disabled gemini would be flagged as not reading it.
                let read = agents::usage_kind(name) == UsageKind::Gemini;
                if read {
                    notes.push(format!("{daily} requests/day"));
                } else {
                    notes.push(format!(
                        "{daily} requests/day {}",
                        ui::amber("(not used: only gemini reads it)")
                    ));
                }
            }
            if let Some(r) = over.reserve_percent {
                notes.push(format!("reserve {r}%"));
            }
            // A command that cannot be found never runs, so mark it like a missing folder
            // (#321): `agents::all` already leaves such an agent's `path` empty.
            let mut command_not_found = None;
            match over.command.as_deref() {
                Some([]) if agents::is_builtin(name) => {
                    notes.push("empty command, the default is used".to_string());
                }
                Some([]) | None => {}
                Some(cmd) => {
                    notes.push("custom command".to_string());
                    if agents
                        .iter()
                        .find(|a| &a.name == name)
                        .is_some_and(|a| a.path.is_none())
                    {
                        command_not_found = cmd.first().cloned();
                    }
                }
            }
            match over.sessions.as_deref() {
                Some([]) if agents::is_builtin(name) => {
                    notes.push("empty sessions, the default is used".to_string());
                }
                Some([]) | None => {}
                Some(sessions) => notes.push(format!("sessions: {}", found(sessions))),
            }
            if let Some(like) = &over.like {
                notes.push(format!("like {like}"));
            }
            if let Some(dir) = &over.config_dir {
                notes.push(format!("config_dir {dir}"));
            }
            if let Some(stop) = &over.stop {
                notes.push(format!("stop {stop}"));
            }
            let mut invalid_patterns = Vec::new();
            let mut empty_pattern = false;
            if let Some(patterns) = &over.limit_patterns
                && !patterns.is_empty()
            {
                notes.push(format!("{} limit pattern(s)", patterns.len()));
                for pat in patterns {
                    // `agents::apply` leaves these out: they would match every reply.
                    if pat.trim().is_empty() {
                        empty_pattern = true;
                    } else if regex::Regex::new(pat).is_err() {
                        invalid_patterns.push(pat.as_str());
                    }
                }
            }
            // `agents::all` drops a table that is neither a built-in agent nor has a command, so
            // say so instead of showing it as applied (#134).
            let ignored = !agents::is_builtin(name)
                && over.like.is_none()
                && over.config_dir.is_none()
                && over.command.as_ref().is_none_or(|cmd| cmd.is_empty());
            // A reserve needs a percent left, which only Codex, `agy` and Gemini with
            // `daily_requests` report (#317): say so instead of showing it as set. A disabled
            // or unknown agent already says why it does nothing, so it gets no second note.
            let reserve_unused = over.reserve_percent.is_some_and(|r| r > 0.0)
                && !ignored
                && over.enabled != Some(false)
                && !agents.iter().find(|a| &a.name == name).is_some_and(|a| {
                    matches!(a.usage, UsageKind::Codex | UsageKind::Agy)
                        || (a.usage == UsageKind::Gemini && a.daily_requests.is_some())
                });
            let mut shown = Vec::new();
            if !notes.is_empty() {
                shown.push(ui::dim(&notes.join(" · ")));
            }
            if reserve_unused {
                shown.push(ui::amber(&format!(
                    "(not used: {name} reports no percent left)"
                )));
            }
            if let Some(dir) = agents::missing_config_dir(name, over) {
                shown.push(ui::amber(&format!(
                    "(config_dir not found: {dir}; the agent has no login or sessions there yet)"
                )));
            }
            if over.like.is_some()
                && command_not_found.is_none()
                && let Some(a) = agents.iter().find(|a| &a.name == name)
                && a.path.is_none()
            {
                command_not_found = a.command.first().cloned();
            }
            if let Some(bin) = command_not_found {
                shown.push(ui::amber(&format!("({bin} not found)")));
            }
            for pat in invalid_patterns {
                shown.push(ui::amber(&format!("(not a valid regex: {pat})")));
            }
            if empty_pattern {
                shown.push(ui::amber("(empty pattern, ignored)"));
            }
            if ignored {
                shown.push(ui::amber("(unknown agent, no command)"));
            }
            if !shown.is_empty() {
                lines.push(format!(
                    "  {} {}",
                    ui::bold(&format!("{name:<8}")),
                    shown.join(" ")
                ));
            }
        }
    }
    Ok(lines.join("\n"))
}

pub fn run_show(cfg: &Config, explicit: Option<&Path>) -> Result<()> {
    let body = format_show(cfg, explicit)?;
    ui::banner(env!("CARGO_PKG_VERSION"));
    println!("{body}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `config` as it shows on a machine without OpenCode databases.
    fn show(cfg: &Config, explicit: Option<&Path>) -> Result<String> {
        format_show_with(cfg, explicit, &|_| Vec::new())
    }

    #[test]
    fn rendered_config_parses_strictly_with_deny_unknown_fields() {
        let probe = Probe {
            agents: vec![
                DetectedAgent {
                    name: "codex".into(),
                    has_usage: true,
                },
                DetectedAgent {
                    name: "claude".into(),
                    has_usage: false,
                },
                DetectedAgent {
                    name: "gemini".into(),
                    has_usage: false,
                },
            ],
            markdown_dirs: vec!["~/notes".into()],
        };
        let answers = InitAnswers {
            wake: "07:30".into(),
            reserve_percent: Some(25.0),
            notify_url: Some("https://ntfy.sh/test-topic".into()),
        };
        let text = render_config(&probe, &answers);
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.wake.as_deref(), Some("07:30"));
        assert_eq!(
            cfg.notify_url.as_deref(),
            Some("https://ntfy.sh/test-topic")
        );
        assert!(cfg.sources.markdown.is_empty());
        assert!(text.contains("# Found notes in ~/notes"));
        assert_eq!(cfg.agents["codex"].reserve_percent, Some(25.0));
        assert!(!cfg.agents.contains_key("claude"));
        assert!(!cfg.agents.contains_key("gemini"));
    }

    #[test]
    fn only_agents_that_report_a_percent_get_a_reserve() {
        let all = agents::all(&Config::default());
        let pick = |names: &[&str]| Probe {
            agents: all
                .iter()
                .filter(|a| names.contains(&a.name.as_str()))
                .map(detected)
                .collect(),
            markdown_dirs: vec![],
        };
        let answers = InitAnswers::default();

        let text = render_config(&pick(&["claude", "codex"]), &answers);
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.agents["codex"].reserve_percent, Some(20.0));
        assert!(!cfg.agents.contains_key("claude"));

        let text = render_config(&pick(&["claude"]), &answers);
        let cfg: Config = toml::from_str(&text).unwrap();
        assert!(cfg.agents.is_empty());
        assert!(text.contains("# [agents.codex]"));
    }

    #[test]
    fn format_show_validates_wake_and_surfaces_effective_fields() {
        let bad: Config = toml::from_str("wake = \"not-a-time\"\n").unwrap();
        assert!(show(&bad, None).is_err());

        // The same error as `run` (#147), not `budget 0 tasks`.
        let zero: Config = toml::from_str("max_tasks = 0\n").unwrap();
        assert_eq!(
            show(&zero, None).unwrap_err().to_string(),
            "max_tasks must be at least 1"
        );
        let one: Config = toml::from_str("max_tasks = 1\n").unwrap();
        assert!(show(&one, None).is_ok());

        // first_pick = 0 picks nothing, and the night ends with "nothing to work on".
        let zero: Config = toml::from_str("first_pick = 0\n").unwrap();
        assert_eq!(
            show(&zero, None).unwrap_err().to_string(),
            "first_pick in config must be at least 1"
        );
        let one: Config = toml::from_str("first_pick = 1\n").unwrap();
        assert!(show(&one, None).is_ok());

        let zero: Config = toml::from_str("run_minutes = 0\n").unwrap();
        assert_eq!(
            show(&zero, None).unwrap_err().to_string(),
            "run_minutes in config must be at least 1"
        );
        let one: Config = toml::from_str("run_minutes = 1\n").unwrap();
        assert!(show(&one, None).is_ok());
        // retry_minutes = 0 would ask a limited agent again at once, all night.
        let zero: Config = toml::from_str("retry_minutes = 0\n").unwrap();
        assert_eq!(
            show(&zero, None).unwrap_err().to_string(),
            "retry_minutes in config must be at least 1"
        );
        let one: Config = toml::from_str("retry_minutes = 1\n").unwrap();
        assert!(show(&one, None).is_ok());

        let cfg: Config = toml::from_str(
            r#"
wake = "07:30"
days = 14
save_at_percent = 0.5
[sources]
only = ["markdown", "org"]
skip = ["org"]
markdown = ["~/private-notes"]
[agents.codex]
reserve_percent = 12.5
sessions = ["~/.codex/custom"]
limit_patterns = ["custom limit"]
[agents.gemini]
daily_requests = 1000
[agents.qwen]
daily_requests = 0
"#,
        )
        .unwrap();
        let out = show(&cfg, None).unwrap();
        assert!(out.contains("14d window"));
        assert!(out.contains("save at 0.5%"));
        assert!(out.contains("only: markdown, org"));
        assert!(out.contains("skip: org"));
        assert!(out.contains("markdown: ~/private-notes"));
        assert!(out.contains("reserve 12.5%"));
        assert!(out.contains("sessions: ~/.codex/custom"));
        assert!(out.contains("1 limit pattern(s)"));
        assert!(out.contains("1000 requests/day"));
        assert!(!out.contains("qwen"));
        assert!(!out.contains("ignored"));
    }

    #[test]
    fn format_show_flags_daily_requests_only_gemini_reads() {
        let cfg: Config = toml::from_str(
            r#"
[agents.codex]
daily_requests = 500
[agents.claude]
daily_requests = 500
[agents.gemini]
daily_requests = 500
[agents.mine]
command = ["mine", "{prompt}"]
daily_requests = 500
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("no {name} line in {out}"))
                .to_string()
        };
        for name in ["codex", "claude", "mine"] {
            assert!(
                line(name).contains("500 requests/day (not used: only gemini reads it)"),
                "{out}"
            );
        }
        assert!(line("gemini").ends_with("500 requests/day"), "{out}");
        assert!(!line("gemini").contains("not used"), "{out}");

        // A disabled gemini still reads it when re-enabled, so it is not flagged:
        // `agents::all` drops disabled agents and must not decide this.
        let cfg: Config = toml::from_str(
            "[agents.gemini]\nenabled = false\ndaily_requests = 500\n[agents.codex]\nenabled = false\ndaily_requests = 500\n",
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("no {name} line in {out}"))
                .to_string()
        };
        assert!(
            line("gemini").contains("disabled · 500 requests/day"),
            "{out}"
        );
        assert!(!line("gemini").contains("not used"), "{out}");
        assert!(
            line("codex").contains("500 requests/day (not used: only gemini reads it)"),
            "{out}"
        );
    }

    #[test]
    fn format_show_flags_an_empty_only_list() {
        let cfg: Config = toml::from_str("[sources]\nonly = []\n").unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        assert!(
            out.contains("only: nothing (no source is read, so no idea is found)"),
            "{out}"
        );
    }

    #[test]
    fn format_show_flags_a_notify_url_that_will_be_ignored() {
        let cfg: Config = toml::from_str("notify_url = \"ntfy.sh/my-sleepytoken\"\n").unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        assert!(
            out.contains("ntfy.sh/my-sleepytoken (ignored: needs https:// or http://)"),
            "{out}"
        );
        let cfg: Config =
            toml::from_str("notify_url = \"https://ntfy.sh/my-sleepytoken\"\n").unwrap();
        assert!(!show(&cfg, None).unwrap().contains("ignored"));
    }

    #[test]
    fn format_show_marks_an_unknown_picker() {
        let line = |toml_text: &str| -> String {
            let cfg: Config = toml::from_str(toml_text).unwrap();
            let out = ui::strip_ansi(&show(&cfg, None).unwrap());
            out.lines()
                .find(|l| l.contains("picker"))
                .unwrap_or_default()
                .to_string()
        };
        assert!(line("picker = \"codx\"\n").ends_with("picker codx (unknown agent, not used)"));
        // A picker turned off in the config is disabled, not unknown (#315).
        let disabled = "picker = \"codex\"\n[agents.codex]\nenabled = false\n";
        assert!(
            line(disabled).ends_with("picker codex (disabled, not used)"),
            "{}",
            line(disabled)
        );
        // A custom agent whose command does not exist is not installed (#315).
        let missing = "picker = \"mine\"\n[agents.mine]\ncommand = [\"sleepytoken-no-such-command\", \"{prompt}\"]\n";
        assert!(
            line(missing).ends_with("picker mine (not installed, not used)"),
            "{}",
            line(missing)
        );
        // An installed picker gets no note. Point a custom agent at this test binary,
        // so the check does not depend on which agents the machine has installed.
        let exe = std::env::current_exe().unwrap();
        let exe = exe
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let custom =
            format!("picker = \"mine\"\n[agents.mine]\ncommand = [\"{exe}\", \"{{prompt}}\"]\n");
        assert!(line(&custom).ends_with("picker mine"), "{}", line(&custom));
    }

    #[test]
    fn format_show_marks_unknown_source_in_only_and_skip() {
        let cfg: Config = toml::from_str(
            r#"
[agents.my-agent]
command = ["my-agent", "--prompt", "{prompt}"]
[agents.codex]
enabled = false
[agents.claude]
enabled = false
[sources]
only = ["markdwon", "codex", "markdown", "my-agent"]
skip = ["markdown", "my-agent", "claude"]
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        assert!(
            out.contains(
                "only: markdwon (unknown source), codex (agent disabled), markdown, my-agent"
            ),
            "{out}"
        );
        assert!(
            out.contains("skip: markdown, my-agent, claude (agent disabled)\n"),
            "{out}"
        );
    }

    #[test]
    fn format_show_marks_missing_markdown_org_and_repos_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        std::fs::create_dir(&notes).unwrap();
        let todo = tmp.path().join("todo.org");
        std::fs::write(&todo, "* TODO Write a changelog generator\n").unwrap();
        let missing = tmp.path().join("note");
        let mut cfg = Config::default();
        cfg.sources.markdown = vec![notes.display().to_string(), missing.display().to_string()];
        cfg.sources.org = vec![todo.display().to_string()];
        cfg.sources.repos = vec![tmp.path().join("cdoe").display().to_string()];
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        assert!(
            out.contains(&format!(
                "markdown: {}, {} (not found) · ",
                notes.display(),
                missing.display()
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!("org: {} · ", todo.display())),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "repos: {} (not found)",
                tmp.path().join("cdoe").display()
            )),
            "{out}"
        );
        assert_eq!(out.matches("(not found)").count(), 2, "{out}");
    }

    #[test]
    fn format_show_marks_a_missing_agent_sessions_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let there = tmp.path().join("sessions");
        std::fs::create_dir(&there).unwrap();
        let missing = tmp.path().join("no-such-sessions");
        let cfg: Config = toml::from_str(&format!(
            "[agents.codex]
sessions = [{:?}, {:?}]
",
            there.display().to_string(),
            missing.display().to_string()
        ))
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        assert!(
            out.contains(&format!(
                "sessions: {}, {} (not found)",
                there.display(),
                missing.display()
            )),
            "{out}"
        );
        assert_eq!(out.matches("(not found)").count(), 1, "{out}");
    }

    #[test]
    fn format_show_names_the_opencode_databases_ideas_reads() {
        assert_eq!(databases_line(&[]), None);
        let one = PathBuf::from("/data/opencode.db");
        assert_eq!(
            databases_line(std::slice::from_ref(&one)).as_deref(),
            Some("opencode: /data/opencode.db")
        );
        let two = [one, PathBuf::from("/data/opencode-beta.db")];
        assert_eq!(
            databases_line(&two).as_deref(),
            Some("opencode: /data/opencode.db, /data/opencode-beta.db")
        );
        let found = |_: &agents::Agent| vec![PathBuf::from("/data/opencode.db")];
        let on = format_show_with(&Config::default(), None, &found).unwrap();
        assert!(on.contains("opencode: /data/opencode.db"), "{on}");
        let skipped: Config = toml::from_str("[sources]\nskip = [\"opencode\"]\n").unwrap();
        assert!(
            !format_show_with(&skipped, None, &found)
                .unwrap()
                .contains("opencode:")
        );
        // `sessions = []` keeps the agent's own folders, so its databases are still named.
        let empty: Config = toml::from_str("[agents.opencode]\nsessions = []\n").unwrap();
        assert!(
            format_show_with(&empty, None, &found)
                .unwrap()
                .contains("opencode: /data/opencode.db")
        );
    }

    #[test]
    fn format_show_marks_an_agent_table_that_does_nothing() {
        let cfg: Config = toml::from_str(
            r#"
[agents.gemeni]
enabled = false
[agents.gemini]
reserve_percent = 10
[agents.mine]
reserve_percent = 10
[agents.empty]
command = []
[agents.codex]
command = []
[agents.my-agent]
command = ["my-agent", "--prompt", "{prompt}"]
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("no {name} line in {out}"))
                .to_string()
        };
        assert!(
            line("gemeni").ends_with("disabled (unknown agent, no command)"),
            "{out}"
        );
        assert!(
            line("mine").ends_with("reserve 10% (unknown agent, no command)"),
            "{out}"
        );
        // An empty command is no custom command: a custom agent has nothing to run, and a
        // built-in one keeps its own.
        assert_eq!(
            line("empty").trim(),
            "empty    (unknown agent, no command)",
            "{out}"
        );
        assert!(
            line("codex").ends_with("empty command, the default is used"),
            "{out}"
        );
        // Gemini without `daily_requests` reports no percent left, so its reserve is unused.
        assert!(
            line("gemini").ends_with("reserve 10% (not used: gemini reports no percent left)"),
            "{out}"
        );
        // Whether `my-agent` is on this machine's PATH decides the not-found note (#321),
        // which the next test checks with paths it controls.
        assert!(line("my-agent").contains("custom command"), "{out}");
        assert!(!line("my-agent").contains("unknown agent"), "{out}");
    }

    #[test]
    fn format_show_marks_a_custom_command_that_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("my-agent");
        std::fs::write(&exe, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let missing = tmp.path().join("my-agnet");
        let mut cfg = Config::default();
        for (name, bin) in [("mine", &missing), ("found", &exe)] {
            cfg.agents.insert(
                name.to_string(),
                crate::config::AgentOverride {
                    command: Some(vec![bin.display().to_string(), "{prompt}".to_string()]),
                    ..Default::default()
                },
            );
        }
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("no {name} line in {out}"))
                .to_string()
        };
        assert!(
            line("mine").ends_with(&format!("custom command ({} not found)", missing.display())),
            "{out}"
        );
        assert!(line("found").ends_with("custom command"), "{out}");
    }

    #[test]
    fn format_show_marks_a_reserve_on_an_agent_with_no_percent_left() {
        let cfg: Config = toml::from_str(
            r#"
[agents.claude]
reserve_percent = 20
[agents.codex]
reserve_percent = 20
[agents.agy]
reserve_percent = 20
[agents.gemini]
reserve_percent = 20
daily_requests = 1000
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("no {name} line in {out}"))
                .to_string()
        };
        assert!(
            line("claude").ends_with("reserve 20% (not used: claude reports no percent left)"),
            "{out}"
        );
        assert!(line("codex").ends_with("reserve 20%"), "{out}");
        assert!(line("agy").ends_with("reserve 20%"), "{out}");
        assert!(line("gemini").ends_with("reserve 20%"), "{out}");
    }

    #[test]
    fn format_show_notes_empty_sessions_of_a_builtin_agent() {
        let cfg: Config = toml::from_str(
            r#"
[agents.codex]
sessions = []
[agents.mine]
command = ["mine", "{prompt}"]
sessions = []
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(&format!("{name} ")))
                .unwrap_or_else(|| panic!("no {name} line in {out}"))
                .to_string()
        };
        assert!(
            line("codex").ends_with("empty sessions, the default is used"),
            "{out}"
        );
        // A custom agent has no default folders: nothing to note.
        assert!(!line("mine").contains("empty sessions"), "{out}");
    }

    #[test]
    fn format_show_marks_invalid_limit_patterns_as_not_a_valid_regex() {
        let cfg: Config = toml::from_str(
            r#"
[agents.fake]
command = ["sh", "-c", "echo hi", "{prompt}"]
limit_patterns = ["out of tokens", "no juice left (plan: free"]
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let fake_line = out
            .lines()
            .find(|l| l.trim_start().starts_with("fake"))
            .expect("fake line");
        assert!(fake_line.contains("2 limit pattern(s)"), "{out}");
        assert!(
            fake_line.contains("(not a valid regex: no juice left (plan: free)"),
            "{out}"
        );
        assert!(
            !fake_line.contains("(not a valid regex: out of tokens)"),
            "{out}"
        );
    }

    #[test]
    fn format_show_marks_empty_limit_patterns_as_ignored() {
        let cfg: Config = toml::from_str(
            r#"
[agents.fake]
command = ["sh", "-c", "echo hi", "{prompt}"]
limit_patterns = ["", "out of tokens"]
"#,
        )
        .unwrap();
        let out = ui::strip_ansi(&show(&cfg, None).unwrap());
        let fake_line = out
            .lines()
            .find(|l| l.trim_start().starts_with("fake"))
            .expect("fake line");
        assert!(fake_line.contains("(empty pattern, ignored)"), "{out}");
        assert!(!fake_line.contains("(not a valid regex"), "{out}");
    }

    #[test]
    fn reserve_answer_takes_a_percent_sign() {
        // The question says `%`, so `20%` is an answer like `20`.
        assert_eq!(reserve_answer("20").unwrap(), 20.0);
        assert_eq!(reserve_answer("20%").unwrap(), 20.0);
        assert_eq!(reserve_answer(" 12.5 % ").unwrap(), 12.5);
        assert_eq!(reserve_answer("0%").unwrap(), 0.0);
        assert_eq!(
            reserve_answer("150%").unwrap_err().to_string(),
            "reserve must be between 0 and 100"
        );
        assert_eq!(
            reserve_answer("lots").unwrap_err().to_string(),
            "reserve \"lots\" is not a number"
        );
    }

    #[test]
    fn notify_answer_accepts_empty_and_http_urls_only() {
        assert_eq!(notify_answer("").unwrap(), None);
        assert_eq!(notify_answer("   ").unwrap(), None);
        assert_eq!(
            notify_answer("https://ntfy.sh/my-topic").unwrap(),
            Some("https://ntfy.sh/my-topic".into())
        );
        assert_eq!(
            notify_answer(" http://127.0.0.1:8080/hook ").unwrap(),
            Some("http://127.0.0.1:8080/hook".into())
        );
        let err = notify_answer("ntfy.sh/my-sleepytoken").unwrap_err();
        assert_eq!(
            err.to_string(),
            "notify_url \"ntfy.sh/my-sleepytoken\" needs https:// or http://"
        );
    }

    #[test]
    fn run_init_refuses_overwrite_without_force_and_writes_with_yes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        run_init(&path, true, false).unwrap();
        assert!(path.is_file());
        let text = std::fs::read_to_string(&path).unwrap();
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.wake.as_deref(), Some("08:00"));

        assert!(run_init(&path, true, false).is_err());
        run_init(&path, true, true).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_init_force_keeps_a_symlinked_config_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("dotfiles.toml");
        std::fs::write(&target, "wake = \"07:00\"\n").unwrap();
        let path = tmp.path().join("config.toml");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        run_init(&path, true, true).unwrap();

        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let cfg: Config = toml::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(cfg.wake.as_deref(), Some("08:00"));
    }

    #[cfg(unix)]
    #[test]
    fn run_init_names_the_path_it_cannot_write() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();

        let path = locked.join("config.toml");
        let err = run_init(&path, true, false).unwrap_err();
        let shown = format!("{err:#}");
        assert!(
            shown.contains(&format!("writing {}", path.display())),
            "{shown}"
        );

        let nested = locked.join("sub").join("config.toml");
        let err = run_init(&nested, true, false).unwrap_err();
        let shown = format!("{err:#}");
        assert!(
            shown.contains(&format!("creating {}", locked.join("sub").display())),
            "{shown}"
        );

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn existing_note_dirs_deduplicates_canonical_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes");
        let alias = tmp.path().join("notes-link");
        std::fs::create_dir(&notes).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&notes, &alias).unwrap();
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(&notes, &alias);

        let notes_s = notes.to_string_lossy().into_owned();
        let alias_s = alias.to_string_lossy().into_owned();
        let missing_s = tmp.path().join("missing").to_string_lossy().into_owned();
        let kept = existing_note_dirs(&[notes_s.as_str(), alias_s.as_str(), missing_s.as_str()]);
        assert_eq!(kept, vec![notes_s]);
    }

    #[test]
    fn a_disabled_account_is_a_known_agent_not_an_unknown_one() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg: Config = toml::from_str(&format!(
            "picker = \"work\"\n[sources]\nskip = [\"work\"]\n\
             [agents.work]\nlike = \"claude\"\nconfig_dir = '{}'\nenabled = false\n",
            tmp.path().display()
        ))
        .unwrap();
        let shown = show(&cfg, None).unwrap();
        assert!(shown.contains("(disabled, not used)"), "{shown}");
        assert!(shown.contains("(agent disabled)"), "{shown}");
        assert!(!shown.contains("unknown"), "{shown}");
    }
}
