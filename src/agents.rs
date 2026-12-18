use std::path::{Path, PathBuf};

use crate::config::{AgentOverride, Config};
use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageKind {
    Codex,
    Claude,
    Agy,
    Gemini,
    None,
}

#[derive(Debug, Clone)]
pub struct SessionDir {
    pub dir: String,
    pub exts: Vec<String>,
    pub contains: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Agent {
    pub name: String,
    pub command: Vec<String>,
    pub limit_patterns: Vec<String>,
    pub sessions: Vec<SessionDir>,
    pub usage: UsageKind,
    pub reserve_percent: Option<f64>,
    pub daily_requests: Option<u64>,
    pub path: Option<PathBuf>,
}

struct Builtin {
    name: &'static str,
    command: &'static [&'static str],
    limits: &'static [&'static str],
    sessions: &'static [(&'static str, &'static [&'static str], Option<&'static str>)],
    usage: UsageKind,
}

const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "claude",
        command: &[
            "claude",
            "-p",
            "{prompt}",
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            "Bash",
            "Read",
            "Edit",
            "Write",
            "Glob",
            "Grep",
            "WebSearch",
            "WebFetch",
            "TodoWrite",
            "--disallowedTools",
            "Bash(git push:*)",
            "Bash(gh:*)",
            "Bash(npm publish:*)",
            "Bash(cargo publish:*)",
        ],
        limits: &[r"(?i)claude ai usage limit reached"],
        sessions: &[("~/.claude/projects", &["jsonl"], None)],
        usage: UsageKind::Claude,
    },
    Builtin {
        name: "codex",
        command: &[
            "codex",
            "exec",
            "--sandbox",
            "workspace-write",
            "-c",
            "sandbox_workspace_write.network_access=true",
            "--skip-git-repo-check",
            "{prompt}",
        ],
        limits: &[r"(?i)you've hit your usage limit"],
        sessions: &[("~/.codex/sessions", &["jsonl", "zst"], None)],
        usage: UsageKind::Codex,
    },
    Builtin {
        name: "gemini",
        command: &["gemini", "--approval-mode", "yolo", "{prompt}"],
        limits: &[
            r"(?i)(?:quota (?:limit (?:reached|exceeded)|reached)|out of quota|insufficient quota)",
            r#"(?i)(?:"RESOURCE_EXHAUSTED"|RESOURCE_EXHAUSTED:)"#,
        ],
        // `.jsonl` since Gemini CLI writes one record per line; `.json` before that.
        sessions: &[("~/.gemini/tmp", &["json", "jsonl"], Some("/chats/"))],
        usage: UsageKind::Gemini,
    },
    Builtin {
        name: "agy",
        command: &[
            "agy",
            "-p",
            "{prompt}",
            "--mode",
            "accept-edits",
            "--sandbox",
            "--disable-slash-commands",
            "--settings",
            r#"{"enableTerminalSandbox":true,"toolPermission":"proceed-in-sandbox","permissions":{"deny":["command(git push)","command(gh)","command(npm publish)","command(cargo publish)"]}}"#,
        ],
        limits: &[
            r"(?i)(?:quota (?:limit (?:reached|exceeded)|reached)|out of quota|insufficient quota)",
            r#"(?i)(?:"RESOURCE_EXHAUSTED"|RESOURCE_EXHAUSTED:)"#,
        ],
        sessions: &[
            (
                "~/.gemini/antigravity-cli/brain",
                &["jsonl"],
                Some("transcript.jsonl"),
            ),
            (
                "~/.gemini/antigravity/brain",
                &["jsonl"],
                Some("transcript.jsonl"),
            ),
        ],
        usage: UsageKind::Agy,
    },
    Builtin {
        name: "grok",
        command: &["grok", "-p", "{prompt}"],
        limits: &[],
        sessions: &[("~/.grok", &["json", "jsonl"], None)],
        usage: UsageKind::None,
    },
    Builtin {
        name: "cursor",
        command: &[
            "cursor-agent",
            "-p",
            "--force",
            "--output-format",
            "text",
            "{prompt}",
        ],
        limits: &[],
        sessions: &[("~/.cursor/chats", &["json", "jsonl"], None)],
        usage: UsageKind::None,
    },
    Builtin {
        name: "copilot",
        command: &[
            "copilot",
            "-p",
            "{prompt}",
            "--allow-all-tools",
            "--deny-tool",
            "shell(git push)",
            "--deny-tool",
            "shell(gh)",
            "--deny-tool",
            "shell(npm publish)",
            "--deny-tool",
            "shell(cargo publish)",
        ],
        limits: &[
            r"(?i)hit the rate limit for this model",
            r"(?i)reached your weekly rate limit",
            r"(?i)rate limited\. pausing",
        ],
        sessions: &[
            ("~/.copilot/session-state", &["jsonl", "json"], None),
            ("~/.copilot/history-session-state", &["json"], None),
        ],
        usage: UsageKind::None,
    },
    Builtin {
        name: "opencode",
        command: &["opencode", "run", "{prompt}"],
        limits: &[r"(?i)free usage exceeded"],
        // The `storage` files of OpenCode before 1.2. Later versions keep sessions in
        // `opencode.db`, which `sources::opencode` finds and reads next to these.
        sessions: &[(
            "~/.local/share/opencode/storage",
            &["json"],
            Some("/message/"),
        )],
        usage: UsageKind::None,
    },
    Builtin {
        name: "qwen",
        command: &["qwen", "--yolo", "{prompt}"],
        limits: &[
            r"(?i)(?:quota (?:limit (?:reached|exceeded)|reached)|out of quota|insufficient quota)",
        ],
        // Current Qwen Code writes `projects/<project>/chats/<session>.jsonl`; older versions
        // wrote `tmp/<hash>/chats/*.json`, as Gemini CLI did.
        sessions: &[
            ("~/.qwen/projects", &["jsonl"], Some("/chats/")),
            ("~/.qwen/tmp", &["json"], Some("/chats/")),
        ],
        usage: UsageKind::None,
    },
    Builtin {
        name: "droid",
        command: &["droid", "exec", "--auto", "medium", "{prompt}"],
        limits: &[],
        sessions: &[("~/.factory/sessions", &["jsonl"], None)],
        usage: UsageKind::None,
    },
    Builtin {
        name: "amp",
        command: &["amp", "--dangerously-allow-all", "-x", "{prompt}"],
        limits: &[r"(?i)used up your usage balance"],
        sessions: &[],
        usage: UsageKind::None,
    },
    Builtin {
        name: "goose",
        command: &["goose", "run", "-t", "{prompt}"],
        limits: &[r"(?im)^\s*credits exhausted\b"],
        // `sessions.db` since goose 1.10; the `.jsonl` files of older versions stay on disk.
        sessions: &[("~/.local/share/goose/sessions", &["jsonl", "db"], None)],
        usage: UsageKind::None,
    },
    Builtin {
        name: "crush",
        command: &["crush", "run", "{prompt}"],
        limits: &[],
        sessions: &[],
        usage: UsageKind::None,
    },
    Builtin {
        name: "aider",
        command: &[
            "aider",
            "--yes-always",
            "--no-auto-commits",
            "--message",
            "{prompt}",
        ],
        limits: &[r"(?im)^\s*insufficient credits\b"],
        sessions: &[],
        usage: UsageKind::None,
    },
];

/// Whether `name` is one of the agents sleepytoken knows without a `command` in the config.
pub fn is_builtin(name: &str) -> bool {
    BUILTINS.iter().any(|b| b.name == name)
}

/// The usage reader configured for `name`, whether or not the agent is enabled:
/// `all` drops disabled agents, so it cannot answer this for them. A custom
/// agent has no usage reader.
pub fn usage_kind(name: &str) -> UsageKind {
    BUILTINS
        .iter()
        .find(|b| b.name == name)
        .map_or(UsageKind::None, |b| b.usage)
}

/// Claude Code keeps its files in `$CLAUDE_CONFIG_DIR` and Codex in `$CODEX_HOME` when those
/// are set, instead of `~/.claude` and `~/.codex`, and goose and OpenCode keep theirs in
/// `$XDG_DATA_HOME` instead of `~/.local/share`: a session folder follows them.
pub(crate) fn moved_home(dir: &str, env: impl Fn(&str) -> Option<String>) -> String {
    for (home, key) in [
        ("~/.claude", "CLAUDE_CONFIG_DIR"),
        ("~/.codex", "CODEX_HOME"),
        ("~/.local/share", "XDG_DATA_HOME"),
    ] {
        if let Some(rest) = dir.strip_prefix(home)
            && (rest.is_empty() || rest.starts_with('/'))
            && let Some(moved) = env(key).filter(|v| !v.trim().is_empty())
        {
            return format!("{}{rest}", moved.trim_end_matches(['/', '\\']));
        }
    }
    dir.to_string()
}

pub fn all(cfg: &Config) -> Vec<Agent> {
    let mut out = with_disabled(cfg);
    out.retain(|a| !is_disabled(cfg, &a.name));
    out
}

/// Whether the config turns this agent off with `enabled = false`.
pub fn is_disabled(cfg: &Config, name: &str) -> bool {
    cfg.agents.get(name).and_then(|o| o.enabled) == Some(false)
}

/// Every known agent, including the ones turned off in the config, for `status` to list.
pub fn with_disabled(cfg: &Config) -> Vec<Agent> {
    let mut out: Vec<Agent> = BUILTINS
        .iter()
        .map(|b| Agent {
            name: b.name.into(),
            command: b.command.iter().map(|s| s.to_string()).collect(),
            limit_patterns: b.limits.iter().map(|s| s.to_string()).collect(),
            sessions: b
                .sessions
                .iter()
                .map(|(dir, exts, contains)| SessionDir {
                    dir: moved_home(dir, |key| std::env::var(key).ok()),
                    exts: exts.iter().map(|s| s.to_string()).collect(),
                    contains: contains.map(str::to_string),
                })
                .collect(),
            usage: b.usage,
            reserve_percent: None,
            daily_requests: None,
            path: None,
        })
        .collect();
    for (name, over) in &cfg.agents {
        match out.iter_mut().find(|a| &a.name == name) {
            Some(agent) => apply(agent, over),
            None => {
                let mut agent = Agent {
                    name: name.clone(),
                    command: Vec::new(),
                    limit_patterns: Vec::new(),
                    sessions: Vec::new(),
                    usage: UsageKind::None,
                    reserve_percent: None,
                    daily_requests: None,
                    path: None,
                };
                apply(&mut agent, over);
                if !agent.command.is_empty() {
                    out.push(agent);
                }
            }
        }
    }
    for agent in &mut out {
        agent.path = agent.command.first().and_then(|bin| command_path(bin));
    }
    out
}

/// Where the first word of an agent's command is. `~/` is expanded first, as it is everywhere
/// else in the config, so a custom agent at `~/bin/my-agent` is found (#103).
fn command_path(bin: &str) -> Option<PathBuf> {
    if bin.starts_with("~/") {
        let path = util::expand(bin);
        return (path.is_file() && util::is_executable(&path)).then_some(path);
    }
    if Path::new(bin).components().count() > 1 {
        return command_path_in(bin, &std::env::current_dir().ok()?);
    }
    util::which(bin)
}

/// A path with a folder in it, like `./bin/my-agent`, is looked up from `base` and returned
/// absolute: the run starts in the task folder, so a relative path would name another file there.
fn command_path_in(bin: &str, base: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(base.join(bin)).ok()?;
    (path.is_file() && util::is_executable(&path)).then_some(path)
}

fn apply(agent: &mut Agent, over: &AgentOverride) {
    // `command = []` names nothing to run: a built-in agent keeps its own command.
    if let Some(cmd) = over.command.as_ref().filter(|cmd| !cmd.is_empty()) {
        agent.command = cmd.clone();
    }
    if let Some(p) = &over.limit_patterns {
        // An empty pattern matches any reply, so it would count every run as a usage limit.
        agent
            .limit_patterns
            .extend(p.iter().filter(|pat| !pat.trim().is_empty()).cloned());
    }
    // `sessions = []` names no folders: a built-in agent keeps its own, a custom one has none.
    if let Some(dirs) = over.sessions.as_ref().filter(|dirs| !dirs.is_empty()) {
        agent.sessions = dirs
            .iter()
            .map(|d| SessionDir {
                dir: d.clone(),
                exts: vec!["jsonl".into(), "json".into(), "zst".into()],
                contains: None,
            })
            .collect();
    }
    if let Some(reserve) = over.reserve_percent {
        agent.reserve_percent = (reserve > 0.0).then_some(reserve);
    }
    if let Some(limit) = over.daily_requests {
        agent.daily_requests = (limit > 0).then_some(limit);
    }
}

/// How the agents that can be held back from writing files, running commands and the web run
/// when they pick the night's work. The picker only reads the ranked ideas and replies with a
/// JSON list, and some of those ideas are the text of GitHub issues anyone can write. An agent
/// not listed here picks with its own `command`.
const PICKERS: &[(&str, &[&str])] = &[
    (
        "claude",
        &[
            "claude",
            "-p",
            "{prompt}",
            "--permission-mode",
            "default",
            "--strict-mcp-config",
            "--disallowedTools",
            "Bash",
            "Edit",
            "Write",
            "NotebookEdit",
            "WebFetch",
            "WebSearch",
        ],
    ),
    (
        "codex",
        &[
            "codex",
            "exec",
            "--sandbox",
            "read-only",
            "--skip-git-repo-check",
            "{prompt}",
        ],
    ),
    (
        "gemini",
        &["gemini", "--approval-mode", "default", "{prompt}"],
    ),
    ("qwen", &["qwen", "{prompt}"]),
];

impl Agent {
    /// The agent as it runs to pick work: a built-in agent that runs its own command picks with
    /// the restricted one in `PICKERS`. A command from the config is used as it is, since only
    /// its owner knows what it allows.
    pub fn picking(&self) -> Agent {
        let mut agent = self.clone();
        let own = BUILTINS
            .iter()
            .find(|b| b.name == self.name)
            .is_some_and(|b| {
                b.command
                    .iter()
                    .copied()
                    .eq(self.command.iter().map(String::as_str))
            });
        if own && let Some((_, cmd)) = PICKERS.iter().find(|(name, _)| *name == self.name) {
            agent.command = cmd.iter().map(|s| s.to_string()).collect();
        }
        agent
    }

    pub fn argv(&self, prompt: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .command
            .iter()
            .map(|part| part.replace("{prompt}", prompt))
            .collect();
        if !self.command.iter().any(|p| p.contains("{prompt}")) {
            out.push(prompt.to_string());
        }
        if let Some(path) = &self.path
            && !out.is_empty()
        {
            out.splice(0..1, util::launcher(path));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_command_path_is_made_absolute() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("bin")).unwrap();
        std::fs::write(tmp.path().join("bin/x"), "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(tmp.path().join("bin/plain"), "").unwrap();
            assert!(command_path_in("./bin/plain", tmp.path()).is_none());
            std::fs::set_permissions(
                tmp.path().join("bin/x"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let found = command_path_in("./bin/x", tmp.path()).unwrap();
        assert!(found.is_absolute());
        assert_eq!(found, tmp.path().join("bin/x"));
        assert!(command_path_in("./bin/none", tmp.path()).is_none());
    }

    #[test]
    fn empty_limit_patterns_are_left_out() {
        // An empty pattern matches every reply, so it would make every run look like a
        // usage limit (#326).
        let cfg: Config = toml::from_str(
            "[agents.mine]\ncommand = [\"/bin/echo\"]\nlimit_patterns = [\"\", \"  \", \"out of juice\"]\n",
        )
        .unwrap();
        let agents = all(&cfg);
        let mine = agents.iter().find(|a| a.name == "mine").unwrap();
        assert_eq!(mine.limit_patterns, ["out of juice"]);
    }

    #[test]
    fn an_empty_command_keeps_a_builtin_agents_own() {
        let cfg: Config = toml::from_str(
            "[agents.codex]\ncommand = []\nsessions = []\nreserve_percent = 20\n[agents.mine]\ncommand = []\nsessions = []\n",
        )
        .unwrap();
        let agents = all(&cfg);
        let codex = agents.iter().find(|a| a.name == "codex").unwrap();
        assert_eq!(codex.command.first().map(String::as_str), Some("codex"));
        // `sessions = []` names no folders: a built-in agent keeps its own too.
        assert_eq!(codex.sessions.len(), 1);
        assert_eq!(codex.sessions[0].dir, "~/.codex/sessions");
        assert_eq!(codex.reserve_percent, Some(20.0));
        // A custom agent with nothing to run is still left out.
        assert!(agents.iter().all(|a| a.name != "mine"));
    }

    #[test]
    fn builtins_and_overrides() {
        let cfg: Config = toml::from_str(
            r#"
[agents.gemini]
enabled = false
[agents.codex]
command = ["codex", "exec", "{prompt}"]
reserve_percent = 20
[agents.local]
command = ["/bin/echo"]
"#,
        )
        .unwrap();
        let agents = all(&cfg);
        assert!(agents.iter().all(|a| a.name != "gemini"));
        let codex = agents.iter().find(|a| a.name == "codex").unwrap();
        assert_eq!(codex.command, ["codex", "exec", "{prompt}"]);
        assert_eq!(codex.reserve_percent, Some(20.0));
        let local = agents.iter().find(|a| a.name == "local").unwrap();
        assert_eq!(local.argv("hi").last().unwrap(), "hi");
        let agy = agents.iter().find(|a| a.name == "agy").unwrap();
        assert_eq!(agy.usage, UsageKind::Agy);
        let argv = agy.argv("hi");
        assert!(argv.contains(&"-p".to_string()));
        assert!(argv.contains(&"hi".to_string()));
        assert!(argv.contains(&"--mode".to_string()));
        assert!(argv.contains(&"accept-edits".to_string()));
        assert!(argv.contains(&"--sandbox".to_string()));
        assert!(!argv.contains(&"--dangerously-skip-permissions".to_string()));
        let copilot = agents.iter().find(|a| a.name == "copilot").unwrap();
        let argv = copilot.argv("hi");
        for denied in ["shell(gh)", "shell(npm publish)", "shell(cargo publish)"] {
            assert!(
                argv.windows(2).any(|pair| pair == ["--deny-tool", denied]),
                "copilot argv must deny {denied}: {argv:?}"
            );
        }
        let mut grok = agents.iter().find(|a| a.name == "grok").unwrap().clone();
        grok.path = None;
        let prompt = "two words\nnext line";
        assert_eq!(grok.argv(prompt), ["grok", "-p", prompt]);
    }

    #[test]
    fn the_picker_runs_without_tools_that_write_or_run_commands() {
        let agents = all(&Config::default());
        let argv = |name: &str| {
            let mut agent = agents.iter().find(|a| a.name == name).unwrap().picking();
            agent.path = None;
            agent.argv("pick")
        };
        let claude = argv("claude");
        assert_eq!(&claude[..3], ["claude", "-p", "pick"]);
        assert!(!claude.contains(&"--allowedTools".to_string()));
        assert!(!claude.contains(&"acceptEdits".to_string()));
        // No MCP server from the user's own config, whose tools the deny list does not name.
        assert!(claude.contains(&"--strict-mcp-config".to_string()));
        let denied = claude
            .iter()
            .position(|a| a == "--disallowedTools")
            .unwrap();
        for tool in ["Bash", "Edit", "Write", "WebFetch", "WebSearch"] {
            assert!(claude[denied..].contains(&tool.to_string()), "{tool}");
        }
        let codex = argv("codex");
        assert!(codex.windows(2).any(|w| w == ["--sandbox", "read-only"]));
        assert!(!codex.iter().any(|a| a.contains("network_access")));
        assert!(!argv("gemini").contains(&"yolo".to_string()));
        assert!(!argv("qwen").contains(&"--yolo".to_string()));
        // An agent with no restricted mode picks with its own command.
        let grok = agents.iter().find(|a| a.name == "grok").unwrap();
        assert_eq!(grok.picking().command, grok.command);
    }

    #[test]
    fn a_command_from_the_config_also_picks() {
        let cfg: Config =
            toml::from_str("[agents.claude]\ncommand = [\"my-claude\", \"{prompt}\"]\n").unwrap();
        let agents = all(&cfg);
        let claude = agents.iter().find(|a| a.name == "claude").unwrap();
        assert_eq!(claude.picking().command, ["my-claude", "{prompt}"]);
    }

    #[test]
    fn agy_gemini_and_qwen_limit_patterns_ignore_ordinary_quota_mentions() {
        let agents = all(&Config::default());
        for name in ["agy", "gemini", "qwen"] {
            let agent = agents.iter().find(|a| a.name == name).unwrap();
            let matcher = crate::limits::Matcher::new(&agent.limit_patterns);
            assert!(
                !matcher.hit(
                    "Implemented quota accounting. All tests pass.",
                    crate::limits::ExitStatus::Ok,
                    45,
                ),
                "{name}"
            );
            assert!(
                !matcher.hit(
                    "Added a per-user quota check to the upload form. Tests pass.",
                    crate::limits::ExitStatus::Ok,
                    60,
                ),
                "{name}"
            );
            assert!(
                !matcher.hit(
                    "Added a quota limit to the upload form. Tests pass.",
                    crate::limits::ExitStatus::Ok,
                    52,
                ),
                "{name}"
            );
            assert!(
                !matcher.hit(
                    "Uploads now stop after a 5-hour limit of inactivity. Tests pass.",
                    crate::limits::ExitStatus::Ok,
                    "Uploads now stop after a 5-hour limit of inactivity. Tests pass.".len() as u64,
                ),
                "{name}"
            );
            assert!(
                matcher.hit("Quota limit reached", crate::limits::ExitStatus::Failed, 19),
                "{name}"
            );
            assert!(
                matcher.hit(
                    "5-hour limit reached",
                    crate::limits::ExitStatus::Failed,
                    20
                ),
                "{name}"
            );
            assert!(
                matcher.hit(
                    "Quota exceeded for model",
                    crate::limits::ExitStatus::Failed,
                    24,
                ),
                "{name}"
            );
            assert!(
                matcher.hit("Out of quota", crate::limits::ExitStatus::Failed, 12),
                "{name}"
            );
            assert!(
                matcher.hit(
                    "Error: insufficient quota for this request",
                    crate::limits::ExitStatus::Failed,
                    40,
                ),
                "{name}"
            );
            if name != "qwen" {
                assert!(
                    matcher.hit(
                        r#"{"error": {"code": 429, "status": "RESOURCE_EXHAUSTED"}}"#,
                        crate::limits::ExitStatus::Failed,
                        58,
                    ),
                    "{name}"
                );
            }
            assert!(
                matcher.hit(
                    "5-hour limit reached",
                    crate::limits::ExitStatus::Failed,
                    20,
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn session_folders_follow_claude_config_dir_and_codex_home() {
        let env = |key: &str| match key {
            "CLAUDE_CONFIG_DIR" => Some("/work/claude-config/".to_string()),
            "CODEX_HOME" => Some("/work/codex".to_string()),
            "XDG_DATA_HOME" => Some("/data".to_string()),
            _ => None,
        };
        assert_eq!(
            moved_home("~/.claude/projects", env),
            "/work/claude-config/projects"
        );
        assert_eq!(moved_home("~/.codex/sessions", env), "/work/codex/sessions");
        assert_eq!(
            moved_home("~/.local/share/goose/sessions", env),
            "/data/goose/sessions"
        );
        // Other agents, and a name that only starts the same, stay where they were.
        assert_eq!(moved_home("~/.gemini/tmp", env), "~/.gemini/tmp");
        assert_eq!(moved_home("~/.codexes/x", env), "~/.codexes/x");
        assert_eq!(moved_home("~/.local/sharex/x", env), "~/.local/sharex/x");
        // Unset or empty, the usual folders.
        assert_eq!(
            moved_home("~/.claude/projects", |_| None),
            "~/.claude/projects"
        );
        assert_eq!(
            moved_home("~/.codex/sessions", |_| Some(" ".into())),
            "~/.codex/sessions"
        );
        assert_eq!(
            moved_home("~/.local/share/goose/sessions", |_| None),
            "~/.local/share/goose/sessions"
        );
        assert_eq!(
            moved_home("~/.local/share/goose/sessions", |_| Some("".into())),
            "~/.local/share/goose/sessions"
        );
    }
}
