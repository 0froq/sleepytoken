use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::ui;
use crate::ui::safe_println;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub t: DateTime<Local>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub msg: String,
}

#[derive(Default)]
pub struct Log {
    file: Mutex<Option<std::fs::File>>,
}

impl Log {
    pub fn open(path: &Path) -> Log {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok();
        Log {
            file: Mutex::new(file),
        }
    }

    pub fn emit(&self, kind: &str, agent: &str, task: &str, msg: &str) {
        let event = Event {
            t: Local::now(),
            kind: kind.into(),
            agent: agent.into(),
            task: task.into(),
            msg: msg.into(),
        };
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.as_mut()
            && let Ok(line) = serde_json::to_string(&event)
        {
            let _ = writeln!(f, "{line}");
        }
        show(&event);
    }
}

pub fn read(path: &Path) -> Vec<Event> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn who(agent: &str) -> String {
    ui::bold(&format!("{agent:<8}"))
}

/// The last line of a night: `good morning` after a night that ran, no greeting after one that found nothing.
fn closing(kind: &str, msg: &str) -> String {
    if kind == "empty" {
        ui::moon(&format!("☾ {msg}"))
    } else {
        format!("{} {msg}", ui::moon("☀ good morning"))
    }
}

pub fn show(e: &Event) {
    let plain = ui::shown(&e.msg);
    let e = &Event {
        msg: plain,
        ..e.clone()
    };
    let at = ui::dim(&e.t.format("%H:%M").to_string());
    let task = ui::bold(&e.task);
    match e.kind.as_str() {
        "start" => {
            ui::banner(env!("CARGO_PKG_VERSION"));
            safe_println!("{}", ui::dim(&e.msg));
        }
        "agent" => safe_println!("  {} {}", who(&e.agent), e.msg),
        "mined" => ui::step(&e.msg),
        "picked" => safe_println!("{} {} {}", ui::green("✓ picked"), task, ui::dim(&e.msg)),
        "note" => ui::step(&e.msg),
        "phase" => safe_println!(
            "{at} {} {} {}",
            who(&e.agent),
            ui::blue(&format!("▸ {}", e.msg)),
            task
        ),
        "made" => safe_println!(
            "{at} {} {} {}",
            who(&e.agent),
            ui::green(&format!("✓ {}", e.msg)),
            task
        ),
        "limit" => safe_println!(
            "{at} {} {} {}",
            who(&e.agent),
            ui::moon("☾ hit its limit"),
            ui::dim(&format!("· {}", e.msg))
        ),
        "handoff" => safe_println!(
            "{at} {} {} {}",
            who(&e.agent),
            ui::amber("→ takes over"),
            task
        ),
        "back" => safe_println!(
            "{at} {} {}",
            who(&e.agent),
            ui::amber(&format!("☀ {}", e.msg))
        ),
        "saved" => safe_println!(
            "{at} {} {} {} {}",
            who(&e.agent),
            ui::blue("⤓ saved"),
            task,
            ui::dim(&format!("· {}", e.msg))
        ),
        "done" => safe_println!("{at} {} {} {}", who(&e.agent), ui::green("✓ DONE"), task),
        "fail" => safe_println!(
            "{at} {} {} {} {}",
            who(&e.agent),
            ui::red("✗"),
            task,
            ui::dim(&e.msg)
        ),
        "retire" => safe_println!(
            "{at} {} {}",
            who(&e.agent),
            ui::red(&format!("✗ {}", e.msg))
        ),
        "idle" => safe_println!("{at} {} {}", who(&e.agent), ui::dim(&e.msg)),
        "end" | "empty" => {
            safe_println!();
            safe_println!("{}", closing(&e.kind, &e.msg));
        }
        _ => safe_println!("{at} {}", e.msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_night_that_ran_ends_with_good_morning() {
        let line = closing("end", "2 done, 0 in progress");
        assert!(line.contains("good morning"), "{line}");
        assert!(line.contains("2 done, 0 in progress"), "{line}");
    }

    #[test]
    fn an_empty_night_ends_without_good_morning() {
        let line = closing("empty", "nothing to work on tonight.");
        assert!(!line.contains("good morning"), "{line}");
        assert!(line.contains("☾ nothing to work on tonight."), "{line}");
    }
}
