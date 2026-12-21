use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Local};
use serde_json::{Value, json};

use super::Item;
use crate::util;

fn parse_time(v: Option<&Value>) -> DateTime<Local> {
    v.and_then(Value::as_str)
        .and_then(|s| {
            DateTime::parse_from_rfc3339(s)
                .or_else(|_| DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z"))
                .ok()
        })
        .map(|d| d.with_timezone(&Local))
        .unwrap_or_else(Local::now)
}

pub fn github(repos: &[PathBuf]) -> Option<Vec<Item>> {
    util::which("gh")?;
    // Each clone's remotes are read once, however many issues ask.
    let remotes = std::cell::RefCell::new(std::collections::HashMap::<PathBuf, Vec<String>>::new());
    let remotes_of = |r: &Path| -> Vec<String> {
        remotes
            .borrow_mut()
            .entry(r.to_path_buf())
            .or_insert_with(|| remote_urls(r))
            .clone()
    };
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (flag, weight) in [("--assignee=@me", 2.0), ("--author=@me", 1.5)] {
        let Some(out) = util::run_capture(
            Command::new("gh").args([
                "search",
                "issues",
                flag,
                "--state=open",
                "--limit=40",
                "--json=title,url,repository,body,updatedAt",
            ]),
            Duration::from_secs(30),
        ) else {
            continue;
        };
        if !out.ok {
            continue;
        }
        let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(&out.stdout) else {
            continue;
        };
        for row in rows {
            let url = row
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !seen.insert(url.clone()) {
                continue;
            }
            let title = row.get("title").and_then(Value::as_str).unwrap_or_default();
            let body = row.get("body").and_then(Value::as_str).unwrap_or_default();
            let repo_name = row
                .pointer("/repository/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name_with_owner = row
                .pointer("/repository/nameWithOwner")
                .and_then(Value::as_str)
                .unwrap_or("");
            let local = local_repo(repos, repo_name, name_with_owner, remotes_of);
            items.push(Item {
                source: "GitHub issue".into(),
                location: url,
                text: util::cut(&title_and_body(title, body), 500),
                when: parse_time(row.get("updatedAt")),
                repo: local,
                weight,
                ended_with: None,
            });
        }
    }
    Some(items)
}

/// The local clone an issue of `name_with_owner` (like `foo/api`) belongs to.
/// Clones are first narrowed to those whose folder is named `name`. When
/// more than one is left, as with `~/foo/api` and `~/bar/api`, the clone with
/// a remote at `owner/name` is used, and none is used if no remote decides it.
/// A single clone of that name is used as before, so a clone of a fork still
/// gets the issues of the repository it was forked from. With no clone of that
/// name, the clone with a remote at `owner/name` is used, whatever its folder.
fn local_repo(
    repos: &[PathBuf],
    name: &str,
    name_with_owner: &str,
    remotes: impl Fn(&Path) -> Vec<String>,
) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let mut candidates: Vec<&PathBuf> = repos
        .iter()
        .filter(|r| r.file_name().is_some_and(|n| n.to_string_lossy() == name))
        .collect();
    if let [only] = candidates.as_slice() {
        return Some((*only).clone());
    }
    if name_with_owner.is_empty() {
        return None;
    }
    // A clone in a folder of another name, like `~/code/api-server` for `foo/api`, is found by
    // its remote.
    if candidates.is_empty() {
        candidates = repos.iter().collect();
    }
    candidates
        .into_iter()
        .find(|r| {
            remotes(r).iter().any(|url| {
                remote_owner_repo(url).is_some_and(|o| o.eq_ignore_ascii_case(name_with_owner))
            })
        })
        .cloned()
}

/// The URLs of every remote of the clone at `repo`.
fn remote_urls(repo: &Path) -> Vec<String> {
    util::run_capture(
        Command::new("git").arg("-C").arg(repo).args([
            "config",
            "--get-regexp",
            r"^remote\..*\.url$",
        ]),
        Duration::from_secs(5),
    )
    .filter(|o| o.ok)
    .map(|o| {
        o.stdout
            .lines()
            .filter_map(|line| line.split_once(char::is_whitespace))
            .map(|(_, url)| url.trim().to_string())
            .collect()
    })
    .unwrap_or_default()
}

/// The `owner/repo` part of a remote URL: `https://github.com/owner/repo.git`,
/// `git@github.com:owner/repo.git` and `ssh://git@github.com/owner/repo` all
/// give `owner/repo`. A local path, or a path that is not two parts, gives
/// `None`.
fn remote_owner_repo(url: &str) -> Option<String> {
    let url = url.trim();
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?.1
    } else {
        let (host, path) = url.split_once(':')?;
        // A one-letter host is a Windows drive, like `C:/code/api`.
        if host.len() < 2 || host.contains(['/', '\\']) {
            return None;
        }
        path
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn curl_json(url: &str, headers: &[String], body: Option<&Value>) -> Option<Value> {
    util::which("curl")?;
    let dir = tempfile_dir()?;
    let header_file = dir.join("headers");
    write_private(&header_file, &headers.join("\n"))?;
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", "25", "-H"])
        .arg(format!("@{}", header_file.display()));
    if let Some(b) = body {
        let body_file = dir.join("body");
        write_private(&body_file, &b.to_string())?;
        cmd.args([
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "--data",
        ])
        .arg(format!("@{}", body_file.display()));
    }
    cmd.arg(url);
    let out = util::run_capture(&mut cmd, Duration::from_secs(30));
    drop(std::fs::remove_dir_all(&dir));
    serde_json::from_str(&out?.stdout).ok()
}

fn tempfile_dir() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "sleepytoken-{}-{}",
        std::process::id(),
        rand_suffix()
    ));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).ok()?;
    Some(dir)
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn write_private(path: &Path, text: &str) -> Option<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).ok()?;
    file.write_all(text.as_bytes()).ok()?;
    Some(())
}

pub fn notion() -> Option<Vec<Item>> {
    let token = std::env::var("NOTION_TOKEN").ok()?;
    let value = curl_json(
        "https://api.notion.com/v1/search",
        &[
            format!("Authorization: Bearer {token}"),
            "Notion-Version: 2022-06-28".into(),
        ],
        Some(&json!({
            "filter": {"property": "object", "value": "page"},
            "sort": {"direction": "descending", "timestamp": "last_edited_time"},
            "page_size": 50
        })),
    )?;
    let mut items = Vec::new();
    for page in value.get("results")?.as_array()? {
        let title = page
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|props| {
                props
                    .values()
                    .find(|p| p.get("type").and_then(Value::as_str) == Some("title"))
            })
            .and_then(|p| p.get("title"))
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|t| t.get("plain_text").and_then(Value::as_str))
                    .collect::<String>()
            })
            .unwrap_or_default();
        if title.len() < 6 {
            continue;
        }
        items.push(Item {
            source: "Notion page".into(),
            location: page
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("notion")
                .into(),
            text: title,
            when: parse_time(page.get("last_edited_time")),
            repo: None,
            weight: 1.0,
            ended_with: None,
        });
    }
    Some(items)
}

pub fn linear() -> Option<Vec<Item>> {
    let key = std::env::var("LINEAR_API_KEY").ok()?;
    let query = r#"{ viewer { assignedIssues(first: 50, filter: { state: { type: { nin: ["completed", "canceled"] } } }) { nodes { identifier title description url updatedAt } } } }"#;
    let value = curl_json(
        "https://api.linear.app/graphql",
        &[format!("Authorization: {key}")],
        Some(&json!({ "query": query })),
    )?;
    let nodes = value
        .pointer("/data/viewer/assignedIssues/nodes")?
        .as_array()?;
    Some(
        nodes
            .iter()
            .map(|n| {
                let title = n.get("title").and_then(Value::as_str).unwrap_or_default();
                let desc = n
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Item {
                    source: "Linear issue".into(),
                    location: n
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("linear")
                        .into(),
                    text: util::cut(&title_and_body(title, desc), 500),
                    when: parse_time(n.get("updatedAt")),
                    repo: None,
                    weight: 2.0,
                    ended_with: None,
                }
            })
            .collect(),
    )
}

pub fn jira() -> Option<Vec<Item>> {
    let base = std::env::var("JIRA_URL").ok()?;
    let email = std::env::var("JIRA_EMAIL").ok()?;
    let token = std::env::var("JIRA_API_TOKEN").ok()?;
    let auth = base64(format!("{email}:{token}").as_bytes());
    let url = format!(
        "{}/rest/api/3/search/jql?jql=assignee%3DcurrentUser()%20AND%20statusCategory!%3DDone%20ORDER%20BY%20updated%20DESC&fields=summary,updated&maxResults=50",
        base.trim_end_matches('/')
    );
    let value = curl_json(
        &url,
        &[
            format!("Authorization: Basic {auth}"),
            "Accept: application/json".into(),
        ],
        None,
    )?;
    let issues = value.get("issues")?.as_array()?;
    Some(
        issues
            .iter()
            .map(|i| {
                let key = i.get("key").and_then(Value::as_str).unwrap_or("issue");
                Item {
                    source: "Jira issue".into(),
                    location: format!("{}/browse/{key}", base.trim_end_matches('/')),
                    text: i
                        .pointer("/fields/summary")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    when: parse_time(i.pointer("/fields/updated")),
                    repo: None,
                    weight: 2.0,
                    ended_with: None,
                }
            })
            .collect(),
    )
}

fn without_images(text: &str) -> String {
    static IMG_TAG: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    static MD_IMG: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let no_html = IMG_TAG
        .get_or_init(|| regex::Regex::new(r"(?is)<img\b[^>]*>").ok())
        .as_ref()
        .map_or_else(
            || std::borrow::Cow::Borrowed(text),
            |re| re.replace_all(text, " "),
        );
    let no_md = MD_IMG
        .get_or_init(|| regex::Regex::new(r"!\[[^\]]*\]\([^)]*\)").ok())
        .as_ref()
        .map_or_else(
            || std::borrow::Cow::Borrowed(no_html.as_ref()),
            |re| re.replace_all(&no_html, " "),
        );
    no_md.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// An issue's title and body as one line: `Add dark mode. The toggle goes in settings`. A title
/// that already ends a sentence (`Why does login hang?`) gets no second mark, and an issue with no
/// body is its title alone. HTML comments in the body, like an issue template's hints, are not
/// part of the idea.
fn title_and_body(title: &str, body: &str) -> String {
    let title = title.trim();
    let body = without_images(&without_html_comments(body));
    let body = body.trim();
    if body.is_empty() {
        title.to_string()
    } else if title.is_empty() {
        body.to_string()
    } else if title.ends_with(['.', '?', '!', ':', '…']) {
        format!("{title} {body}")
    } else {
        format!("{title}. {body}")
    }
}

/// `text` without its `<!-- ... -->` comments, which may span lines. A comment never closed runs
/// to the end, as in Markdown. Code spans and fenced code blocks are left alone so mentioning
/// `` `<!--` `` in an issue does not truncate the rest of the body.
fn without_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_comment = false;
    let mut fence: Option<(char, usize)> = None;

    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if !in_comment {
            if let Some((ch, width)) = fence {
                out.push_str(line);
                let run = trimmed.chars().take_while(|&c| c == ch).count();
                if run >= width && trimmed[run..].trim().is_empty() {
                    fence = None;
                }
                continue;
            }
            if let Some(first) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') {
                let run = trimmed.chars().take_while(|&c| c == first).count();
                let rest = &trimmed[run..];
                if run >= 3 && (first == '~' || !rest.contains('`')) {
                    fence = Some((first, run));
                    out.push_str(line);
                    continue;
                }
            }
        }

        let mut rest = line;
        while !rest.is_empty() {
            if in_comment {
                if let Some(end) = rest.find("-->") {
                    rest = &rest[end + 3..];
                    in_comment = false;
                } else {
                    rest = "";
                }
                continue;
            }
            if rest.starts_with("<!--") {
                in_comment = true;
                rest = &rest[4..];
                continue;
            }
            if rest.starts_with('`') {
                let ticks = rest.bytes().take_while(|&b| b == b'`').count();
                let mut pos = ticks;
                let mut closed = None;
                while pos < rest.len() {
                    if rest.as_bytes()[pos] == b'`' {
                        let run = rest[pos..].bytes().take_while(|&b| b == b'`').count();
                        if run == ticks {
                            closed = Some(pos + run);
                            break;
                        }
                        pos += run;
                    } else {
                        pos += rest[pos..].chars().next().map_or(1, char::len_utf8);
                    }
                }
                let end = closed.unwrap_or(ticks);
                out.push_str(&rest[..end]);
                rest = &rest[end..];
                continue;
            }
            let ch = rest.chars().next().map_or(1, char::len_utf8);
            out.push_str(&rest[..ch]);
            rest = &rest[ch..];
        }
    }
    out
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    #[test]
    fn remote_owner_repo_reads_https_ssh_and_scp_urls() {
        for url in [
            "https://github.com/foo/api",
            "https://github.com/foo/api.git",
            "https://github.com/foo/api/",
            "http://github.com/foo/api.git",
            "https://user@github.com/foo/api.git",
            "git@github.com:foo/api.git",
            "git@github.com:foo/api",
            "github.com:foo/api.git",
            "ssh://git@github.com/foo/api.git",
            "ssh://git@github.com:22/foo/api",
            "git://github.com/foo/api.git",
            "  https://github.com/foo/api.git\n",
        ] {
            assert_eq!(
                super::remote_owner_repo(url).as_deref(),
                Some("foo/api"),
                "{url}"
            );
        }
        for url in [
            "/srv/git/api.git",
            "../api",
            "file:///srv/git/foo/api.git",
            "C:/code/foo/api",
            "C:\\code\\foo\\api",
            "https://gitlab.com/group/sub/api.git",
            "https://github.com/foo",
            "",
        ] {
            assert_eq!(super::remote_owner_repo(url), None, "{url}");
        }
    }

    #[test]
    fn issue_goes_to_the_clone_whose_remote_has_its_owner() {
        let foo = PathBuf::from("/code/foo/api");
        let bar = PathBuf::from("/code/bar/api");
        let repos = [foo.clone(), bar.clone()];
        let remotes = |r: &Path| -> Vec<String> {
            if r.starts_with("/code/foo") {
                vec!["git@github.com:foo/api.git".into()]
            } else {
                vec![
                    "https://github.com/me/api.git".into(),
                    "https://github.com/Bar/API.git".into(),
                ]
            }
        };
        assert_eq!(
            super::local_repo(&repos, "api", "bar/api", remotes),
            Some(bar.clone())
        );
        assert_eq!(
            super::local_repo(&repos, "api", "foo/api", remotes),
            Some(foo.clone())
        );
        // Two clones named `api` and no remote at baz/api: neither is used.
        assert_eq!(super::local_repo(&repos, "api", "baz/api", remotes), None);
        assert_eq!(super::local_repo(&repos, "api", "", remotes), None);
    }

    #[test]
    fn a_clone_in_a_folder_of_another_name_is_found_by_its_remote() {
        let server = PathBuf::from("/code/api-server");
        let web = PathBuf::from("/code/web");
        let repos = [web.clone(), server.clone()];
        let remotes = |r: &Path| -> Vec<String> {
            if r == Path::new("/code/api-server") {
                vec!["git@github.com:foo/api.git".into()]
            } else {
                vec!["git@github.com:foo/web.git".into()]
            }
        };
        assert_eq!(
            super::local_repo(&repos, "api", "foo/api", remotes),
            Some(server)
        );
        // No clone has that remote: none is used.
        assert_eq!(super::local_repo(&repos, "cli", "foo/cli", remotes), None);
    }

    #[test]
    fn single_clone_of_that_name_is_used_whatever_its_remote() {
        let fork = PathBuf::from("/code/api");
        let repos = [fork.clone(), PathBuf::from("/code/web")];
        let remotes = |_: &Path| vec!["https://github.com/me/api.git".to_string()];
        assert_eq!(
            super::local_repo(&repos, "api", "upstream/api", remotes),
            Some(fork)
        );
        assert_eq!(super::local_repo(&repos, "cli", "me/cli", remotes), None);
        assert_eq!(super::local_repo(&repos, "", "", remotes), None);
    }

    #[test]
    fn remote_urls_lists_every_remote_of_a_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("api");
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        // Give the temp folder its own `.git`, so a repo above it (`C:/Users/me` often is one)
        // cannot answer for it: this checks the clone's remotes, not those of some parent.
        git(&["init", "-q", "."]);
        git(&["init", "-q", "api"]);
        git(&[
            "-C",
            "api",
            "remote",
            "add",
            "origin",
            "git@github.com:me/api.git",
        ]);
        git(&[
            "-C",
            "api",
            "remote",
            "add",
            "upstream",
            "https://github.com/bar/api.git",
        ]);
        let urls = super::remote_urls(&repo);
        assert!(
            urls.contains(&"git@github.com:me/api.git".to_string()),
            "{urls:?}"
        );
        assert!(
            urls.contains(&"https://github.com/bar/api.git".to_string()),
            "{urls:?}"
        );
        assert!(super::remote_urls(tmp.path()).is_empty());
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(super::base64(b"a@b.c:tok"), "YUBiLmM6dG9r");
        assert_eq!(super::base64(b"ab"), "YWI=");
        assert_eq!(super::base64(b"a"), "YQ==");
    }

    #[test]
    fn title_and_body_reads_as_one_line() {
        use super::title_and_body;
        assert_eq!(
            title_and_body("Add dark mode", "The toggle goes in settings"),
            "Add dark mode. The toggle goes in settings"
        );
        assert_eq!(
            title_and_body("Why does login hang?", "Only on Safari"),
            "Why does login hang? Only on Safari"
        );
        assert_eq!(
            title_and_body("Why does login hang?", ""),
            "Why does login hang?"
        );
        assert_eq!(title_and_body("Add dark mode", "  \n"), "Add dark mode");
        assert_eq!(title_and_body("", "Only on Safari"), "Only on Safari");
        // Issue-template hints are hidden in the page, so they are not part of the idea.
        let hint = "<!-- Describe the bug above this line -->";
        assert_eq!(title_and_body("Login hangs", hint), "Login hangs");
        assert_eq!(
            title_and_body("Login hangs", &format!("{hint}\nOnly on Safari")),
            "Login hangs. Only on Safari"
        );
        assert_eq!(
            title_and_body(
                "Login hangs",
                "<!--\nSteps to\nreproduce\n-->\nOnly on Safari"
            ),
            "Login hangs. Only on Safari"
        );
        // Pasted screenshots are dropped, while non-image Markdown links stay (#499).
        assert_eq!(
            title_and_body(
                "Dark mode toggle is hidden on mobile",
                "The toggle is cut off on small screens.\r\n\r\n<img width=\"1180\" alt=\"Screenshot\" src=\"https://github.com/user-attachments/assets/abc\" />\r\n\r\n![phone](https://github.com/user-attachments/assets/def)\r\n\r\nIt works on desktop. See [docs](https://example.com)."
            ),
            "Dark mode toggle is hidden on mobile. The toggle is cut off on small screens. It works on desktop. See [docs](https://example.com)."
        );
        assert_eq!(
            title_and_body("Login hangs", "Only on Safari\n<!-- Thanks! -->"),
            "Login hangs. Only on Safari"
        );
        assert_eq!(
            title_and_body("Login hangs", "Only on Safari\n<!-- never closed\nmore"),
            "Login hangs. Only on Safari"
        );
        assert_eq!(
            title_and_body("Login hangs", "<!-- never closed"),
            "Login hangs"
        );
        assert_eq!(
            title_and_body(
                "Handle unclosed HTML comments",
                "Parser fails when a line contains `<!--` without a closing tag.\nAdd a regression test."
            ),
            "Handle unclosed HTML comments. Parser fails when a line contains `<!--` without a closing tag. Add a regression test."
        );
        assert_eq!(
            title_and_body(
                "Preserve fenced code",
                "```html\n<!-- example -->\n```\nKeep this line."
            ),
            "Preserve fenced code. ```html <!-- example --> ``` Keep this line."
        );
    }

    #[test]
    fn parse_time_accepts_rfc3339_and_jira_offset() {
        let rfc = serde_json::json!("2026-12-08T14:22:10Z");
        let jira = serde_json::json!("2026-12-08T14:22:10.000+0000");
        assert_eq!(
            super::parse_time(Some(&rfc)),
            super::parse_time(Some(&jira))
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_private_creates_owner_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("headers");
        super::write_private(&file, "Authorization: Bearer secret").unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "Authorization: Bearer secret"
        );
    }
}
