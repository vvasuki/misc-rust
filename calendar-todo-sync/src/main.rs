//! calendar-todo-sync: sync `- [ ]` items with a `Reminder: **YYYY-MM-DD**`
//! line from a TODO.md into Google Calendar events (09:00 Asia/Kolkata,
//! email reminder at event time plus a popup the day before).
//!
//! Subcommands:
//!   auth [--client-config PATH] [--tokens PATH]
//!       Loopback OAuth consent (calendar scope) -> saves refresh-token file.
//!       Default client config: ~/.config/misc-rust/client_secret.json (or $GOOGLE_OAUTH_CLIENT_CONFIG)
//!       Default tokens file:   ~/.config/misc-rust/google_tokens.json (0600)
//!   sync --todo PATH [--calendar-id primary] [--tokens PATH] [--dry-run]
//!
//! Idempotent: each event carries extendedProperties.private.todoHash =
//! sha256(title|reminder); existing events with that hash are skipped.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

const TZ: &str = "Asia/Kolkata";
const SCOPES: &str = "https://www.googleapis.com/auth/calendar";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/calendar/v3";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

macro_rules! bail {
    ($($t:tt)*) => { return Err(Box::<dyn std::error::Error>::from(format!($($t)*))) };
}

#[derive(Debug, Clone, PartialEq)]
struct TodoItem {
    title: String,
    body: String,
    reminder: NaiveDate,
    done: bool,
}

impl TodoItem {
    fn hash(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.title.as_bytes());
        h.update(b"|");
        h.update(self.reminder.to_string().as_bytes());
        hex16(&h.finalize())
    }
}

fn hex16(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse checkbox items: `- [ ] **Title** — desc` followed by indented
/// continuation lines, one of which may be `- Reminder: **YYYY-MM-DD**`
/// (or `Reminder date **YYYY-MM-DD**`). Undated items are skipped by sync.
fn parse_todo(text: &str) -> Vec<TodoItem> {
    let mut items = Vec::new();
    let mut cur: Option<TodoItem> = None;
    let mut cur_reminder: Option<NaiveDate> = None;
    let mut flush = |cur: &mut Option<TodoItem>, rem: &mut Option<NaiveDate>| {
        if let Some(mut it) = cur.take() {
            if let Some(d) = rem.take() {
                it.reminder = d;
                items.push(it);
            }
        }
    };
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t
            .strip_prefix("- [ ]")
            .or_else(|| t.strip_prefix("- [x]"))
            .or_else(|| t.strip_prefix("- [X]"))
        {
            flush(&mut cur, &mut cur_reminder);
            let title = rest.trim().replace("**", "").trim().to_string();
            cur = Some(TodoItem {
                title,
                body: String::new(),
                reminder: NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
                done: t.starts_with("- [x]") || t.starts_with("- [X]"),
            });
            continue;
        }
        if cur.is_some() {
            let body_line = t.trim_start_matches("- ").trim();
            if let Some(pos) = body_line.to_lowercase().find("reminder") {
                if let Some(d) = extract_date(&body_line[pos..]) {
                    cur_reminder = Some(d);
                    continue;
                }
            }
            if let Some(it) = cur.as_mut() {
                if !it.body.is_empty() {
                    it.body.push('\n');
                }
                it.body.push_str(body_line);
            }
        }
    }
    flush(&mut cur, &mut cur_reminder);
    items
}

fn extract_date(s: &str) -> Option<NaiveDate> {
    // find YYYY-MM-DD anywhere in the fragment
    let b = s.as_bytes();
    let mut i = 0;
    while i + 10 <= b.len() {
        let cand = &s[i..i + 10];
        if cand.as_bytes().get(4) == Some(&b'-')
            && cand.as_bytes().get(7) == Some(&b'-')
            && NaiveDate::parse_from_str(cand, "%Y-%m-%d").is_ok()
        {
            return NaiveDate::parse_from_str(cand, "%Y-%m-%d").ok();
        }
        i += 1;
    }
    None
}

#[derive(Debug, Deserialize, Serialize, Clone)]
struct TokenFile {
    client_id: String,
    client_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    access_token: Option<String>,
}

fn load_client_config(path: &str) -> Result<(String, String)> {
    let raw = std::fs::read_to_string(path)?;
    let v: serde_json::Value = serde_json::from_str(&raw)?;
    let inner = v.get("installed").or_else(|| v.get("web")).unwrap_or(&v);
    let id = inner["client_id"].as_str().unwrap_or_default().to_string();
    let secret = inner["client_secret"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if id.is_empty() || secret.is_empty() {
        bail!("client_id/client_secret not found in {path}");
    }
    Ok((id, secret))
}

fn save_tokens(path: &str, tf: &TokenFile) -> Result<()> {
    let dir = PathBuf::from(path).parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(serde_json::to_string_pretty(tf)?.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

async fn exchange_refresh(tf: &TokenFile) -> Result<String> {
    let refresh = tf.refresh_token.as_deref().unwrap_or("");
    if refresh.is_empty() {
        bail!("no refresh_token in tokens file -- run `auth` first");
    }
    let params = [
        ("client_id", tf.client_id.as_str()),
        ("client_secret", tf.client_secret.as_str()),
        ("refresh_token", refresh),
        ("grant_type", "refresh_token"),
    ];
    let resp = reqwest::Client::new()
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await?;
    let v: serde_json::Value = resp.json().await?;
    v["access_token"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| format!("token exchange failed: {v}").into())
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn auth_cmd(client_config: &str, tokens_path: &str, port: u16) -> Result<()> {
    let (client_id, client_secret) = load_client_config(client_config)?;
    let redirect = format!("http://127.0.0.1:{port}/");
    let url = format!(
        "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&include_granted_scopes=true",
        urlenc(&client_id),
        urlenc(redirect.as_str()),
        urlenc(SCOPES)
    );
    println!("Opening browser for Google consent (calendar scope)...\n{url}");
    let _ = Command::new("xdg-open").arg(&url).spawn();
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    println!("Listening on {redirect} -- approve access in the browser...");
    let (mut stream, _) = listener.accept()?;
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf)?;
    let req = String::from_utf8_lossy(&buf[..n]).to_string();
    let code = req
        .split_whitespace()
        .nth(1)
        .and_then(|p| p.split('?').nth(1))
        .and_then(|q| {
            q.split('&')
                .find_map(|kv| kv.strip_prefix("code=").map(|c| c.to_string()))
        })
        .ok_or("no authorization code in redirect request")?;
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><body>Calendar sync authorized -- you can close this tab.</body></html>",
    );
    let params = [
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("code", code.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("grant_type", "authorization_code"),
    ];
    let resp = reqwest::Client::new()
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await?;
    let v: serde_json::Value = resp.json().await?;
    let refresh = v["refresh_token"]
        .as_str()
        .ok_or_else(|| format!("no refresh_token returned: {v}"))?
        .to_string();
    let tf = TokenFile {
        client_id,
        client_secret,
        refresh_token: Some(refresh),
        access_token: v["access_token"].as_str().map(|s| s.to_string()),
    };
    save_tokens(tokens_path, &tf)?;
    println!("Saved tokens to {tokens_path} (0600). Run `sync` next.");
    Ok(())
}

#[derive(Serialize)]
struct EventBody {
    summary: String,
    description: String,
    start: DateTime,
    end: DateTime,
    reminders: Reminders,
    #[serde(rename = "extendedProperties")]
    extended: Extended,
}
#[derive(Serialize)]
struct DateTime {
    #[serde(rename = "dateTime")]
    date_time: String,
    #[serde(rename = "timeZone")]
    time_zone: String,
}
#[derive(Serialize)]
struct Reminders {
    #[serde(rename = "useDefault")]
    use_default: bool,
    overrides: Vec<Override>,
}
#[derive(Serialize)]
struct Override {
    method: String,
    minutes: i64,
}
#[derive(Serialize)]
struct Extended {
    private: HashMap<String, String>,
}

async fn sync_cmd(
    todo_path: &str,
    calendar_id: &str,
    tokens_path: &str,
    dry_run: bool,
) -> Result<()> {
    let text = std::fs::read_to_string(todo_path)?;
    let items: Vec<TodoItem> = parse_todo(&text).into_iter().filter(|i| !i.done).collect();
    println!("{} open dated TODO item(s) in {todo_path}", items.len());

    let access = if dry_run {
        String::new()
    } else {
        let tf: TokenFile = if std::path::Path::new(tokens_path).exists() {
            serde_json::from_str(&std::fs::read_to_string(tokens_path)?)?
        } else {
            bail!("tokens file missing ({tokens_path}) -- run `auth` first");
        };
        exchange_refresh(&tf).await?
    };
    let client = reqwest::Client::new();
    let cal = urlenc(calendar_id);
    let mut failures = 0usize;

    for item in &items {
        let hash = item.hash();
        if dry_run {
            println!(
                "[dry-run] would create: [TODO] {} @ {} (hash {})",
                item.title,
                item.reminder,
                &hash[..12]
            );
            continue;
        }
        // Idempotency: search by private extended property.
        let q = format!(
            "privateExtendedProperty={}",
            urlenc(&format!("todoHash={hash}"))
        );
        let url = format!("{API}/calendars/{cal}/events?{q}&maxResults=5");
        let resp = client.get(&url).bearer_auth(&access).send().await?;
        let v: serde_json::Value = resp.json().await?;
        if let Some(arr) = v.get("items").and_then(|x| x.as_array()) {
            if !arr.is_empty() {
                println!(
                    "exists  : [TODO] {} @ {} ({})",
                    item.title,
                    item.reminder,
                    &hash[..12]
                );
                continue;
            }
        }
        let body = EventBody {
            summary: format!("[TODO] {}", item.title),
            description: format!(
                "Synced from {todo_path}\n\n{}\n\nReminder for TODO item (hash {hash}).",
                item.body
            ),
            start: DateTime {
                date_time: format!("{}T09:00:00+05:30", item.reminder),
                time_zone: TZ.to_string(),
            },
            end: DateTime {
                date_time: format!("{}T09:30:00+05:30", item.reminder),
                time_zone: TZ.to_string(),
            },
            reminders: Reminders {
                use_default: false,
                overrides: vec![
                    Override {
                        method: "email".into(),
                        minutes: 0,
                    },
                    Override {
                        method: "popup".into(),
                        minutes: 1440,
                    },
                ],
            },
            extended: Extended {
                private: HashMap::from([
                    ("todoHash".to_string(), hash.clone()),
                    ("todoSync".to_string(), "1".to_string()),
                ]),
            },
        };
        let url = format!("{API}/calendars/{cal}/events?sendUpdates=all");
        let resp = client
            .post(&url)
            .bearer_auth(&access)
            .json(&body)
            .send()
            .await?;
        if resp.status().is_success() {
            println!("created : [TODO] {} @ {}", item.title, item.reminder);
        } else {
            failures += 1;
            let txt = resp.text().await.unwrap_or_default();
            println!(
                "FAILED  : {} @ {} -> {}",
                item.title,
                item.reminder,
                &txt[..txt.len().min(300)]
            );
        }
    }
    if failures > 0 {
        bail!("{failures} event(s) failed to create");
    }
    Ok(())
}

fn arg<'a>(args: &'a [String], flag: &str, default: &'a str) -> &'a str {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .unwrap_or(default)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let home = std::env::var("HOME").unwrap_or_default();
    let default_tokens = format!("{home}/.config/misc-rust/google_tokens.json");
    let default_client = std::env::var("GOOGLE_OAUTH_CLIENT_CONFIG")
        .unwrap_or_else(|_| format!("{home}/.config/misc-rust/client_secret.json"));
    match cmd {
        "auth" => {
            let cc = arg(&args, "--client-config", &default_client);
            let tp = arg(&args, "--tokens", &default_tokens);
            let port: u16 = arg(&args, "--port", "8766").parse().unwrap_or(8766);
            auth_cmd(cc, tp, port).await
        }
        "sync" => {
            let todo = arg(&args, "--todo", "");
            if todo.is_empty() {
                bail!(
                    "usage: sync --todo PATH [--calendar-id primary] [--tokens PATH] [--dry-run]"
                );
            }
            let cal = arg(&args, "--calendar-id", "primary");
            let tp = arg(&args, "--tokens", &default_tokens);
            let dry = args.iter().any(|a| a == "--dry-run");
            sync_cmd(todo, cal, tp, dry).await
        }
        _ => {
            eprintln!("usage:\n  calendar-todo-sync auth [--client-config PATH] [--tokens PATH]\n  calendar-todo-sync sync --todo PATH [--calendar-id CAL] [--tokens PATH] [--dry-run]");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = "\
- [ ] **Pay remaining advance tax (FY2026-27)** — balance by 15-Mar-2027.
  - Reminder: **2027-03-10**
- [ ] **CAMSFinServ login failing** — OTP not accepted.
  - Reminder: **2027-02-15** (2 months from 2026-12-15)
- [ ] Undated someday item.
- [x] **Done thing**
  - Reminder: **2027-01-01**
";
    #[test]
    fn parses_dated_open_items() {
        let items = parse_todo(SAMPLE);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].reminder.to_string(), "2027-03-10");
        assert!(items[0].title.contains("advance tax"));
        assert_eq!(items[1].reminder.to_string(), "2027-02-15");
        assert!(!items[0].done && items[2].done);
    }
    #[test]
    fn hash_is_stable_and_date_sensitive() {
        let a = parse_todo(SAMPLE);
        let b = parse_todo(SAMPLE);
        assert_eq!(a[0].hash(), b[0].hash());
        assert_ne!(a[0].hash(), a[1].hash());
    }
}
