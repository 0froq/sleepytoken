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
            let local = repos
                .iter()
                .find(|r| {
                    r.file_name()
                        .is_some_and(|n| n.to_string_lossy() == repo_name)
                })
                .cloned();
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

/// An issue's title and body as one line: `Add dark mode. The toggle goes in settings`. A title
/// that already ends a sentence (`Why does login hang?`) gets no second mark, and an issue with no
/// body is its title alone.
fn title_and_body(title: &str, body: &str) -> String {
    let title = title.trim();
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
