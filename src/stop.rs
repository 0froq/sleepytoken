//! User-provided stop conditions: a command that prints whether an agent should stop.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use serde::Deserialize;

use crate::config::StopCondition;
use crate::util;

/// How long a stop command may take before sleepytoken treats it as failed and stops the agent.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// A named stop condition, with `~` expanded in its arguments.
#[derive(Debug, Clone)]
pub struct Stop {
    pub name: String,
    pub command: Vec<String>,
}

impl Stop {
    pub fn resolve(name: &str, condition: &StopCondition) -> Stop {
        Stop {
            name: name.to_string(),
            command: condition.command.iter().map(|part| expand(part)).collect(),
        }
    }
}

fn expand(part: &str) -> String {
    if part == "~" || part.starts_with("~/") {
        util::expand(part).to_string_lossy().into_owned()
    } else {
        part.to_string()
    }
}

/// What one stop-condition check asked sleepytoken to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Continue {
        recheck_at: Option<DateTime<Local>>,
    },
    Stop {
        recheck_at: Option<DateTime<Local>>,
    },
    /// The command failed, timed out, or printed something other than the JSON reply: stop the
    /// agent safely and say why.
    Failed(String),
}

pub fn check(stop: &Stop) -> Check {
    let out = match run(&stop.command) {
        Ok(out) => out,
        Err(err) => return Check::Failed(err),
    };
    match parse_reply(&out) {
        Ok((false, recheck_at)) => Check::Continue { recheck_at },
        Ok((true, recheck_at)) => Check::Stop { recheck_at },
        Err(err) => Check::Failed(err),
    }
}

#[derive(Deserialize)]
struct Reply {
    stop: bool,
    #[serde(default)]
    recheck_at: Option<String>,
}

fn parse_reply(text: &str) -> Result<(bool, Option<DateTime<Local>>), String> {
    let reply: Reply =
        serde_json::from_str(text.trim()).map_err(|err| format!("invalid JSON: {err}"))?;
    let recheck_at = match reply.recheck_at {
        Some(raw) => {
            let at = DateTime::parse_from_rfc3339(raw.trim())
                .map_err(|err| format!("recheck_at {raw:?} is not RFC3339: {err}"))?;
            Some(at.with_timezone(&Local))
        }
        None => None,
    };
    Ok((reply.stop, recheck_at))
}

fn run(argv: &[String]) -> Result<String, String> {
    run_with_timeout(argv, TIMEOUT)
}

fn run_with_timeout(argv: &[String], timeout: Duration) -> Result<String, String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("the command is empty".into());
    };
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not start {program}: {err}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let waited = if timeout.as_secs() > 0 {
                    format!("{}s", timeout.as_secs())
                } else {
                    format!("{}ms", timeout.as_millis())
                };
                return Err(format!("timed out after {waited}"));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("waiting for {program} failed: {err}"));
            }
        }
    };
    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        let mut bytes = Vec::new();
        let _ = out.read_to_end(&mut bytes);
        stdout = String::from_utf8_lossy(&bytes).into_owned();
    }
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let mut bytes = Vec::new();
        let _ = err.read_to_end(&mut bytes);
        stderr = String::from_utf8_lossy(&bytes).into_owned();
    }
    if !status.success() {
        let how = match status.code() {
            Some(code) => format!("exit {code}"),
            None => "exited after a signal".into(),
        };
        let detail = last_line(&stderr).or_else(|| last_line(&stdout));
        return Err(match detail {
            Some(line) => format!("{how}: {}", util::cut(line, 160)),
            None => how,
        });
    }
    // Keep stdout as printed by the command: `parse_reply` trims it.
    Ok(stdout)
}

fn last_line(text: &str) -> Option<&str> {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_reply_and_its_optional_recheck_time() {
        assert_eq!(parse_reply("{\"stop\": false}").unwrap(), (false, None));
        let (stop, recheck) =
            parse_reply("{\"stop\": true, \"recheck_at\": \"2026-12-24T09:30:00+08:00\"}").unwrap();
        assert!(stop);
        assert_eq!(recheck.unwrap().to_rfc3339(), "2026-12-24T09:30:00+08:00");
        assert!(parse_reply("{\"stop\": true, \"recheck_at\": \"tomorrow\"}").is_err());
        assert!(
            parse_reply("not json")
                .unwrap_err()
                .contains("invalid JSON")
        );
        assert!(parse_reply("{}").is_err());
        assert!(parse_reply("{\"stop\": \"yes\"}").is_err());
    }

    #[test]
    fn tilde_is_expanded_in_every_argument() {
        let stop = Stop::resolve(
            "go",
            &StopCondition {
                command: vec![
                    "python3".into(),
                    "~/.sleepytoken/stop.py".into(),
                    "--state=~/state".into(),
                    "plain".into(),
                ],
            },
        );
        assert_eq!(stop.command[0], "python3");
        assert_eq!(
            stop.command[1],
            util::expand("~/.sleepytoken/stop.py")
                .to_string_lossy()
                .into_owned()
        );
        assert_eq!(stop.command[2], "--state=~/state");
        assert_eq!(stop.command[3], "plain");
    }

    #[cfg(unix)]
    #[test]
    fn check_reports_a_failed_command_and_its_output() {
        let failed = Stop {
            name: "go".into(),
            command: vec!["sh".into(), "-c".into(), "echo boom >&2; exit 3".into()],
        };
        assert_eq!(check(&failed), Check::Failed("exit 3: boom".into()));

        let missing = Stop {
            name: "go".into(),
            command: vec!["/no/such/sleepytoken-stop".into()],
        };
        assert!(matches!(check(&missing), Check::Failed(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_command_times_out() {
        let argv = ["sh".to_string(), "-c".to_string(), "sleep 5".to_string()];
        assert_eq!(
            run_with_timeout(&argv, Duration::from_millis(150)),
            Err("timed out after 150ms".into())
        );
    }
}
