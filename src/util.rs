use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand(path: &str) -> PathBuf {
    if path == "~" {
        return home();
    }
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest.trim_start_matches(std::path::is_separator)),
        None => PathBuf::from(path),
    }
}

/// A relative folder made absolute against the current folder, so a path written down now still
/// points at the same place when it is read from another folder. Left as is if that fails.
pub fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

pub fn tilde(path: &Path) -> String {
    let home = home();
    match path.strip_prefix(&home) {
        // The home folder itself is `~`, as `expand` reads it, not `~/`.
        Ok(rest) if !home.as_os_str().is_empty() && rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// [`tilde`], quoted for a shell when it needs it, so a command built with it can be pasted as
/// is: `~/'My Projects/app'`. The `~/` stays outside the quotes, where the shell expands it.
pub fn shell_path(path: &Path) -> String {
    // The home folder alone is `~`, which needs no quotes and quoted would not expand. A folder
    // that is really named `~` is not the home folder and keeps its quotes.
    let home = home();
    if !home.as_os_str().is_empty() && path == home {
        return "~".into();
    }
    let short = tilde(path);
    let plain = |c: char| {
        c.is_ascii_alphanumeric() || "/._-+@%,:=".contains(c) || (cfg!(windows) && c == '\\')
    };
    let (head, rest) = match short.strip_prefix("~/") {
        Some(rest) => ("~/", rest),
        None => ("", short.as_str()),
    };
    if !rest.is_empty() && rest.chars().all(plain) {
        return short;
    }
    format!("{head}'{}'", rest.replace('\'', "'\\''"))
}

/// A percent the user set, as they wrote it: `20` stays `20` and `12.5` stays `12.5`, not
/// rounded to `12`.
pub fn set_percent(p: f64) -> String {
    if p.fract() == 0.0 {
        format!("{p:.0}")
    } else {
        format!("{p}")
    }
}

pub fn state_dir() -> PathBuf {
    match std::env::var_os("SLEEPYTOKEN_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => home().join(".sleepytoken"),
    }
}

pub fn which(bin: &str) -> Option<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 {
        return (candidate.is_file() && is_executable(candidate)).then(|| candidate.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| find_in(&dir, bin, cfg!(windows)))
}

const WINDOWS_EXTS: [&str; 4] = ["exe", "com", "cmd", "bat"];

/// `bin` in `dir`. Windows runs only files with an executable extension, and npm puts a shell
/// script without one next to each `.cmd` launcher, so a bare name never matches that script.
/// Unix skips files without an execute bit, like a shell does, and keeps looking down `PATH`.
fn find_in(dir: &Path, bin: &str, windows: bool) -> Option<PathBuf> {
    let runnable = Path::new(bin)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| WINDOWS_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)));
    if !windows || runnable {
        let full = dir.join(bin);
        if !full.is_file() {
            return None;
        }
        if !windows && !is_executable(&full) {
            return None;
        }
        return Some(full);
    }
    WINDOWS_EXTS
        .iter()
        .map(|ext| dir.join(format!("{bin}.{ext}")))
        .find(|p| p.is_file())
}

#[cfg(unix)]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
pub fn is_executable(_path: &Path) -> bool {
    true
}

/// The program and first arguments that start `path`. npm installs a command on Windows as a
/// `.cmd` launcher that runs `node <script>` or, for a package that ships a native binary (like
/// `opencode`), the `.exe` itself. Rust refuses to pass an argument with a line break to a batch
/// file and prompts have line breaks, so start the script (with node) or the binary directly.
pub fn launcher(path: &Path) -> Vec<String> {
    npm_launch(path).unwrap_or_else(|| vec![path.display().to_string()])
}

/// The lines of the `.cmd` launcher npm writes (cmd-shim), other than the one that starts node.
const NPM_SHIM_LINES: &[&str] = &[
    "@ECHO off",
    "GOTO start",
    ":find_dp0",
    "SET dp0=%~dp0",
    "EXIT /b",
    ":start",
    "SETLOCAL",
    "CALL :find_dp0",
    "IF EXIST \"%dp0%\\node.exe\" (",
    "SET \"_prog=%dp0%\\node.exe\"",
    ") ELSE (",
    "SET \"_prog=node\"",
    "SET PATHEXT=%PATHEXT:;.JS;=;%",
    ")",
];

/// What an npm launcher starts, as the program and its first arguments: node with a script, or a
/// native binary. Only a launcher that is npm's template line for line, starting the script with
/// no node options (or the binary with no setup), is taken: anything else may set up something
/// the program needs.
fn npm_launch(path: &Path) -> Option<Vec<String>> {
    static LAUNCH: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let is_cmd = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd"));
    if !is_cmd {
        return None;
    }
    let text = read_text(path, 64 * 1024)?;
    let launch = LAUNCH
        .get_or_init(|| {
            regex::Regex::new(
                r#"(?i)^(?:endLocal & goto #_undefined_# 2>NUL \|\| title %COMSPEC% & "%_prog%"\s+"%dp0%\\(?P<js>[^"%]+\.[cm]?js)"|"%dp0%\\(?P<exe>[^"%]+\.exe)")\s+%\*$"#,
            )
            .ok()
        })
        .as_ref()?;
    let mut found = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(caps) = launch.captures(line) {
            if found.is_some() {
                return None;
            }
            let script = caps.name("js");
            found = Some((script.is_some(), script.or(caps.name("exe"))?.as_str()));
        } else if !NPM_SHIM_LINES.iter().any(|t| t.eq_ignore_ascii_case(line)) {
            return None;
        }
    }
    let (is_script, rel) = found?;
    let dir = path.parent()?;
    let target = rel
        .split('\\')
        .filter(|part| !part.is_empty())
        .fold(dir.to_path_buf(), |p, part| p.join(part));
    if !target.is_file() {
        return None;
    }
    if !is_script {
        return Some(vec![target.display().to_string()]);
    }
    let local = dir.join("node.exe");
    let node = if local.is_file() {
        local
    } else {
        which("node")?
    };
    Some(vec![
        node.display().to_string(),
        target.display().to_string(),
    ])
}

/// The `.cmd` launcher npm writes for a script at `rel` (backslashes) under its folder.
#[cfg(test)]
pub(crate) fn npm_shim(rel: &str) -> String {
    let mut text = NPM_SHIM_LINES.join("\r\n");
    text.push_str(&format!(
        "\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\{rel}\" %*\r\n"
    ));
    text
}

pub fn mtime(path: &Path) -> Option<DateTime<Local>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Local>::from(modified))
}

pub fn age_days(when: DateTime<Local>) -> f64 {
    (Local::now() - when).num_seconds().max(0) as f64 / 86_400.0
}

pub fn modified_within(path: &Path, days: u32) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| {
            SystemTime::now()
                .duration_since(t)
                .map(|d| d.as_secs() <= u64::from(days) * 86_400)
                .unwrap_or(true)
        })
        .unwrap_or(false)
}

pub fn read_tail(path: &Path, bytes: u64) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > bytes {
        let _ = file.seek(SeekFrom::Start(len - bytes));
    }
    let mut buf = Vec::new();
    let _ = file.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// The last `bytes` of `path` that end at `end`, so text appended after `end` was measured is left out.
pub fn read_tail_before(path: &Path, end: u64, bytes: u64) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let n = bytes.min(end);
    let _ = file.seek(SeekFrom::Start(end - n));
    let mut buf = Vec::new();
    let _ = file.take(n).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// The text of `path`, or `None` when it is larger than `max_bytes`. The cap applies to the
/// decompressed size of a `.zst` file too: a small archive must not expand without bound.
pub fn read_text(path: &Path, max_bytes: u64) -> Option<String> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > max_bytes {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if path.extension().is_some_and(|e| e == "zst") {
        let decoder = ruzstd::decoding::StreamingDecoder::new(bytes.as_slice()).ok()?;
        let mut out = Vec::new();
        // One byte past the cap, so an oversized expansion is told apart from one that
        // lands exactly on it.
        decoder
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut out)
            .ok()?;
        if out.len() as u64 > max_bytes {
            return None;
        }
        return Some(String::from_utf8_lossy(&out).into_owned());
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub struct Output {
    pub ok: bool,
    pub stdout: String,
}

pub fn run_capture(cmd: &mut Command, limit: Duration) -> Option<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // The reader fills a shared buffer instead of being joined: a process the command left
    // running in the background keeps the pipe open after the command itself has exited or been
    // killed, and reading to the end would then wait for that process too, however long it runs.
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (done_tx, done) = std::sync::mpsc::channel::<()>();
    let filling = std::sync::Arc::clone(&buf);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut b) = filling.lock() {
                b.extend_from_slice(&chunk[..n]);
            }
        }
        let _ = done_tx.send(());
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // Once the command has exited or been killed, give the pipe a moment to drain, then take
    // what came.
    let _ = done.recv_timeout(Duration::from_secs(2));
    let buf = buf.lock().map(|b| b.clone()).unwrap_or_default();
    Some(Output {
        ok: status.is_some_and(|s| s.success()),
        stdout: String::from_utf8_lossy(&buf).into_owned(),
    })
}

pub fn slug(text: &str) -> String {
    const MAX_LEN: usize = 40;
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if let Some(folded) = ascii_fold(ch) {
            out.push_str(&folded[..folded.len().min(MAX_LEN - out.len())]);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= MAX_LEN {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "task".into()
    } else {
        trimmed
    }
}

fn ascii_fold(ch: char) -> Option<&'static str> {
    // Latin-1, Latin Extended-A and the Vietnamese letters (`ơ`, `ư` and Latin Extended Additional), lower and
    // upper case, as their plain letters.
    // `İ` lower-cases to `i` plus a combining dot, so it is named here.
    if ch == 'İ' {
        return Some("i");
    }
    Some(match ch.to_lowercase().next().unwrap_or(ch) {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' | '\u{1ea0}'..='\u{1eb7}' => {
            "a"
        }
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | '\u{1eb8}'..='\u{1ec7}' => {
            "e"
        }
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'í' | 'ì' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | '\u{1ec8}'..='\u{1ecb}' => {
            "i"
        }
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ' | 'ĸ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' => "n",
        'ŋ' => "ng",
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | '\u{1ecc}'..='\u{1ee3}' => {
            "o"
        }
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ſ' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' => "t",
        'þ' => "th",
        'ú'
        | 'ù'
        | 'û'
        | 'ü'
        | 'ũ'
        | 'ū'
        | 'ŭ'
        | 'ů'
        | 'ű'
        | 'ų'
        | 'ư'
        | '\u{1ee4}'..='\u{1ef1}' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' | '\u{1ef2}'..='\u{1ef9}' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

pub fn cut(text: &str, max: usize) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max {
        return clean;
    }
    let mut out: String = clean.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Parses one or more number+unit pairs such as `90m`, `6H`, `1h30m`, `1.5h` or `2hours`. A total of zero
/// (`0m`, `0h0m`) is `None`: no night is that short.
pub fn parse_duration(text: &str) -> Option<Duration> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    while !rest.is_empty() {
        let (num, tail) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit())?);
        let n: u64 = num.parse().ok()?;
        // An optional fraction (`1.5h`), kept as an integer so the maths stays exact.
        let (frac, tail) = match tail.strip_prefix('.') {
            Some(after) => {
                let end = after
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(after.len());
                if end == 0 {
                    return None;
                }
                after.split_at(end)
            }
            None => ("", tail),
        };
        let tail = tail.trim_start();
        let end = tail
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let (unit, tail) = tail.split_at(end);
        let per_unit: u64 = match unit.to_ascii_lowercase().as_str() {
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "d" | "day" | "days" => 86_400,
            _ => return None,
        };
        let mut secs = n.checked_mul(per_unit)?;
        // Digits past the ninth cannot move a whole second, so they are dropped.
        let frac = &frac[..frac.len().min(9)];
        if !frac.is_empty() {
            let f: u64 = frac.parse().ok()?;
            secs = secs.checked_add(f * per_unit / 10u64.pow(frac.len() as u32))?;
        }
        total = total.checked_add(secs)?;
        rest = tail.trim_start();
    }
    if total == 0 {
        return None;
    }
    Some(Duration::from_secs(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_makes_a_relative_folder_absolute_and_keeps_an_absolute_one() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(absolute(PathBuf::from("nights")), cwd.join("nights"));
        let abs = cwd.join("already");
        assert_eq!(absolute(abs.clone()), abs);
    }

    #[test]
    fn expand_keeps_home_with_repeated_separators() {
        let home = home();
        assert_eq!(expand("~//nested/reports"), home.join("nested/reports"));
        assert_eq!(expand("~///"), home);
        assert_eq!(
            expand("~//nested//reports").as_os_str(),
            home.join("nested//reports").as_os_str()
        );
        assert_eq!(expand("~/a"), home.join("a"));
        assert_eq!(expand("~"), home);
        assert_eq!(expand("/nested/reports"), PathBuf::from("/nested/reports"));
        assert_eq!(expand("nested/reports"), PathBuf::from("nested/reports"));
        #[cfg(windows)]
        assert_eq!(expand("~/\\nested/reports"), home.join("nested/reports"));
        #[cfg(unix)]
        assert_eq!(
            expand("~/\\nested/reports").strip_prefix(&home).unwrap(),
            Path::new("\\nested/reports")
        );
    }

    #[test]
    fn windows_lookup_skips_the_npm_shell_script() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("codex"), "#!/bin/sh\n").unwrap();
        std::fs::write(tmp.path().join("codex.cmd"), "@ECHO off\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                tmp.path().join("codex"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        assert_eq!(
            find_in(tmp.path(), "codex", true),
            Some(tmp.path().join("codex.cmd"))
        );
        assert_eq!(
            find_in(tmp.path(), "codex", false),
            Some(tmp.path().join("codex"))
        );
        assert_eq!(
            find_in(tmp.path(), "codex.cmd", true),
            Some(tmp.path().join("codex.cmd"))
        );
        assert_eq!(find_in(tmp.path(), "missing", true), None);
    }

    #[cfg(unix)]
    #[test]
    fn unix_lookup_skips_the_non_executable_file() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old");
        let new = tmp.path().join("new");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("codex"), "#!/bin/sh\necho old\n").unwrap();
        std::fs::write(new.join("codex"), "#!/bin/sh\necho done\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(new.join("codex"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        assert_eq!(find_in(&old, "codex", false), None);
        assert_eq!(find_in(&new, "codex", false), Some(new.join("codex")));
        assert_eq!(which(&old.join("codex").to_string_lossy()), None);
        assert_eq!(
            which(&new.join("codex").to_string_lossy()),
            Some(new.join("codex"))
        );
    }

    #[test]
    fn npm_cmd_launchers_run_node_on_their_script() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let script = ["node_modules", "@openai", "codex", "bin", "codex.js"]
            .iter()
            .fold(dir.to_path_buf(), |p, part| p.join(part));
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "").unwrap();
        std::fs::write(dir.join("node.exe"), "").unwrap();
        let shim = npm_shim(r"node_modules\@openai\codex\bin\codex.js");
        let cmd = dir.join("codex.cmd");
        std::fs::write(&cmd, &shim).unwrap();
        assert_eq!(
            launcher(&cmd),
            [
                dir.join("node.exe").display().to_string(),
                script.display().to_string()
            ]
        );

        // Anything npm's template does not have stays a .cmd: node options from the script's
        // shebang, or a wrapper that sets something up before it starts node.
        let cases = [
            shim.replace("\"%_prog%\"  ", "\"%_prog%\"  --require ./boot.cjs "),
            shim.replace("SETLOCAL", "SETLOCAL\r\nSET AGENT_MODE=required"),
            "@echo off\r\nnode \"%~dp0\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n"
                .to_string(),
        ];
        for text in cases {
            std::fs::write(&cmd, &text).unwrap();
            assert_eq!(launcher(&cmd), [cmd.display().to_string()], "{text}");
        }
    }

    // A package that ships a native binary (opencode) gets a launcher that starts the `.exe`, not
    // node. The agent must still be started directly, or a multi-line prompt cannot reach it.
    #[test]
    fn npm_cmd_launchers_run_a_native_binary_directly() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let exe = ["node_modules", "opencode-ai", "bin", "opencode.exe"]
            .iter()
            .fold(dir.to_path_buf(), |p, part| p.join(part));
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let shim = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\n\
                    SETLOCAL\r\nCALL :find_dp0\r\n\r\n\
                    \"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\"   %*\r\n";
        let cmd = dir.join("opencode.cmd");
        std::fs::write(&cmd, shim).unwrap();
        assert_eq!(launcher(&cmd), [exe.display().to_string()]);

        // A launcher that sets something up first, or whose binary is missing, stays a .cmd.
        let cases = [
            shim.replace("SETLOCAL", "SETLOCAL\r\nSET AGENT_MODE=required"),
            shim.replace("opencode.exe", "missing.exe"),
        ];
        for text in cases {
            std::fs::write(&cmd, &text).unwrap();
            assert_eq!(launcher(&cmd), [cmd.display().to_string()], "{text}");
        }
    }

    // A tool can append to the log after its length is read: the tail must end where the length was read.
    #[test]
    fn a_tail_ends_where_the_length_was_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log.txt");
        std::fs::write(&path, "the agent wrote this").unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        std::fs::write(&path, "the agent wrote this; error 429").unwrap();
        assert_eq!(read_tail_before(&path, end, 9), "rote this");
        assert_eq!(read_tail_before(&path, end, 100), "the agent wrote this");
        assert_eq!(read_tail_before(&tmp.path().join("none"), end, 9), "");
    }

    #[test]
    fn zstd_expansion_is_capped_at_max_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("session.jsonl.zst");
        let text = "a".repeat(1024 * 1024);
        let packed = ruzstd::encoding::compress_to_vec(
            text.as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        assert!(packed.len() < 4096, "fixture should compress small");
        std::fs::write(&path, &packed).unwrap();

        // The archive is tiny, but it expands past a 4 KiB cap.
        assert_eq!(read_text(&path, 4096), None);
        // At exactly the expanded size it still reads.
        assert_eq!(
            read_text(&path, text.len() as u64).as_deref(),
            Some(text.as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_capture_stops_at_its_limit_when_a_child_keeps_the_output_open() {
        // `sh` starts a background `sleep` that inherits stdout, then waits too long itself.
        let start = Instant::now();
        let out = run_capture(
            Command::new("sh").args(["-c", "echo started; sleep 30 & sleep 30"]),
            Duration::from_millis(300),
        )
        .unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        assert!(!out.ok);
        assert_eq!(out.stdout, "started\n");
        // A command that finishes in time still gives all its output.
        let out = run_capture(
            Command::new("sh").args(["-c", "echo one; echo two"]),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(out.ok);
        assert_eq!(out.stdout, "one\ntwo\n");
    }

    #[test]
    fn shell_paths_are_quoted_only_when_they_need_it() {
        let home = home();
        assert_eq!(shell_path(&home.join("code/app")), "~/code/app");
        // The home folder itself is `~`: not `~/`, and not `~/''`, an empty quoted name.
        assert_eq!(tilde(&home), "~");
        assert_eq!(shell_path(&home), "~");
        assert_eq!(expand(&tilde(&home)), home);
        assert_eq!(shell_path(Path::new("~")), "'~'");
        assert_eq!(
            shell_path(&home.join("My Projects/app")),
            "~/'My Projects/app'"
        );
        assert_eq!(shell_path(&home.join("Kaan's app")), "~/'Kaan'\\''s app'");
        assert_eq!(shell_path(Path::new("/srv/app")), "/srv/app");
        assert_eq!(shell_path(Path::new("/srv/my app")), "'/srv/my app'");
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Build a Grok adapter!"), "build-a-grok-adapter");
        assert_eq!(
            slug("Çeviri dosyalarını güncelle ve öğe başlıklarını düzelt"),
            "ceviri-dosyalarini-guncelle-ve-oge-basli"
        );
        assert_eq!(slug("Straße für Größen"), "strasse-fur-grossen");
        assert_eq!(
            slug("Ç Ğ İ Ö Ş Ü Ä ẞ Á À Â É È Ê Í Ó Ô Ú Ñ"),
            "c-g-i-o-s-u-a-ss-a-a-a-e-e-e-i-o-o-u-n"
        );
        // Portuguese, French, Nordic, Polish, Czech and Hungarian letters fold too.
        assert_eq!(slug("Ações de migração"), "acoes-de-migracao");
        assert_eq!(
            slug("Noël à Montréal, très naïve"),
            "noel-a-montreal-tres-naive"
        );
        assert_eq!(slug("Smørrebrød på Ærø"), "smorrebrod-pa-aero");
        assert_eq!(slug("Zażółć gęślą jaźń"), "zazolc-gesla-jazn");
        assert_eq!(slug("Přidat úložiště"), "pridat-uloziste");
        assert_eq!(slug("Őrült ŰRLAP"), "orult-urlap");
        assert_eq!(slug("Œuvre Þing"), "oeuvre-thing");
        assert_eq!(slug("ĳsselmeer Ĳssel"), "ijsselmeer-ijssel");
        assert_eq!(slug("Ŋoŋo kĸ ŉ ſ"), "ngongo-kk-n-s");
        // Vietnamese keeps its words whole.
        assert_eq!(slug("Sửa lỗi đăng nhập"), "sua-loi-dang-nhap");
        assert_eq!(slug("Việt Nam"), "viet-nam");
        assert_eq!(slug("Thêm tính năng tìm kiếm"), "them-tinh-nang-tim-kiem");
        assert_eq!(slug("ƠƯ ơư ỲỴỶỸ"), "ou-ou-yyyy");
        for ch in ('\u{1ea0}'..='\u{1ef9}').filter(|c| c.is_alphabetic()) {
            assert!(ascii_fold(ch).is_some(), "{ch} (U+{:04X})", ch as u32);
        }
        // Every letter of Latin-1 and Latin Extended-A has a fold.
        for ch in
            ('\u{c0}'..='\u{17f}').filter(|c| c.is_alphabetic() && *c != '\u{f7}' && *c != '\u{d7}')
        {
            assert!(ascii_fold(ch).is_some(), "{ch} (U+{:04X})", ch as u32);
        }
        assert_eq!(slug("修复登录"), "task");
        assert_eq!(
            slug(&format!("{}ß", "x".repeat(39))),
            format!("{}s", "x".repeat(39))
        );
        assert_eq!(slug("   "), "task");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("6h"), Some(Duration::from_secs(21_600)));
        assert_eq!(parse_duration("90m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("x"), None);
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("6H"), Some(Duration::from_secs(21_600)));
        assert_eq!(parse_duration(" 2Min "), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("1d6h"), Some(Duration::from_secs(108_000)));
        assert_eq!(parse_duration("90 m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("1h 30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("1.5h"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("0.5h"), Some(Duration::from_secs(1800)));
        assert_eq!(parse_duration("2.25h"), Some(Duration::from_secs(8100)));
        assert_eq!(parse_duration("1h0.5m"), Some(Duration::from_secs(3630)));
        assert_eq!(parse_duration("1.5"), None);
        assert_eq!(parse_duration("1.h"), None);
        assert_eq!(parse_duration(".5h"), None);
        assert_eq!(parse_duration("0.0h"), None);
        assert_eq!(parse_duration("90"), None);
        assert_eq!(parse_duration("1h30x"), None);
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("h"), None);
        assert_eq!(parse_duration("99999999999999999d"), None);
        assert_eq!(parse_duration("18446744073709551615s1s"), None);
        assert_eq!(parse_duration("0m"), None);
        assert_eq!(parse_duration("0h"), None);
        assert_eq!(parse_duration("0h0m"), None);
        assert_eq!(parse_duration("0h30m"), Some(Duration::from_secs(1800)));
        // Long unit spellings, as `limits::parse_reset` accepts.
        assert_eq!(parse_duration("90mins"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("2hr"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_duration("8hrs"), Some(Duration::from_secs(28_800)));
        assert_eq!(parse_duration("2hours"), Some(Duration::from_secs(7200)));
        assert_eq!(
            parse_duration("1hour30mins"),
            Some(Duration::from_secs(5400))
        );
        assert_eq!(
            parse_duration("1 Hour 30 Minutes"),
            Some(Duration::from_secs(5400))
        );
        assert_eq!(parse_duration("2days"), Some(Duration::from_secs(172_800)));
        assert_eq!(parse_duration("1day"), Some(Duration::from_secs(86_400)));
        assert_eq!(parse_duration("30SECS"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("1second"), Some(Duration::from_secs(1)));
        assert_eq!(parse_duration("0mins"), None);
        assert_eq!(parse_duration("2hourz"), None);
        assert_eq!(parse_duration("90 mi"), None);
    }

    #[test]
    fn cuts() {
        assert_eq!(cut("a  b\nc", 10), "a b c");
        assert_eq!(cut("abcdef", 4), "abc…");
    }
}
