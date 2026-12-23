//! User-provided stop conditions: a command that prints whether an agent should stop.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use serde::Deserialize;

use crate::config::StopCondition;
use crate::util;

/// How long a stop command may take before sleepytoken treats it as failed and stops the agent.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Most stdout bytes kept from a stop command. A larger reply is rejected as a failed check.
const MAX_STDOUT: usize = 64 * 1024;
/// Most stderr bytes kept for a failure diagnostic. The rest is drained and dropped.
const MAX_STDERR: usize = 16 * 1024;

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
    /// The command failed, or printed something other than the JSON reply: stop the agent
    /// safely and say why.
    Failed(String),
    /// The command did not finish within the timeout it was given.
    TimedOut(String),
}

enum RunError {
    Failed(String),
    TimedOut(String),
    Cancelled,
}

impl RunError {
    #[cfg(test)]
    fn message(self) -> String {
        match self {
            RunError::Failed(msg) | RunError::TimedOut(msg) => msg,
            RunError::Cancelled => "cancelled".into(),
        }
    }
}

pub fn check_with_timeout(stop: &Stop, timeout: Duration) -> Check {
    check_result(run_bounded(&stop.command, timeout, None))
}

/// Like [`check_with_timeout`], but stops the command when `cancel` is set.
pub fn check_with_cancel(stop: &Stop, timeout: Duration, cancel: &AtomicBool) -> Check {
    check_result(run_bounded(&stop.command, timeout, Some(cancel)))
}

fn check_result(result: Result<String, RunError>) -> Check {
    let out = match result {
        Ok(out) => out,
        Err(RunError::TimedOut(err)) => return Check::TimedOut(err),
        Err(RunError::Failed(err)) => return Check::Failed(err),
        Err(RunError::Cancelled) => return Check::Continue { recheck_at: None },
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
    let text = text.trim();
    if !text.starts_with('{') {
        return Err("invalid JSON: expected a top-level object".into());
    }
    let reply: Reply = serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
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

#[cfg(windows)]
type ChildTree = Option<crate::runner::job::Job>;
#[cfg(not(windows))]
type ChildTree = ();

#[cfg(windows)]
fn kill_tree(_child: &mut Child, job: &ChildTree) {
    if let Some(job) = job {
        job.terminate();
    }
}

#[cfg(not(windows))]
fn kill_tree(child: &mut Child, _job: &ChildTree) {
    #[cfg(unix)]
    {
        let group = child.id() as libc::pid_t;
        // SAFETY: kill(2) with a negative pid only signals that process group.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
}

fn cleanup(child: &mut Child, job: &ChildTree) {
    kill_tree(child, job);
    let _ = child.kill();
    let _ = child.wait();
}

fn drain_head(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    let mut overflow = false;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = limit.saturating_sub(bytes.len());
                let take = room.min(n);
                bytes.extend_from_slice(&buf[..take]);
                if take < n {
                    overflow = true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (bytes, overflow)
}

/// Keep the last `limit` bytes of stderr, so the final diagnostic line survives a verbose helper.
fn drain_tail(mut reader: impl Read, limit: usize) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > limit {
                    let excess = tail.len() - limit;
                    tail.drain(..excess);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    tail
}

fn timeout_error(timeout: Duration) -> String {
    let waited = if timeout.as_secs() > 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    };
    format!("timed out after {waited}")
}

#[cfg(test)]
#[cfg(test)]
fn run_with_timeout(argv: &[String], timeout: Duration) -> Result<String, String> {
    run_bounded(argv, timeout, None).map_err(RunError::message)
}

fn run_bounded(
    argv: &[String],
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<String, RunError> {
    let cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::SeqCst));
    let Some((program, args)) = argv.split_first() else {
        return Err(RunError::Failed("the command is empty".into()));
    };
    if cancelled() {
        return Err(RunError::Cancelled);
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::runner::job::CREATE_SUSPENDED);
    }
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|err| RunError::Failed(format!("could not start {program}: {err}")))?;
    #[cfg(windows)]
    let job = crate::runner::job::Job::holding(&child);
    #[cfg(not(windows))]
    let job: ChildTree = ();
    #[cfg(windows)]
    if !crate::runner::job::resume(&child) {
        cleanup(&mut child, &job);
        return Err(RunError::Failed(format!(
            "could not start {program}: it would not resume"
        )));
    }
    let (tx_out, rx_out) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let _ = tx_out.send(drain_head(out, MAX_STDOUT));
        });
    } else {
        let _ = tx_out.send((Vec::new(), false));
    }
    let (tx_err, rx_err) = mpsc::channel();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            let _ = tx_err.send(drain_tail(err, MAX_STDERR));
        });
    } else {
        let _ = tx_err.send(Vec::new());
    }
    let mut status = None;
    let mut stdout_bytes = None;
    let mut stderr_bytes = None;
    loop {
        if cancelled() {
            kill_tree(&mut child, &job);
            let _ = child.kill();
            let _ = std::thread::spawn(move || child.wait());
            return Err(RunError::Cancelled);
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(done)) => status = Some(done),
                Ok(None) => {}
                Err(err) => {
                    cleanup(&mut child, &job);
                    return Err(RunError::Failed(format!(
                        "waiting for {program} failed: {err}"
                    )));
                }
            }
        }
        if stdout_bytes.is_none()
            && let Ok(bytes) = rx_out.try_recv()
        {
            stdout_bytes = Some(bytes);
        }
        if stderr_bytes.is_none()
            && let Ok(bytes) = rx_err.try_recv()
        {
            stderr_bytes = Some(bytes);
        }
        if status.is_some() && stdout_bytes.is_some() && stderr_bytes.is_some() {
            break;
        }
        if started.elapsed() >= timeout {
            kill_tree(&mut child, &job);
            let _ = child.kill();
            let _ = std::thread::spawn(move || child.wait());
            return Err(RunError::TimedOut(timeout_error(timeout)));
        }
        let left = timeout.saturating_sub(started.elapsed());
        let pause = if left < Duration::from_millis(10) {
            left
        } else {
            Duration::from_millis(10)
        };
        std::thread::sleep(pause);
    }
    cleanup(&mut child, &job);
    let Some(status) = status else {
        return Err(RunError::Failed(
            "the command exited without a status".into(),
        ));
    };
    let (stdout_bytes, stdout_overflow) = stdout_bytes.unwrap_or_default();
    let stderr_bytes = stderr_bytes.unwrap_or_default();
    if stdout_overflow {
        return Err(RunError::Failed(format!(
            "reply exceeded {MAX_STDOUT} bytes"
        )));
    }
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    if !status.success() {
        let how = match status.code() {
            Some(code) => format!("exit {code}"),
            None => "exited after a signal".into(),
        };
        let detail = last_line(&stderr).or_else(|| last_line(&stdout));
        return Err(RunError::Failed(match detail {
            Some(line) => format!("{how}: {}", util::cut(line, 160)),
            None => how,
        }));
    }
    if std::str::from_utf8(&stdout_bytes).is_err() {
        return Err(RunError::Failed("the reply is not valid UTF-8".into()));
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
        assert_eq!(
            recheck.unwrap().naive_utc(),
            DateTime::parse_from_rfc3339("2026-12-24T09:30:00+08:00")
                .unwrap()
                .naive_utc()
        );
        assert!(parse_reply("[false, null]").is_err());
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
        assert_eq!(
            check_with_timeout(&failed, TIMEOUT),
            Check::Failed("exit 3: boom".into())
        );

        let missing = Stop {
            name: "go".into(),
            command: vec!["/no/such/sleepytoken-stop".into()],
        };
        assert!(matches!(
            check_with_timeout(&missing, TIMEOUT),
            Check::Failed(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_command_times_out() {
        let argv = ["sh".to_string(), "-c".to_string(), "sleep 5".to_string()];
        assert_eq!(
            run_with_timeout(&argv, Duration::from_millis(150)),
            Err("timed out after 150ms".into())
        );
        let slow = Stop {
            name: "go".into(),
            command: argv.to_vec(),
        };
        assert_eq!(
            check_with_timeout(&slow, Duration::from_millis(150)),
            Check::TimedOut("timed out after 150ms".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn invalid_utf8_in_an_unused_field_is_rejected() {
        let script = "printf '{\"stop\": false, \"note\": \"\\377\"}\\n'".to_string();
        let stop = Stop {
            name: "go".into(),
            command: vec!["sh".into(), "-c".into(), script],
        };
        assert_eq!(
            check_with_timeout(&stop, Duration::from_secs(5)),
            Check::Failed("the reply is not valid UTF-8".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn verbose_stderr_keeps_the_final_failure_line() {
        let argv = [
            "sh".to_string(),
            "-c".to_string(),
            "yes progress | head -c 30000 >&2; echo >&2; echo final failure >&2; exit 3"
                .to_string(),
        ];
        let err = run_with_timeout(&argv, Duration::from_secs(5)).unwrap_err();
        assert_eq!(err, "exit 3: final failure");
    }

    #[cfg(unix)]
    #[test]
    fn an_oversized_reply_is_rejected() {
        let script = format!(
            "yes x | head -c {}; printf '{{\"stop\": false}}\\n'",
            MAX_STDOUT + 1024
        );
        let argv = ["sh".to_string(), "-c".to_string(), script];
        let err = run_with_timeout(&argv, Duration::from_secs(5)).unwrap_err();
        assert!(err.contains("exceeded"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn output_larger_than_a_pipe_does_not_block_the_command() {
        let argv = [
            "sh".to_string(),
            "-c".to_string(),
            "yes x | head -c 200000 >&2; printf '{\"stop\": false}\\n'".to_string(),
        ];
        assert_eq!(
            run_with_timeout(&argv, Duration::from_secs(5))
                .unwrap()
                .trim(),
            r#"{"stop": false}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_stdout_still_hits_the_deadline() {
        let argv = [
            "sh".to_string(),
            "-c".to_string(),
            "sleep 5 & printf '{\"stop\": false}\\n'".to_string(),
        ];
        let started = Instant::now();
        assert_eq!(
            run_with_timeout(&argv, Duration::from_millis(200)),
            Err("timed out after 200ms".into())
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    fn running(pid: &str) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        !stat.trim().is_empty() && !stat.trim().starts_with('Z')
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_command_takes_its_helper_with_it() {
        let tmp = tempfile::tempdir().unwrap();
        let pidfile = tmp.path().join("helper.pid");
        let script = format!("sleep 5 & echo $! > '{}'; wait", pidfile.display());
        let argv = ["sh".to_string(), "-c".to_string(), script];
        assert_eq!(
            run_with_timeout(&argv, Duration::from_millis(200)),
            Err("timed out after 200ms".into())
        );
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        let pid = pid.trim();
        let mut gone = false;
        for _ in 0..40 {
            if !running(pid) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !gone {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", pid])
                .status();
        }
        assert!(gone, "the helper (pid {pid}) is still running");
    }
}
