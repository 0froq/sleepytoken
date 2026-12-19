use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::util;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub wake: Option<String>,
    pub out: Option<String>,
    pub days: Option<u32>,
    pub max_tasks: Option<usize>,
    pub first_pick: Option<usize>,
    pub picker: Option<String>,
    pub run_minutes: Option<u64>,
    pub retry_minutes: Option<u64>,
    pub save_at_percent: Option<f64>,
    pub notify_url: Option<String>,
    pub sources: Sources,
    pub agents: BTreeMap<String, AgentOverride>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sources {
    pub only: Option<Vec<String>>,
    pub skip: Vec<String>,
    pub markdown: Vec<String>,
    pub org: Vec<String>,
    pub repos: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentOverride {
    pub enabled: Option<bool>,
    pub command: Option<Vec<String>>,
    pub limit_patterns: Option<Vec<String>>,
    pub sessions: Option<Vec<String>>,
    pub reserve_percent: Option<f64>,
    pub daily_requests: Option<u64>,
    /// Another account of a built-in agent: the entry runs that agent's own command, limit
    /// patterns and usage reading. Needs `config_dir`.
    pub like: Option<String>,
    /// The folder of that account, like `~/.claude-work`: it is set as `CLAUDE_CONFIG_DIR`
    /// (or `CODEX_HOME` for codex), and sessions and limits are read from it.
    pub config_dir: Option<String>,
}

impl Config {
    /// Every `[agents.<name>] reserve_percent` must be a percent, like `--reserve`. Above 100
    /// the agent is always held back for the morning, so it never runs at night.
    pub fn check_reserves(&self) -> Result<()> {
        // save_at_percent is a percent too: above 100 every agent that reports its budget
        // is stopped at once.
        if let Some(p) = self.save_at_percent
            && !(0.0..=100.0).contains(&p)
        {
            anyhow::bail!("save_at_percent must be between 0 and 100 (got {p})");
        }
        for (name, over) in &self.agents {
            if let Some(r) = over.reserve_percent
                && !(0.0..=100.0).contains(&r)
            {
                anyhow::bail!(
                    "[agents.{name}] reserve_percent must be between 0 and 100 (got {r})"
                );
            }
        }
        Ok(())
    }

    /// Every `like` and `config_dir` must name an account sleepytoken can run: a built-in agent
    /// with a home variable, a folder of its own, and no `command` that would drop the built-in
    /// safety list.
    pub fn check_agents(&self) -> Result<()> {
        if let Some((name, msg)) = crate::agents::account_problems(self, |k| std::env::var(k).ok())
            .into_iter()
            .next()
        {
            anyhow::bail!("[agents.{name}] {msg}");
        }
        Ok(())
    }

    pub fn load(explicit: Option<&Path>) -> Result<Config> {
        let path = match explicit {
            Some(p) => p.to_path_buf(),
            None => util::state_dir().join("config.toml"),
        };
        if !path.exists() {
            if explicit.is_some() {
                anyhow::bail!("no config at {}", path.display());
            }
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn out_dir(&self) -> PathBuf {
        util::expand(self.out.as_deref().unwrap_or("~/sleepytoken"))
    }

    pub fn days(&self) -> u32 {
        self.days.unwrap_or(21)
    }

    /// `days = 0` reads nothing: no session, note or TODO comment is that new, so the night
    /// would find no ideas without saying why.
    pub fn check_days(&self) -> Result<()> {
        if self.days == Some(0) {
            anyhow::bail!("days in config must be at least 1");
        }
        Ok(())
    }

    /// `first_pick = 0` picks no task before the night starts, so with nothing pinned the night
    /// would end at once with "nothing to work on", though it just found ideas.
    pub fn check_first_pick(&self) -> Result<()> {
        if self.first_pick == Some(0) {
            anyhow::bail!("first_pick in config must be at least 1");
        }
        Ok(())
    }

    /// `out = ""` names no folder: the nights would be written in whatever folder sleepytoken
    /// was started from, and every session would count as one of sleepytoken's own and be
    /// skipped, since every path starts with the empty one.
    pub fn check_out(&self) -> Result<()> {
        if self.out.as_deref().is_some_and(|o| o.trim().is_empty()) {
            anyhow::bail!("out in config must name a folder, like \"~/sleepytoken\"");
        }
        Ok(())
    }

    /// `retry_minutes = 0` would ask a limited agent again at once, all night. A value the clock
    /// cannot add to now (even a year on) would panic in the night when it waits that long.
    pub fn check_retry_minutes(&self) -> Result<()> {
        let Some(m) = self.retry_minutes else {
            return Ok(());
        };
        if m == 0 {
            anyhow::bail!("retry_minutes in config must be at least 1");
        }
        let fits = i64::try_from(m)
            .ok()
            .and_then(chrono::Duration::try_minutes)
            .and_then(|d| {
                chrono::Local::now()
                    .checked_add_signed(chrono::Duration::days(366))?
                    .checked_add_signed(d)
            });
        if fits.is_none() {
            anyhow::bail!("retry_minutes in config is too large");
        }
        Ok(())
    }

    pub fn source_on(&self, name: &str) -> bool {
        if self.sources.skip.iter().any(|s| s == name) {
            return false;
        }
        match &self.sources.only {
            Some(only) => only.iter().any(|s| s == name),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn agent_reserves_must_be_percents() {
        for (value, ok) in [
            ("0", true),
            ("20", true),
            ("100", true),
            ("101", false),
            ("-1", false),
            ("nan", false),
        ] {
            let cfg: Config =
                toml::from_str(&format!("[agents.codex]\nreserve_percent = {value}\n")).unwrap();
            assert_eq!(cfg.check_reserves().is_ok(), ok, "{value}");
        }
        for (value, ok) in [("0.5", true), ("100", true), ("150", false), ("-1", false)] {
            let cfg: Config = toml::from_str(&format!("save_at_percent = {value}\n")).unwrap();
            assert_eq!(
                cfg.check_reserves().is_ok(),
                ok,
                "save_at_percent = {value}"
            );
        }
        let cfg: Config = toml::from_str("[agents.codex]\nreserve_percent = 101\n").unwrap();
        assert_eq!(
            cfg.check_reserves().unwrap_err().to_string(),
            "[agents.codex] reserve_percent must be between 0 and 100 (got 101)"
        );
    }
    use super::*;

    #[test]
    fn parses_full_config() {
        let cfg: Config = toml::from_str(
            r#"
wake = "07:30"
max_tasks = 4
notify_url = "https://ntfy.sh/my-sleepytoken"
[sources]
only = ["markdown"]
markdown = ["~/notes"]
[agents.claude]
enabled = false
[agents.mine]
command = ["my-agent", "--prompt", "{prompt}"]
limit_patterns = ["out of juice"]
reserve_percent = 20
"#,
        )
        .unwrap();
        assert_eq!(cfg.wake.as_deref(), Some("07:30"));
        assert_eq!(
            cfg.notify_url.as_deref(),
            Some("https://ntfy.sh/my-sleepytoken")
        );
        assert!(cfg.source_on("markdown"));
        assert!(!cfg.source_on("claude"));
        assert_eq!(cfg.agents["claude"].enabled, Some(false));
        assert_eq!(cfg.agents["mine"].command.as_ref().unwrap()[0], "my-agent");
        assert_eq!(cfg.agents["mine"].reserve_percent, Some(20.0));
    }
}
