use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{DateTime, Local};

use crate::agents::{self, Agent, UsageKind};
use crate::awake::Awake;
use crate::config::Config;
use crate::events::Log;
use crate::ideas::{self, Candidate};
use crate::limits::Matcher;
use crate::prompts;
use crate::report;
use crate::runner::{self, Outcome, TickAction};
use crate::schedule::{self, Schedule};
use crate::sources;
use crate::stop;
use crate::tasks::{self, Phase, Status, Task};
use crate::ui::{self, safe_println};
use crate::usage::{self, Usage};
use crate::util;

pub struct Options {
    pub prompt: Option<String>,
    pub schedule: Schedule,
    pub only_agents: Option<Vec<String>>,
    pub reserve_override: Option<f64>,
    pub dry_run: bool,
    pub out: PathBuf,
    pub max_tasks: usize,
    pub first_pick: usize,
    pub picker: Option<String>,
    pub save_at: f64,
}

pub struct AgentState {
    pub agent: Agent,
    pub usage: Usage,
    pub blocked_until: Option<DateTime<Local>>,
    pub stop_until: Option<DateTime<Local>>,
    pub stop_next_check: Option<DateTime<Local>>,
    pub stop_note: Option<String>,
    pub runs: u32,
    pub limits: u32,
    pub failures_in_row: u32,
    pub retired: bool,
    pub worked: chrono::Duration,
}

impl AgentState {
    pub(crate) fn record_run(&mut self, elapsed: chrono::Duration) {
        self.runs += 1;
        self.worked += elapsed;
    }
}

struct Shared {
    tasks: Vec<Task>,
    agents: Vec<AgentState>,
    candidates: Vec<Candidate>,
    done_titles: Vec<String>,
    refilling: bool,
    no_more_ideas: bool,
    start: DateTime<Local>,
}

fn refresh_report(shared: &Mutex<Shared>, night: &Path) {
    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
    save(night, &s.tasks);
    tasks::remember_tasks(&s.tasks);
    if let Err(err) = report::write(night, &s.tasks, &s.agents, s.start, Local::now()) {
        ui::fail(&format!("failed to write report: {err}"));
    }
}

const PREFERENCE: &[&str] = &[
    "claude", "codex", "agy", "gemini", "cursor", "copilot", "grok",
];

pub use crate::usage::usage_line;

fn night_dir(out: &Path, date: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(out)?;
    let mut dir = out.join(date);
    let mut n = 2;
    loop {
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                dir = out.join(format!("{date}-{n}"));
                n += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

fn sleep_until(when: DateTime<Local>) {
    while Local::now() < when && !runner::stopped() {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn supports_reserve(agent: &Agent) -> bool {
    matches!(agent.usage, UsageKind::Codex | UsageKind::Agy)
        || (agent.usage == UsageKind::Gemini && agent.daily_requests.is_some())
}

fn reserve_hit(agent: &Agent, usage: &Usage) -> Option<(f64, f64)> {
    let reserve = agent.reserve_percent.filter(|r| *r > 0.0)?;
    let left = usage.left_percent.or(usage.weekly_left_percent)?;
    (left <= reserve).then_some((left, reserve))
}

/// When a stop command asks to look again after a stop, the time only holds if it is still future
/// at the moment the reply is read and before wake. The decision is made then so cleanup after a
/// mid-run stop cannot turn a requested recheck into retirement.
fn stop_wait_at(
    recheck_at: Option<DateTime<Local>>,
    checked: DateTime<Local>,
    wake: DateTime<Local>,
) -> Option<DateTime<Local>> {
    recheck_at.filter(|at| *at > checked && *at < wake)
}

/// How long a stop check may run before its caller's deadline. The command timeout and the
/// remaining run time both cap it, so a slow helper cannot hold an agent past wake or its run cap.
fn stop_budget(deadline: DateTime<Local>) -> Option<Duration> {
    let remaining = deadline.signed_duration_since(Local::now()).to_std().ok()?;
    Some(remaining.min(stop::TIMEOUT))
}

/// Check a stop command within the caller's deadline. If the run budget runs out before the
/// command's own timeout, leave deadline handling to the runner instead of treating the helper
/// as failed and retiring the agent.
fn check_stop_before(stop: &stop::Stop, deadline: DateTime<Local>) -> stop::Check {
    let Some(timeout) = stop_budget(deadline) else {
        return stop::Check::Continue { recheck_at: None };
    };
    match stop::check_with_timeout(stop, timeout) {
        stop::Check::TimedOut(_) if timeout < stop::TIMEOUT => {
            stop::Check::Continue { recheck_at: None }
        }
        stop::Check::TimedOut(err) => stop::Check::Failed(err),
        other => other,
    }
}

fn apply_stop_result(
    name: &str,
    shared: &Mutex<Shared>,
    i: usize,
    wake: DateTime<Local>,
    result: stop::Check,
    checked: DateTime<Local>,
) -> TickAction {
    match result {
        stop::Check::Continue { recheck_at } => {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            s.agents[i].stop_next_check = recheck_at.filter(|at| *at > checked);
            TickAction::Continue
        }
        stop::Check::Stop { recheck_at } => TickAction::StopCondition {
            name: name.to_string(),
            recheck_at,
            wait_until: stop_wait_at(recheck_at, checked, wake),
            error: None,
        },
        stop::Check::Failed(err) | stop::Check::TimedOut(err) => TickAction::StopCondition {
            name: name.to_string(),
            recheck_at: None,
            wait_until: None,
            error: Some(err),
        },
    }
}

/// Record a check that finished while a task or picker was ending. The task or picker keeps its
/// normal outcome; only the agent's stop state and the failure log change here.
#[allow(clippy::too_many_arguments)]
fn record_stop_result(
    st: &mut AgentState,
    name: &str,
    result: stop::Check,
    checked: DateTime<Local>,
    wake: DateTime<Local>,
    log: &Log,
    me: &str,
    task: &str,
) {
    match result {
        stop::Check::Continue { recheck_at } => {
            st.stop_next_check = recheck_at.filter(|at| *at > checked);
        }
        stop::Check::Stop { recheck_at } => {
            let wait = stop_wait_at(recheck_at, checked, wake);
            if let Some(at) = wait {
                st.stop_until = Some(at);
                st.stop_next_check = None;
                st.stop_note = Some(format!(
                    "stop condition \"{name}\" asked to stop, rechecks at {}",
                    clock(at, checked)
                ));
                log.emit(
                    "idle",
                    me,
                    task,
                    &format!(
                        "stop condition \"{name}\" asked to stop · recheck at {}",
                        clock(at, checked)
                    ),
                );
            } else {
                st.retired = true;
                st.stop_until = None;
                st.stop_next_check = None;
                st.stop_note = Some(format!("stopped by stop condition \"{name}\""));
                log.emit(
                    "idle",
                    me,
                    task,
                    &format!("stop condition \"{name}\" asked to stop"),
                );
            }
        }
        stop::Check::Failed(err) | stop::Check::TimedOut(err) => {
            st.retired = true;
            st.stop_until = None;
            st.stop_next_check = None;
            st.stop_note = Some(format!("stopped: stop condition \"{name}\" failed"));
            log.emit(
                "fail",
                me,
                task,
                &format!("stop condition \"{name}\" failed: {err}"),
            );
        }
    }
}

/// A stop command running off the runner callback, so spawn and cleanup latency cannot hold a
/// task or picker past its deadline.
struct PendingStop {
    rx: mpsc::Receiver<(stop::Check, DateTime<Local>)>,
    flag: Arc<AtomicBool>,
}

impl PendingStop {
    fn start(stop: &stop::Stop, timeout: Duration) -> PendingStop {
        let stop = stop.clone();
        let flag = Arc::new(AtomicBool::new(false));
        let thread_flag = flag.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = stop::check_with_cancel(&stop, timeout, &thread_flag);
            let result = match result {
                stop::Check::TimedOut(_) if timeout < stop::TIMEOUT => {
                    stop::Check::Continue { recheck_at: None }
                }
                other => other,
            };
            let checked = Local::now();
            let _ = tx.send((result, checked));
        });
        PendingStop { rx, flag }
    }

    fn poll(&self) -> Option<(stop::Check, DateTime<Local>)> {
        self.rx.try_recv().ok()
    }

    fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }
}

/// Take a result that finished before teardown, or cancel a check still in progress.
fn finish_pending_stop(
    pending: &mut Option<PendingStop>,
) -> Option<(stop::Check, DateTime<Local>)> {
    let active = pending.take()?;
    if let Some(result) = active.poll() {
        return Some(result);
    }
    active.cancel();
    active.poll()
}

pub use crate::tasks::{queue_path, take_queue};

/// What runs before any idea, and the pins that wait for the next night: the prompt, then each
/// pinned task, up to `max_tasks` in all. A pin equal to the prompt is the same task, so it is
/// listed once (the real run skips it the same way).
fn runs_first(
    prompt: Option<&str>,
    pins: &[String],
    max_tasks: usize,
) -> (Vec<String>, Vec<String>) {
    let prompt = prompt.map(str::trim);
    let mut first: Vec<String> = prompt.map(str::to_string).into_iter().collect();
    let mut wait = Vec::new();
    for pin in pins.iter().filter(|p| Some(p.as_str()) != prompt) {
        if first.len() < max_tasks {
            first.push(pin.clone());
        } else {
            wait.push(pin.clone());
        }
    }
    (first, wait)
}

/// The line that says how many pins wait for the next night.
fn wait_line(wait: usize, max_tasks: usize) -> String {
    format!(
        "{} for the next night (max {})",
        report::count(wait, "pinned task waits", "pinned tasks wait"),
        report::count(max_tasks, "task", "tasks")
    )
}

/// Why a picker run gave no list, in words for the night's log: not `Failed("...")`.
fn pick_failure(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Failed(msg) => msg.clone(),
        Outcome::Timeout(at) => format!("still running at {}, stopped it", at.format("%H:%M")),
        Outcome::Reserved => "it reached its morning budget reserve".into(),
        Outcome::StopCondition { name, error, .. } => match error {
            Some(_) => format!("its stop condition \"{name}\" failed"),
            None => format!("its stop condition \"{name}\" asked to stop"),
        },
        Outcome::Limit(_) => "it hit its usage limit".into(),
        Outcome::Ok => "it gave no list".into(),
    }
}

/// The night's mining line: the source names go in brackets only when there are some, so a night
/// with nothing reads `read 0 sources · 0 snippets → 0 ideas`, not `read 0 sources () · ...`.
fn mining_line(source_names: &[String], snippets: usize, ideas: usize) -> String {
    let names = if source_names.is_empty() {
        String::new()
    } else {
        format!(" ({})", source_names.join(", "))
    };
    format!(
        "read {}{} · {} → {}",
        report::count(source_names.len(), "source", "sources"),
        names,
        report::count(snippets, "snippet", "snippets"),
        report::count(ideas, "idea", "ideas")
    )
}

/// When a limit lifts, for the night's log: a clock time on the same day, and with its day
/// otherwise, so a weekly window that resets on Wednesday reads `Wed 09:00`, not `09:00`.
fn clock(at: DateTime<Local>, now: DateTime<Local>) -> String {
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%a %H:%M").to_string()
    }
}

pub fn run(cfg: &Config, opts: Options) -> Result<()> {
    if opts.max_tasks == 0 {
        bail!("max_tasks must be at least 1");
    }
    let every = agents::all(cfg);
    // A mistyped --agents name is reported now, not after --at has waited all evening.
    if let Some(only) = &opts.only_agents {
        // `agents::all` leaves out an agent with `enabled = false`, so a name that
        // the config knows but turned off needs its own message (#231).
        let mut disabled: Vec<String> = Vec::new();
        let mut unknown: Vec<String> = Vec::new();
        for name in only {
            if every.iter().any(|a| a.name == *name) {
                continue;
            }
            if cfg.agents.get(name).and_then(|o| o.enabled) == Some(false) {
                disabled.push(format!(
                    "'{name}' is disabled in the config (enabled = false)"
                ));
            } else {
                unknown.push(format!("'{name}'"));
            }
        }
        if !disabled.is_empty() {
            bail!("{} in --agents", disabled.join(", "));
        }
        if !unknown.is_empty() {
            bail!(
                "unknown agent {} in --agents (known: {})",
                unknown.join(", "),
                every
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    let mut awake: Option<Awake> = None;
    let now = Local::now();
    let sched = &opts.schedule;
    if sched.wake <= sched.start_at.unwrap_or(now) {
        bail!("the wake time has already passed");
    }
    let mut runnable: Vec<Agent> = every.iter().filter(|a| a.path.is_some()).cloned().collect();
    if let Some(only) = &opts.only_agents {
        runnable.retain(|a| only.contains(&a.name));
    }
    if runnable.is_empty() {
        if let Some(only) = &opts.only_agents {
            // Name the first word of each command, not just the agent: a custom
            // agent is often a path like `~/bin/my-agent`, which is not looked
            // up on PATH at all, so "on PATH (looked for mine)" says neither
            // what is missing nor what to fix (#331).
            let missing = every
                .iter()
                .filter(|a| only.contains(&a.name))
                .map(|a| {
                    format!(
                        "{}: {} not found",
                        a.name,
                        a.command.first().map_or("", String::as_str)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            bail!("no agent in --agents is installed ({missing})");
        }
        bail!(
            "no coding agent found on PATH (looked for {})",
            every
                .iter()
                .map(|a| {
                    // Name the command where it differs from the agent, so
                    // `cursor` reads `cursor (cursor-agent)` (#507).
                    match a.command.first().map(String::as_str) {
                        Some(program) if program != a.name => format!("{} ({program})", a.name),
                        _ => a.name.clone(),
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let Some(start_at) = sched.start_at
        && start_at > now
    {
        if opts.dry_run {
            ui::step(&format!(
                "dry run: would wait until {} before starting (until {})",
                start_at.format("%a %H:%M"),
                sched.wake.format("%a %H:%M")
            ));
        } else {
            let _ = ctrlc::set_handler(runner::request_stop);
            awake = Some(Awake::new());
            ui::step(&format!(
                "waiting until {} to start (keeping awake · Ctrl-C cancels)",
                start_at.format("%a %H:%M")
            ));
            sleep_until(start_at);
            if runner::stopped() {
                ui::step("cancelled before start");
                return Ok(());
            }
        }
    }
    let start = Local::now();
    if sched.wake <= start {
        bail!("the wake time has already passed");
    }
    let date = start.format("%Y-%m-%d").to_string();
    let (night, log) = if opts.dry_run {
        (None, Log::default())
    } else {
        let dir = night_dir(&opts.out, &date)?;
        let log = Log::open(&dir.join("events.jsonl"));
        (Some(dir), log)
    };
    let shown_reserve = opts
        .reserve_override
        .filter(|_| runnable.iter().any(supports_reserve));
    let summary_sched = sched.summary_line(start, opts.max_tasks, shown_reserve);
    let message = match &night {
        Some(dir) => format!(
            "{summary_sched} · results in {} · Ctrl-C stops and still writes the report",
            util::tilde(dir)
        ),
        None => format!("dry run · {summary_sched}"),
    };
    log.emit("start", "", "", &message);

    let mut states: Vec<AgentState> = Vec::with_capacity(runnable.len());
    for mut agent in runnable {
        if let Some(r) = opts.reserve_override
            && supports_reserve(&agent)
        {
            agent.reserve_percent = (r > 0.0).then_some(r);
        }
        let usage = usage::read(&agent);
        let reserved = reserve_hit(&agent, &usage).is_some();
        let mut state = AgentState {
            blocked_until: usage.blocked_until.filter(|u| *u > start),
            agent,
            usage,
            stop_until: None,
            stop_next_check: None,
            stop_note: None,
            runs: 0,
            limits: 0,
            failures_in_row: 0,
            retired: reserved,
            worked: chrono::Duration::zero(),
        };
        let mut stop_event = None;
        if !opts.dry_run
            && !reserved
            && let Some(condition) = state.agent.stop.clone()
        {
            match check_stop_before(&condition, sched.wake) {
                stop::Check::Continue { recheck_at } => {
                    let checked = Local::now();
                    state.stop_next_check = recheck_at.filter(|at| *at > checked);
                }
                stop::Check::Stop { recheck_at } => {
                    let checked = Local::now();
                    let wait = stop_wait_at(recheck_at, checked, sched.wake);
                    if let Some(at) = wait {
                        state.stop_until = Some(at);
                        state.stop_note = Some(format!(
                            "stop condition \"{}\" asked to stop, rechecks at {}",
                            condition.name,
                            clock(at, checked)
                        ));
                        stop_event = Some((
                            "idle",
                            format!(
                                "stop condition \"{}\" asked to stop · recheck at {}",
                                condition.name,
                                clock(at, checked)
                            ),
                        ));
                    } else {
                        state.retired = true;
                        state.stop_note =
                            Some(format!("stopped by stop condition \"{}\"", condition.name));
                        let msg = match recheck_at.filter(|at| *at >= sched.wake) {
                            Some(at) => format!(
                                "stop condition \"{}\" asked to stop · next check {} is after your wake time",
                                condition.name,
                                clock(at, checked)
                            ),
                            None => format!("stop condition \"{}\" asked to stop", condition.name),
                        };
                        stop_event = Some(("idle", msg));
                    }
                }
                stop::Check::Failed(err) | stop::Check::TimedOut(err) => {
                    state.retired = true;
                    state.stop_note = Some(format!(
                        "stopped: stop condition \"{}\" failed",
                        condition.name
                    ));
                    stop_event = Some((
                        "fail",
                        format!("stop condition \"{}\" failed: {err}", condition.name),
                    ));
                }
            }
        }
        log.emit(
            "agent",
            &state.agent.name,
            "",
            &usage_line(&state.agent, &state.usage),
        );
        if let Some((left, reserve)) = reserve_hit(&state.agent, &state.usage) {
            log.emit(
                "idle",
                &state.agent.name,
                "",
                &format!(
                    "at {left:.0}% left (reserve {}%), keeping the rest for morning",
                    util::set_percent(reserve)
                ),
            );
        }
        if let Some((kind, msg)) = stop_event {
            log.emit(kind, &state.agent.name, "", &msg);
        }
        states.push(state);
    }
    let _awake = awake.unwrap_or_else(Awake::new);

    let (items, reports) = sources::collect(cfg, &every);
    let snippets = items.len();
    let history = tasks::load_history();
    let done_texts: Vec<String> = history
        .iter()
        .flat_map(|h| {
            let mut v = vec![h.title.clone()];
            if !h.brief.is_empty() {
                v.push(h.brief.clone());
            }
            v
        })
        .collect();
    let done_titles: Vec<String> = history
        .iter()
        .rev()
        .take(25)
        .map(|h| h.title.clone())
        .collect();
    let candidates = ideas::rank(items, 60, &done_texts);
    let source_names: Vec<String> = reports
        .iter()
        .filter(|r| r.items > 0)
        .map(|r| r.name.clone())
        .collect();
    log.emit(
        "mined",
        "",
        "",
        &mining_line(&source_names, snippets, candidates.len()),
    );

    let Some(night) = night else {
        let pins = tasks::queue_items(&std::fs::read_to_string(queue_path()).unwrap_or_default());
        let (first, wait) = runs_first(opts.prompt.as_deref(), &pins, opts.max_tasks);
        if !first.is_empty() {
            safe_println!();
            safe_println!("{}", ui::bold("Runs first (your prompt and pins):"));
            for text in &first {
                safe_println!("  {} {}", ui::moon("▸"), util::cut(text, 90));
            }
            if !wait.is_empty() {
                safe_println!("  {}", ui::dim(&wait_line(wait.len(), opts.max_tasks)));
            }
        }
        safe_println!();
        if candidates.is_empty() {
            safe_println!(
                "{}",
                ui::dim("No ideas found (dry run, no agent was started).")
            );
        } else {
            safe_println!(
                "{}",
                ui::bold("Top ideas tonight (dry run, no agent was started):")
            );
            for c in candidates.iter().take(10) {
                safe_println!(
                    "  {} {} {}",
                    ui::moon(&format!("{:>2}.", c.id)),
                    util::cut(&c.text, 90),
                    ui::dim(&format!("· {} ×{}", c.sources.join(", "), c.mentions))
                );
            }
        }
        return Ok(());
    };

    // Install the handler before the picker, the first agent of the night,
    // starts. With --at it is already installed and this call does nothing.
    let _ = ctrlc::set_handler(runner::request_stop);

    let mut task_list: Vec<Task> = Vec::new();
    if let Some(prompt) = &opts.prompt {
        let t = tasks::pinned(
            prompt,
            "You asked for this before going to sleep.",
            &night,
            &task_list,
        );
        task_list.push(t);
    }
    // Take the pins that fit under max_tasks off the queue; the rest stay in
    // it for the next night. Remember every pin taken, including one that
    // matches the prompt, so a stop before any work starts can put it back.
    let (queued, wait) =
        take_queue(|pins| runs_first(opts.prompt.as_deref(), pins, opts.max_tasks).1);
    // The waiting pins are the last non-prompt ones (runs_first fills the
    // slots in order), so drop them by position: a pin queued twice keeps
    // the copy that fits.
    let prompt = opts.prompt.as_deref().map(str::trim);
    let mut to_drop = wait.len();
    let mut pins: Vec<String> = Vec::new();
    for pin in queued.iter().rev() {
        if to_drop > 0 && Some(pin.as_str()) != prompt {
            to_drop -= 1;
        } else {
            pins.push(pin.clone());
        }
    }
    pins.reverse();
    for pin in &pins {
        if opts.prompt.as_deref().map(str::trim) == Some(pin.as_str()) {
            continue;
        }
        let t = tasks::pinned(
            pin,
            "You pinned this with `sleepytoken pin`.",
            &night,
            &task_list,
        );
        task_list.push(t);
    }
    if !wait.is_empty() {
        log.emit("note", "", "", &wait_line(wait.len(), opts.max_tasks));
    }

    let want = opts
        .first_pick
        .min(opts.max_tasks)
        .saturating_sub(task_list.len());
    if want > 0 && !candidates.is_empty() {
        let order = picker_order(&states, opts.picker.as_deref());
        let mut picked = false;
        for i in order {
            if runner::stopped() || Local::now() >= sched.wake {
                break;
            }
            if states[i].blocked_until.is_some()
                || states[i].stop_until.is_some()
                || states[i].retired
            {
                continue;
            }
            log.emit(
                "note",
                "",
                "",
                &format!(
                    "{} is reading the ideas and choosing tonight's work",
                    states[i].agent.name
                ),
            );
            // The opening pick skips the periodic stop check, matching the built-in reserve
            // cadence. Refill picks below check it while they run.
            let input = PickInput {
                candidates: &candidates,
                count: want,
                taken: &task_list,
                done: &done_titles,
            };
            match pick(&states[i].agent, input, &night, sched.wake, &mut || {
                TickAction::Continue
            }) {
                Ok(picks) => {
                    states[i].runs += 1;
                    for p in &picks {
                        let t = tasks::from_pick(p, &candidates, &night, &task_list);
                        task_list.push(t);
                    }
                    picked = !picks.is_empty();
                    break;
                }
                Err(Outcome::Limit(reset)) => {
                    let until = reset.filter(|r| *r > Local::now()).unwrap_or_else(|| {
                        Local::now() + chrono::Duration::minutes(sched.retry_minutes as i64)
                    });
                    states[i].limits += 1;
                    states[i].blocked_until = Some(until);
                    log.emit(
                        "limit",
                        &states[i].agent.name,
                        "",
                        &format!("back at {}", clock(until, Local::now())),
                    );
                }
                Err(other) => {
                    log.emit(
                        "fail",
                        &states[i].agent.name,
                        "",
                        &format!("could not pick: {}", pick_failure(&other)),
                    );
                }
            }
        }
        if !picked && !runner::stopped() {
            log.emit(
                "note",
                "",
                "",
                "no agent could pick, so tonight runs the top ideas as ranked",
            );
            for c in candidates.iter().take(want) {
                let pick = tasks::Pick {
                    title: util::cut(&c.text, 60),
                    kind: Some(if c.repo.is_some() { "fix" } else { "build" }.into()),
                    repo: c.repo.as_ref().map(|r| r.display().to_string()),
                    why: Some(format!(
                        "Came up {}, last on {}.",
                        report::count(c.mentions, "time", "times"),
                        c.last_seen
                    )),
                    brief: Some(c.text.clone()),
                    candidates: vec![serde_json::Value::from(c.id)],
                };
                let t = tasks::from_pick(&pick, &candidates, &night, &task_list);
                task_list.push(t);
            }
        }
    }

    if runner::stopped() {
        // Stopped while choosing the work: nothing was prepared or started,
        // so put the pins back for the next night instead of losing them, in
        // their old order around the ones still waiting.
        let restored = tasks::restore_queue(&queued);
        let reported = report::write(&night, &[], &states, start, Local::now());
        let mut message = "you stopped the night before any work started".to_string();
        if let Err(err) = restored {
            log.emit("end", "", "", &message);
            // Keep the re-pin list visible even if the report failed too.
            let report_note = match &reported {
                Ok(_) => String::new(),
                Err(e) => format!("\ncould not write the night report either: {e}"),
            };
            bail!(
                "could not put the pinned tasks back in {}: {err}\npin them again: {}{report_note}",
                queue_path().display(),
                pins.join(" | ")
            );
        }
        reported?;
        if !pins.is_empty() {
            message.push_str(&format!(
                ", {} back in the queue",
                report::count(pins.len(), "pinned task is", "pinned tasks are")
            ));
        }
        log.emit("end", "", "", &message);
        return Ok(());
    }

    for t in &mut task_list {
        tasks::prepare(t, &date)?;
        let detail = if t.kind == "fix" {
            format!("· fix on branch {}", t.branch.as_deref().unwrap_or("?"))
        } else {
            format!("· {} · {}", t.kind, util::cut(&t.why, 90))
        };
        log.emit("picked", "", &t.slug, &detail);
    }
    if task_list.is_empty() {
        report::write(&night, &task_list, &states, start, Local::now())?;
        log.emit(
            "empty",
            "",
            "",
            "nothing to work on tonight. Pin something with `sleepytoken pin \"...\"`.",
        );
        return Ok(());
    }

    let shared = Mutex::new(Shared {
        tasks: task_list,
        agents: states,
        candidates,
        done_titles,
        refilling: false,
        no_more_ideas: false,
        start,
    });
    let count = shared.lock().map(|s| s.agents.len()).unwrap_or(0);
    std::thread::scope(|scope| {
        for i in 0..count {
            let shared = &shared;
            let log = &log;
            let opts = &opts;
            let night = night.as_path();
            let date = date.as_str();
            scope.spawn(move || worker(i, shared, log, opts, night, date));
        }
    });

    let shared = shared.into_inner().unwrap_or_else(|e| e.into_inner());
    save(&night, &shared.tasks);
    tasks::remember_tasks(&shared.tasks);
    let summary = report::write(&night, &shared.tasks, &shared.agents, start, Local::now())?;
    log.emit("end", "", "", &summary);
    report::notify(&summary, cfg.notify_url.as_deref());
    Ok(())
}

fn picker_order(states: &[AgentState], picker: Option<&str>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..states.len()).collect();
    order.sort_by_key(|&i| {
        let name = states[i].agent.name.as_str();
        let chosen = picker == Some(name);
        let left = states[i].usage.left_percent.unwrap_or(50.0);
        let pref = PREFERENCE
            .iter()
            .position(|p| *p == name)
            .unwrap_or(PREFERENCE.len());
        (!chosen, -(left as i64), pref)
    });
    order
}

struct PickInput<'a> {
    candidates: &'a [Candidate],
    count: usize,
    taken: &'a [Task],
    done: &'a [String],
}

fn pick(
    agent: &Agent,
    input: PickInput<'_>,
    night: &Path,
    wake: DateTime<Local>,
    tick: &mut dyn FnMut() -> TickAction,
) -> std::result::Result<Vec<tasks::Pick>, Outcome> {
    let PickInput {
        candidates,
        count,
        taken,
        done,
    } = input;
    let dir = night.join(".picker");
    std::fs::create_dir_all(&dir).map_err(|e| Outcome::Failed(e.to_string()))?;
    let titles: Vec<String> = taken.iter().map(|t| t.title.clone()).collect();
    let prompt = prompts::pick(candidates, count, &titles, done);
    let n = std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
    let log = dir.join(format!("{:02}-{}.log", n + 1, agent.name));
    let deadline = (Local::now() + chrono::Duration::minutes(20)).min(wake);
    let matcher = Matcher::new(&agent.limit_patterns);
    match runner::invoke(
        &agent.picking(),
        &matcher,
        &prompt,
        &dir,
        &log,
        deadline,
        tick,
    ) {
        Outcome::Ok => {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let picks = tasks::parse_picks(&text);
            if picks.is_empty() {
                Err(Outcome::Failed("the reply had no JSON list".into()))
            } else {
                let mut fresh: Vec<tasks::Pick> = Vec::new();
                for p in picks {
                    let dup = taken
                        .iter()
                        .any(|t| t.title.eq_ignore_ascii_case(&util::cut(&p.title, 80)))
                        || fresh.iter().any(|f| f.title.eq_ignore_ascii_case(&p.title));
                    if !dup {
                        fresh.push(p);
                    }
                }
                Ok(fresh.into_iter().take(count).collect())
            }
        }
        other => Err(other),
    }
}

fn save(night: &Path, tasks: &[Task]) {
    if let Ok(text) = serde_json::to_string_pretty(tasks)
        && let Err(err) = std::fs::write(night.join("tasks.json"), text)
    {
        ui::fail(&format!("failed to write tasks.json: {err}"));
    }
}

fn choose(tasks: &[Task], me: &str, ready_peers: &[&str]) -> Option<usize> {
    let open = |t: &&Task| {
        let should_yield = t.limited_by.iter().any(|a| a == me)
            && ready_peers
                .iter()
                .any(|peer| !t.limited_by.iter().any(|a| a == peer));
        t.status == Status::Pending && !should_yield
    };
    let mine = tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| open(t) && t.last_agent.as_deref() == Some(me))
        .map(|(i, _)| i)
        .next();
    mine.or_else(|| {
        tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| open(t))
            .min_by_key(|(_, t)| t.runs)
            .map(|(i, _)| i)
    })
}

fn worker(i: usize, shared: &Mutex<Shared>, log: &Log, opts: &Options, night: &Path, date: &str) {
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let (agent, matcher) = {
        let s = lock();
        let a = s.agents[i].agent.clone();
        let m = Matcher::new(&a.limit_patterns);
        (a, m)
    };
    let me = agent.name.as_str();
    let sched = &opts.schedule;
    loop {
        let now = Local::now();
        if now >= sched.wake || runner::stopped() {
            break;
        }
        let (blocked, stop_until, retired) = {
            let s = lock();
            (
                s.agents[i].blocked_until,
                s.agents[i].stop_until,
                s.agents[i].retired,
            )
        };
        if retired {
            break;
        }
        if let Some(until) = stop_until {
            if until > now {
                if until >= sched.wake {
                    let mut s = lock();
                    s.agents[i].stop_until = None;
                    s.agents[i].retired = true;
                    if let Some(stop) = &agent.stop {
                        s.agents[i].stop_note =
                            Some(format!("stopped by stop condition \"{}\"", stop.name));
                    }
                    drop(s);
                    if let Some(stop) = &agent.stop {
                        log.emit(
                            "idle",
                            me,
                            "",
                            &format!(
                                "stop condition \"{}\" asked to stop · next check {} is after your wake time",
                                stop.name,
                                clock(until, now)
                            ),
                        );
                    }
                    break;
                }
                sleep_until(until.min(sched.wake));
                continue;
            }
            let mut s = lock();
            s.agents[i].stop_until = None;
            s.agents[i].stop_note = None;
            drop(s);
            if let Some(stop) = &agent.stop {
                log.emit(
                    "note",
                    me,
                    "",
                    &format!("rechecking stop condition \"{}\"", stop.name),
                );
            }
            continue;
        }
        if agent.reserve_percent.is_some() && agent.usage != crate::agents::UsageKind::None {
            let current = usage::read(&agent);
            if let Some((left, reserve)) = reserve_hit(&agent, &current) {
                lock().agents[i].retired = true;
                log.emit(
                    "idle",
                    me,
                    "",
                    &format!(
                        "at {left:.0}% left (reserve {}%), keeping the rest for morning",
                        util::set_percent(reserve)
                    ),
                );
                break;
            }
        }
        if let Some(stop) = &agent.stop {
            let check_now = Local::now();
            let should_check = {
                let s = lock();
                s.agents[i].stop_next_check.is_none_or(|at| at <= check_now)
            };
            if should_check {
                match check_stop_before(stop, sched.wake) {
                    stop::Check::Continue { recheck_at } => {
                        let checked = Local::now();
                        let mut s = lock();
                        s.agents[i].stop_next_check = recheck_at.filter(|at| *at > checked);
                    }
                    stop::Check::Stop { recheck_at } => {
                        let checked = Local::now();
                        let wait = stop_wait_at(recheck_at, checked, sched.wake);
                        if let Some(at) = wait {
                            let mut s = lock();
                            s.agents[i].stop_until = Some(at);
                            s.agents[i].stop_next_check = None;
                            s.agents[i].stop_note = Some(format!(
                                "stop condition \"{}\" asked to stop, rechecks at {}",
                                stop.name,
                                clock(at, checked)
                            ));
                            drop(s);
                            log.emit(
                                "idle",
                                me,
                                "",
                                &format!(
                                    "stop condition \"{}\" asked to stop · recheck at {}",
                                    stop.name,
                                    clock(at, checked)
                                ),
                            );
                            continue;
                        }
                        let mut s = lock();
                        s.agents[i].retired = true;
                        s.agents[i].stop_note =
                            Some(format!("stopped by stop condition \"{}\"", stop.name));
                        drop(s);
                        let note = match recheck_at.filter(|at| *at >= sched.wake) {
                            Some(at) => format!(
                                "stop condition \"{}\" asked to stop · next check {} is after your wake time",
                                stop.name,
                                clock(at, checked)
                            ),
                            None => format!("stop condition \"{}\" asked to stop", stop.name),
                        };
                        log.emit("idle", me, "", &note);
                        break;
                    }
                    stop::Check::Failed(err) | stop::Check::TimedOut(err) => {
                        let mut s = lock();
                        s.agents[i].retired = true;
                        s.agents[i].stop_note =
                            Some(format!("stopped: stop condition \"{}\" failed", stop.name));
                        drop(s);
                        log.emit(
                            "fail",
                            me,
                            "",
                            &format!("stop condition \"{}\" failed: {err}", stop.name),
                        );
                        break;
                    }
                }
            }
        }
        if Local::now() >= sched.wake || runner::stopped() {
            break;
        }
        if let Some(until) = blocked {
            if until > now {
                if until >= sched.wake {
                    lock().agents[i].retired = true;
                    log.emit(
                        "idle",
                        me,
                        "",
                        &format!(
                            "resets at {}, after your wake time, so it is done for tonight",
                            clock(until, now)
                        ),
                    );
                    break;
                }
                sleep_until(until.min(sched.wake));
                continue;
            }
            lock().agents[i].blocked_until = None;
            log.emit("back", me, "", "window reset, back to work");
        }

        let picked = {
            let mut s = lock();
            let now = Local::now();
            let ready_peers: Vec<&str> = s
                .agents
                .iter()
                .enumerate()
                .filter(|(j, a)| {
                    *j != i
                        && !a.retired
                        && a.blocked_until.is_none_or(|u| u <= now)
                        && a.stop_until.is_none_or(|u| u <= now)
                })
                .map(|(_, a)| a.agent.name.as_str())
                .collect();
            match choose(&s.tasks, me, &ready_peers) {
                Some(idx) => {
                    s.tasks[idx].status = Status::Running;
                    Some((idx, s.tasks[idx].clone()))
                }
                None => None,
            }
        };
        let Some((idx, task)) = picked else {
            let refill = {
                let mut s = lock();
                let ok = !s.refilling
                    && !s.no_more_ideas
                    && s.tasks.len() < opts.max_tasks
                    && !s.candidates.is_empty();
                if ok {
                    s.refilling = true;
                }
                ok.then(|| (s.candidates.clone(), s.tasks.clone(), s.done_titles.clone()))
            };
            if let Some((candidates, taken, done_titles)) = refill {
                let want = (opts.max_tasks - taken.len()).min(2);
                log.emit(
                    "note",
                    me,
                    "",
                    &format!("{me} is choosing more work from your ideas"),
                );
                let mut pick_check = std::time::Instant::now();
                let pick_deadline = (Local::now() + chrono::Duration::minutes(20)).min(sched.wake);
                let mut pending: Option<PendingStop> = None;
                let mut pick_tick = || -> TickAction {
                    if let Some((result, checked)) = pending.as_ref().and_then(PendingStop::poll) {
                        pending = None;
                        return match &agent.stop {
                            Some(stop) => apply_stop_result(
                                &stop.name, shared, i, sched.wake, result, checked,
                            ),
                            None => TickAction::Continue,
                        };
                    }
                    if pending.is_some() {
                        return TickAction::Continue;
                    }
                    if pick_check.elapsed() < Duration::from_secs(60) {
                        return TickAction::Continue;
                    }
                    pick_check = std::time::Instant::now();
                    let Some(stop) = &agent.stop else {
                        return TickAction::Continue;
                    };
                    let now = Local::now();
                    let should_check = {
                        let s = lock();
                        s.agents[i].stop_next_check.is_none_or(|at| at <= now)
                    };
                    if !should_check {
                        return TickAction::Continue;
                    }
                    let Some(timeout) = stop_budget(pick_deadline) else {
                        return TickAction::Continue;
                    };
                    pending = Some(PendingStop::start(stop, timeout));
                    TickAction::Continue
                };
                let input = PickInput {
                    candidates: &candidates,
                    count: want,
                    taken: &taken,
                    done: &done_titles,
                };
                let result = pick(&agent, input, night, sched.wake, &mut pick_tick);
                let late_stop = finish_pending_stop(&mut pending);
                let mut s = lock();
                s.refilling = false;
                s.agents[i].runs += 1;
                if let Some((stop_result, checked)) = late_stop
                    && let Some(stop) = &agent.stop
                {
                    record_stop_result(
                        &mut s.agents[i],
                        &stop.name,
                        stop_result,
                        checked,
                        sched.wake,
                        log,
                        me,
                        "",
                    );
                }
                match result {
                    Ok(picks) => {
                        let mut added = 0;
                        for p in &picks {
                            let mut t = tasks::from_pick(p, &candidates, night, &s.tasks);
                            if s.tasks
                                .iter()
                                .any(|x| x.title.eq_ignore_ascii_case(&t.title))
                            {
                                continue;
                            }
                            if tasks::prepare(&mut t, date).is_ok() {
                                log.emit(
                                    "picked",
                                    "",
                                    &t.slug,
                                    &format!("· {} · {}", t.kind, util::cut(&t.why, 90)),
                                );
                                s.tasks.push(t);
                                added += 1;
                            }
                        }
                        if added == 0 {
                            s.no_more_ideas = true;
                        }
                    }
                    Err(Outcome::Limit(reset)) => {
                        let until = reset.filter(|r| *r > Local::now()).unwrap_or_else(|| {
                            Local::now() + chrono::Duration::minutes(sched.retry_minutes as i64)
                        });
                        s.agents[i].limits += 1;
                        s.agents[i].blocked_until = Some(until);
                        log.emit(
                            "limit",
                            me,
                            "",
                            &format!("back at {}", clock(until, Local::now())),
                        );
                    }
                    Err(Outcome::StopCondition {
                        name,
                        recheck_at,
                        wait_until,
                        error,
                    }) => {
                        s.agents[i].stop_next_check = None;
                        let now = Local::now();
                        if let Some(err) = error {
                            s.agents[i].retired = true;
                            s.agents[i].stop_until = None;
                            s.agents[i].stop_note =
                                Some(format!("stopped: stop condition \"{name}\" failed"));
                            log.emit(
                                "fail",
                                me,
                                "",
                                &format!("stop condition \"{name}\" failed: {err}"),
                            );
                        } else if let Some(at) = wait_until {
                            s.agents[i].stop_until = Some(at);
                            s.agents[i].stop_note = Some(format!(
                                "stop condition \"{name}\" asked to stop, rechecks at {}",
                                clock(at, now)
                            ));
                            let when = if at > now {
                                format!("recheck at {}", clock(at, now))
                            } else {
                                "recheck now".to_string()
                            };
                            log.emit(
                                "idle",
                                me,
                                "",
                                &format!("stop condition \"{name}\" asked to stop · {when}"),
                            );
                        } else {
                            s.agents[i].retired = true;
                            s.agents[i].stop_until = None;
                            s.agents[i].stop_note =
                                Some(format!("stopped by stop condition \"{name}\""));
                            let note = match recheck_at.filter(|at| *at >= sched.wake) {
                                Some(at) => format!(
                                    "stop condition \"{name}\" asked to stop · next check {} is after your wake time",
                                    clock(at, now)
                                ),
                                None => format!("stop condition \"{name}\" asked to stop"),
                            };
                            log.emit("idle", me, "", &note);
                        }
                    }
                    Err(_) => s.no_more_ideas = true,
                }
                continue;
            }
            let busy = {
                let mut s = lock();
                let other_active = s
                    .agents
                    .iter()
                    .enumerate()
                    .any(|(j, a)| j != i && !a.retired);
                let waiting_on_peers =
                    other_active && s.tasks.iter().any(|t| t.status == Status::Pending);
                let busy = s.refilling
                    || s.tasks.iter().any(|t| t.status == Status::Running)
                    || waiting_on_peers;
                if !busy {
                    s.agents[i].retired = true;
                }
                busy
            };
            if busy {
                sleep_until((Local::now() + chrono::Duration::seconds(5)).min(sched.wake));
                continue;
            }
            log.emit("idle", me, "", "nothing left to work on");
            break;
        };

        if let Some(prev) = task.last_agent.as_deref()
            && prev != me
        {
            log.emit("handoff", me, &task.slug, "");
        }
        let grilling = matches!(task.phase(), Phase::Grill);
        let in_subdir = task.branch.is_some();
        let (prompt, label) = match task.phase() {
            Phase::Grill => (prompts::grill(&task.kind, in_subdir), "grilling"),
            Phase::Build { continuing } => {
                let mode = if continuing {
                    prompts::BuildMode::Continuing
                } else {
                    prompts::BuildMode::Fresh
                };
                (prompts::build(&task.kind, mode, in_subdir), "building")
            }
        };
        let started = Local::now();
        let (deadline, capped_by_wake) = sched.run_deadline(started);
        let left_str = schedule::format_span(sched.remaining(started));
        let phase_detail = if capped_by_wake {
            format!("{label} · last {left_str} before wake")
        } else {
            format!("{label} · {left_str} left")
        };
        log.emit("phase", me, &task.slug, &phase_detail);
        let run_no = task.runs + 1;
        let log_path = task
            .dir
            .join(".sleepytoken")
            .join(format!("{run_no:02}-{me}-{label}.log"));
        let live_usage = matches!(
            agent.usage,
            crate::agents::UsageKind::Codex
                | crate::agents::UsageKind::Agy
                | crate::agents::UsageKind::Gemini
        );
        let mut last_save = std::time::Instant::now();
        let mut last_check = std::time::Instant::now();
        let mut low_saved = false;
        let mut stop_pending: Option<PendingStop> = None;
        let mut tick = || -> TickAction {
            let mut low_reason = None;
            let mut stop_action = None;
            if let Some((result, checked)) = stop_pending.as_ref().and_then(PendingStop::poll) {
                stop_pending = None;
                if let Some(stop) = &agent.stop {
                    let action =
                        apply_stop_result(&stop.name, shared, i, sched.wake, result, checked);
                    if let TickAction::StopCondition { name, error, .. } = &action {
                        low_saved = true;
                        low_reason = Some(match error {
                            Some(err) => format!("stop condition \"{name}\" failed: {err}"),
                            None => format!("stop condition \"{name}\" asked to stop"),
                        });
                        stop_action = Some(action);
                    }
                }
            }
            if last_check.elapsed() >= Duration::from_secs(60) {
                last_check = std::time::Instant::now();
                if live_usage {
                    let current = usage::read(&agent);
                    if let Some((left, reserve)) = reserve_hit(&agent, &current) {
                        low_saved = true;
                        low_reason = Some(format!(
                            "{left:.0}% left, reserve {}%",
                            util::set_percent(reserve)
                        ));
                        stop_action = Some(TickAction::Stop);
                    } else if !low_saved
                        && let Some(left) = current.min_left_percent()
                        && left <= opts.save_at
                    {
                        low_reason = Some(format!("{left:.0}% left"));
                    }
                }
                if stop_action.is_none()
                    && stop_pending.is_none()
                    && let Some(stop) = &agent.stop
                {
                    let now = Local::now();
                    let should_check = {
                        let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                        s.agents[i].stop_next_check.is_none_or(|at| at <= now)
                    };
                    if should_check && let Some(timeout) = stop_budget(deadline) {
                        stop_pending = Some(PendingStop::start(stop, timeout));
                    }
                }
            }
            let is_low = low_reason.is_some();
            let why = low_reason.or_else(|| {
                (last_save.elapsed() >= Duration::from_secs(15 * 60))
                    .then(|| "checkpoint".to_string())
            });
            if let Some(why) = why {
                let msg = format!("sleepytoken: {me} saved mid-run ({why})");
                let detail = match tasks::checkpoint(&task.dir, &msg) {
                    tasks::Checkpoint::Saved(stat) => format!("{why} · {stat}"),
                    tasks::Checkpoint::NothingNew => format!("{why} · nothing new"),
                    tasks::Checkpoint::Failed => {
                        return stop_action.unwrap_or(TickAction::Continue);
                    }
                };
                last_save = std::time::Instant::now();
                if is_low {
                    low_saved = true;
                }
                log.emit("saved", me, &task.slug, &detail);
                refresh_report(shared, night);
            }
            stop_action.unwrap_or(TickAction::Continue)
        };
        let outcome = runner::invoke(
            &agent, &matcher, &prompt, &task.dir, &log_path, deadline, &mut tick,
        );
        let late_stop = finish_pending_stop(&mut stop_pending);
        // `runner::invoke` has ended the agent and its tools, and no other worker can claim the
        // task until it goes back to Pending below, so a lock still here was left by a killed git.
        // Left in place, it would refuse the save after this run and every later one.
        tasks::clear_stale_index_lock(&task.dir);
        // Write NOTES.md and checkpoint git while this worker still owns the task (status == Running),
        // so another worker cannot claim the worktree before the handoff note and commit finish.
        let stop_reason = match &outcome {
            Outcome::Ok => None,
            Outcome::Limit(_) => Some("it hit its usage limit".to_string()),
            Outcome::Reserved => Some("it reached its morning budget reserve".to_string()),
            Outcome::StopCondition { name, error, .. } => Some(match error {
                Some(_) => format!("its stop condition \"{name}\" failed"),
                None => format!("stop condition \"{name}\" asked to stop"),
            }),
            Outcome::Timeout(at) if *at >= sched.wake => {
                Some("the night ended at your wake time".to_string())
            }
            Outcome::Timeout(_) if runner::stopped() => Some("you stopped the night".to_string()),
            Outcome::Timeout(_) => Some("its run took too long".to_string()),
            Outcome::Failed(_) => Some("it exited with an error".to_string()),
        };
        if let Some(why) = &stop_reason {
            let tail = util::read_tail(&log_path, 4096);
            let last = tail
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            tasks::note_stop(&task.dir, &task.state_dir(), me, why, &util::cut(last, 160));
        }
        let msg = format!(
            "sleepytoken: {me} run {run_no} ({label}){}",
            stop_reason
                .as_deref()
                .map(|w| format!(", stopped: {w}"))
                .unwrap_or_default()
        );
        if let tasks::Checkpoint::Saved(stat) = tasks::checkpoint(&task.dir, &msg) {
            log.emit("saved", me, &task.slug, &stat);
        }

        let mut s = lock();
        let st = &mut s.agents[i];
        st.record_run(Local::now() - started);
        let ended_externally = match &outcome {
            Outcome::Timeout(at) => *at >= sched.wake || runner::stopped(),
            _ => false,
        };
        let mut retire = false;
        match &outcome {
            Outcome::Limit(reset) => {
                st.limits += 1;
                st.failures_in_row = 0;
                let until = reset.filter(|r| *r > Local::now()).unwrap_or_else(|| {
                    Local::now() + chrono::Duration::minutes(sched.retry_minutes as i64)
                });
                st.blocked_until = Some(until);
                log.emit(
                    "limit",
                    me,
                    &task.slug,
                    &format!(
                        "back at {} · {} goes back in the queue",
                        clock(until, Local::now()),
                        task.slug
                    ),
                );
            }
            Outcome::Ok => st.failures_in_row = 0,
            Outcome::Reserved => {
                st.failures_in_row = 0;
                st.retired = true;
                log.emit(
                    "idle",
                    me,
                    &task.slug,
                    &format!(
                        "reached its {}% morning reserve · {} goes back in the queue",
                        util::set_percent(agent.reserve_percent.unwrap_or(0.0)),
                        task.slug
                    ),
                );
            }
            Outcome::StopCondition {
                name,
                recheck_at,
                wait_until,
                error,
            } => {
                st.failures_in_row = 0;
                st.stop_next_check = None;
                if let Some(err) = error {
                    st.retired = true;
                    st.stop_until = None;
                    st.stop_note = Some(format!("stopped: stop condition \"{name}\" failed"));
                    log.emit(
                        "fail",
                        me,
                        &task.slug,
                        &format!("stop condition \"{name}\" failed: {err}"),
                    );
                } else if let Some(at) = *wait_until {
                    let now = Local::now();
                    st.stop_until = Some(at);
                    st.stop_note = Some(format!(
                        "stop condition \"{name}\" asked to stop, rechecks at {}",
                        clock(at, now)
                    ));
                    let when = if at > now {
                        format!("recheck at {}", clock(at, now))
                    } else {
                        "recheck now".to_string()
                    };
                    log.emit(
                        "idle",
                        me,
                        &task.slug,
                        &format!(
                            "stop condition \"{name}\" asked to stop · {when} · {} goes back in the queue",
                            task.slug
                        ),
                    );
                } else {
                    let now = Local::now();
                    st.retired = true;
                    st.stop_until = None;
                    st.stop_note = Some(format!("stopped by stop condition \"{name}\""));
                    let note = match recheck_at.filter(|at| *at >= sched.wake) {
                        Some(at) => format!(
                            "stop condition \"{name}\" asked to stop · next check {} is after your wake time · {} goes back in the queue",
                            clock(at, now),
                            task.slug
                        ),
                        None => format!(
                            "stop condition \"{name}\" asked to stop · {} goes back in the queue",
                            task.slug
                        ),
                    };
                    log.emit("idle", me, &task.slug, &note);
                }
            }
            Outcome::Timeout(_) if ended_externally => {}
            Outcome::Failed(_) | Outcome::Timeout(_) => {
                st.failures_in_row += 1;
                retire = st.failures_in_row >= 3;
                st.retired = retire;
            }
        }
        if let Some((stop_result, checked)) = late_stop
            && let Some(stop) = &agent.stop
        {
            record_stop_result(
                st,
                &stop.name,
                stop_result,
                checked,
                sched.wake,
                log,
                me,
                &task.slug,
            );
        }
        let t = &mut s.tasks[idx];
        t.runs += 1;
        if matches!(outcome, Outcome::StopCondition { .. }) {
            t.stop_runs += 1;
        }
        t.last_agent = Some(me.to_owned());
        if !t.agents.iter().any(|a| a == me) {
            t.agents.push(me.to_owned());
        }
        t.status = Status::Pending;
        if matches!(outcome, Outcome::Limit(_)) {
            if !t.limited_by.iter().any(|a| a == me) {
                t.limited_by.push(me.to_owned());
            }
        } else {
            t.limited_by.clear();
        }
        match &outcome {
            Outcome::Ok if grilling => {
                if t.state_file("SPEC.md").is_file() {
                    log.emit("made", me, &t.slug, "SPEC.md");
                } else {
                    t.failures += 1;
                    log.emit("fail", me, &t.slug, "finished without writing SPEC.md");
                }
            }
            Outcome::Ok if t.finished() => {
                t.status = Status::Done;
                log.emit("done", me, &t.slug, "");
            }
            Outcome::Ok => log.emit("made", me, &t.slug, "progress saved"),
            Outcome::Failed(msg) => {
                t.failures += 1;
                log.emit("fail", me, &t.slug, msg);
            }
            Outcome::Timeout(_) if ended_externally => {}
            Outcome::Timeout(_) => {
                t.failures += 1;
                log.emit(
                    "fail",
                    me,
                    &t.slug,
                    &format!("still running after {} min, stopped it", sched.run_minutes),
                );
            }
            Outcome::Limit(_) | Outcome::Reserved | Outcome::StopCondition { .. } => {}
        }
        if t.status != Status::Done && (t.failures >= 3 || t.runs - t.stop_runs >= 12) {
            t.status = Status::Failed;
            t.note.push_str("\n(gave up after repeated failures)");
        }
        if retire {
            log.emit("retire", me, "", "stopped after 3 failures in a row");
        }
        drop(s);
        refresh_report(shared, night);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mining_line_leaves_out_brackets_when_no_source_gave_anything() {
        assert_eq!(
            mining_line(&[], 0, 0),
            "read 0 sources · 0 snippets → 0 ideas"
        );
    }

    #[test]
    fn the_mining_line_names_the_sources_that_gave_something() {
        let one = vec!["markdown notes".to_string()];
        assert_eq!(
            mining_line(&one, 1, 1),
            "read 1 source (markdown notes) · 1 snippet → 1 idea"
        );
        let two = vec!["markdown notes".to_string(), "TODO comments".to_string()];
        assert_eq!(
            mining_line(&two, 5, 3),
            "read 2 sources (markdown notes, TODO comments) · 5 snippets → 3 ideas"
        );
    }

    #[test]
    fn dry_run_lists_the_prompt_then_the_pins_once() {
        let pins = vec![
            "add a dark mode toggle".to_string(),
            "write a haiku".to_string(),
        ];
        assert_eq!(
            runs_first(Some(" add a dark mode toggle "), &pins, 6).0,
            ["add a dark mode toggle", "write a haiku"]
        );
        assert_eq!(runs_first(None, &pins, 6).0, pins);
        assert_eq!(
            runs_first(Some("fix it"), &pins[1..], 6).0,
            ["fix it", "write a haiku"]
        );
        assert!(runs_first(None, &[], 6).0.is_empty());
    }

    #[test]
    fn pins_past_max_tasks_wait_for_the_next_night() {
        let pins: Vec<String> = ["a haiku", "a limerick", "a sonnet"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            runs_first(None, &pins, 1),
            (vec!["a haiku".to_string()], pins[1..].to_vec())
        );
        // The prompt takes the only slot; a pin equal to it is neither run
        // twice nor kept waiting.
        assert_eq!(
            runs_first(Some("a sonnet"), &pins, 1),
            (vec!["a sonnet".to_string()], pins[..2].to_vec())
        );
    }

    #[test]
    fn a_limit_that_lifts_on_another_day_is_logged_with_its_day() {
        let now = Local::now();
        let later = now + chrono::Duration::days(3);
        assert_eq!(clock(later, now), later.format("%a %H:%M").to_string());
        assert_eq!(clock(now, now), now.format("%H:%M").to_string());
    }

    #[test]
    fn night_dir_reserves_a_fresh_folder_even_before_events_are_written() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("nights");
        let date = "2026-12-11";
        let first = night_dir(&out, date).unwrap();
        assert_eq!(first, out.join(date));
        let note = first.join("notes.txt");
        std::fs::write(&note, "keep me").unwrap();
        std::fs::create_dir(out.join("2026-12-11-2")).unwrap();

        let next = night_dir(&out, date).unwrap();
        assert_eq!(next, out.join("2026-12-11-3"));
        assert!(next.is_dir());
        assert_eq!(std::fs::read_to_string(note).unwrap(), "keep me");
    }

    fn task(slug: &str, status: Status, last: Option<&str>, runs: u32) -> Task {
        let mut t = tasks::pinned(slug, "", Path::new("/tmp"), &[]);
        t.status = status;
        t.last_agent = last.map(str::to_string);
        t.runs = runs;
        t
    }

    #[test]
    fn workers_keep_their_own_task_first() {
        let list = vec![
            task("a", Status::Pending, None, 0),
            task("b", Status::Pending, Some("codex"), 2),
            task("c", Status::Running, Some("claude"), 1),
        ];
        assert_eq!(choose(&list, "codex", &["claude"]), Some(1));
        assert_eq!(choose(&list, "claude", &["codex"]), Some(0));
        let mut limited = list.clone();
        limited[1].limited_by = vec!["codex".into()];
        assert_eq!(choose(&limited, "codex", &["claude"]), Some(0));
        assert_eq!(choose(&limited[1..], "codex", &["claude"]), None);
        assert_eq!(choose(&limited[1..], "codex", &[]), Some(0));
        // When every ready peer also hit a limit on this task, do not yield it forever.
        limited[1].limited_by = vec!["codex".into(), "claude".into()];
        assert_eq!(choose(&limited[1..], "codex", &["claude"]), Some(0));
        let none = vec![task("x", Status::Done, None, 1)];
        assert_eq!(choose(&none, "claude", &["codex"]), None);
    }

    #[test]
    fn reserve_hit_respects_threshold_and_ignores_missing_usage() {
        let mut agent = Agent {
            name: "codex".into(),
            command: vec![],
            limit_patterns: vec![],
            sessions: vec![],
            usage: crate::agents::UsageKind::Codex,
            reserve_percent: Some(20.0),
            daily_requests: None,
            stop: None,
            path: None,
            like: None,
            env: Vec::new(),
        };
        let high = Usage {
            left_percent: Some(45.0),
            ..Default::default()
        };
        let low = Usage {
            left_percent: Some(20.0),
            ..Default::default()
        };
        let weekly_low = Usage {
            weekly_left_percent: Some(10.0),
            ..Default::default()
        };
        let both = Usage {
            left_percent: Some(45.0),
            weekly_left_percent: Some(10.0),
            ..Default::default()
        };
        let unknown = Usage::default();
        assert_eq!(reserve_hit(&agent, &high), None);
        assert_eq!(reserve_hit(&agent, &low), Some((20.0, 20.0)));
        assert_eq!(reserve_hit(&agent, &weekly_low), Some((10.0, 20.0)));
        assert_eq!(reserve_hit(&agent, &both), None);
        assert_eq!(reserve_hit(&agent, &unknown), None);
        agent.reserve_percent = None;
        assert_eq!(reserve_hit(&agent, &low), None);
    }

    #[test]
    fn stop_budget_never_exceeds_the_deadline_or_command_timeout() {
        let now = Local::now();
        assert_eq!(
            stop_budget(now + chrono::Duration::minutes(5)),
            Some(stop::TIMEOUT)
        );
        let short = stop_budget(now + chrono::Duration::seconds(1)).unwrap();
        assert!(short <= Duration::from_secs(1));
        assert!(short > Duration::ZERO);
        assert!(stop_budget(now - chrono::Duration::seconds(1)).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_check_that_runs_out_of_run_budget_is_left_to_the_runner() {
        let stop = stop::Stop {
            name: "go".into(),
            command: vec!["sh".into(), "-c".into(), "sleep 5".into()],
        };
        let deadline = Local::now() + chrono::Duration::milliseconds(200);
        let result = check_stop_before(&stop, deadline);
        assert!(
            matches!(result, stop::Check::Continue { recheck_at: None }),
            "{result:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pending_stop_check_does_not_block_the_callback() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("started");
        let stop = stop::Stop {
            name: "go".into(),
            command: vec![
                "sh".into(),
                "-c".into(),
                format!("touch '{}'; sleep 5", marker.display()),
            ],
        };
        let started = std::time::Instant::now();
        let pending = PendingStop::start(&stop, stop::TIMEOUT);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "starting the worker thread blocked"
        );
        let wait_start = std::time::Instant::now();
        while !marker.exists() {
            assert!(
                wait_start.elapsed() < Duration::from_secs(2),
                "the helper never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        pending.cancel();
        let waited = std::time::Instant::now();
        let result = loop {
            if let Some((result, _)) = pending.poll() {
                break result;
            }
            assert!(
                waited.elapsed() < Duration::from_secs(2),
                "the cancelled helper did not return"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(result, stop::Check::Continue { recheck_at: None });
    }
}
