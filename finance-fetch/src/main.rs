//! finance-fetch: reusable Rust CLI for personal-finance APIs, download filing,
//! and syncing SnapTrade (Vanguard + Schwab) holdings to Google Sheets.

mod config;
mod dhan;
mod sheets;
mod simplefin;
mod snaptrade;
mod sort_downloads;
mod teller;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn expand_home(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(h) = std::env::var("HOME") {
            return PathBuf::from(h).join(rest);
        }
    }
    PathBuf::from(p)
}

pub fn mask(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > 4 {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("...{tail}")
    } else {
        "***".to_string()
    }
}

pub fn load_env_file(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            map.insert(k.trim().to_string(), val);
        }
    }
    map
}

pub fn write_env_0600(path: &Path, pairs: &HashMap<String, String>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut keys: Vec<&String> = pairs.keys().collect();
    keys.sort();
    let mut buf = String::new();
    for k in keys {
        buf.push_str(&format!("{k}={}\n", pairs[k]));
    }
    std::fs::write(path, buf)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn usage() -> ! {
    eprintln!(
        "finance-fetch — personal-finance fetch & sheet-sync CLI\n\n\
         Subcommands:\n\
           snaptrade [--config PATH] [--tokens-toml PATH] [--out DIR] [--update-sheet] [--dry-run]\n\
           sync-us-equity --input JSON [--config PATH] [--google-tokens PATH] [--spreadsheet-id ID] [--dry-run]\n\
           dhan [--credentials-file PATH] [--out DIR] [--auth-check] [--generate-token]\n\
           simplefin [--env-file PATH] [--setup-token TOK] [--claim-only] [--out DIR]\n\
           teller [--env-file PATH] [--access-token TOK] [--out DIR] [--transactions]\n\
           sort-downloads --provider ally|xoom [--config PATH] [--out-dir DIR] [FILES...]"
    );
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    if let Err(e) = real_main().await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn real_main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        usage();
    };
    let rest = &args[1..];

    match cmd {
        "snaptrade" => {
            let mut config_path: Option<String> = None;
            let mut tokens_toml: Option<String> = None;
            let mut out_dir: Option<String> = None;
            let mut update_sheet = false;
            let mut dry_run = false;
            let mut google_tokens: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--config" => {
                        i += 1;
                        config_path = rest.get(i).cloned();
                    }
                    "--tokens-toml" => {
                        i += 1;
                        tokens_toml = rest.get(i).cloned();
                    }
                    "--out" => {
                        i += 1;
                        out_dir = rest.get(i).cloned();
                    }
                    "--google-tokens" => {
                        i += 1;
                        google_tokens = rest.get(i).cloned();
                    }
                    "--update-sheet" => update_sheet = true,
                    "--dry-run" => dry_run = true,
                    "-h" | "--help" => usage(),
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let cfg = config::load_config(config_path.as_deref())?;
            let effective_tokens =
                tokens_toml.or_else(|| cfg.snaptrade.as_ref().and_then(|s| s.tokens_toml.clone()));
            let out_pb = out_dir.as_deref().map(expand_home);
            let (bundle, _) =
                snaptrade::fetch(effective_tokens.as_deref(), out_pb.as_deref()).await?;
            if update_sheet {
                let sheets_cfg = cfg
                    .sheets
                    .as_ref()
                    .ok_or("[sheets] section missing in config.toml (--config)")?;
                let gtok = google_tokens
                    .or_else(|| cfg.google.as_ref().and_then(|g| g.tokens_json.clone()))
                    .unwrap_or_else(|| "~/.config/finance-fetch/google_tokens.json".to_string());
                let sa = sheets::SyncArgs {
                    spreadsheet_id: None,
                    google_tokens: gtok,
                    dry_run,
                };
                sheets::sync_us_equity(&bundle, sheets_cfg, &sa).await?;
            }
        }
        "sync-us-equity" => {
            let mut input: Option<String> = None;
            let mut config_path: Option<String> = None;
            let mut google_tokens: Option<String> = None;
            let mut spreadsheet_id: Option<String> = None;
            let mut dry_run = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--input" => {
                        i += 1;
                        input = rest.get(i).cloned();
                    }
                    "--config" => {
                        i += 1;
                        config_path = rest.get(i).cloned();
                    }
                    "--google-tokens" => {
                        i += 1;
                        google_tokens = rest.get(i).cloned();
                    }
                    "--spreadsheet-id" => {
                        i += 1;
                        spreadsheet_id = rest.get(i).cloned();
                    }
                    "--dry-run" => dry_run = true,
                    "-h" | "--help" => usage(),
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let cfg = config::load_config(config_path.as_deref())?;
            let sheets_cfg = cfg
                .sheets
                .as_ref()
                .ok_or("[sheets] section missing in config.toml (--config)")?;
            let in_path = expand_home(&input.ok_or("--input is required")?);
            let text = std::fs::read_to_string(&in_path)?;
            let bundle: snaptrade::SnapTradeBundle = serde_json::from_str(&text)?;
            let gtok = google_tokens
                .or_else(|| cfg.google.as_ref().and_then(|g| g.tokens_json.clone()))
                .unwrap_or_else(|| "~/.config/finance-fetch/google_tokens.json".to_string());
            let sa = sheets::SyncArgs {
                spreadsheet_id,
                google_tokens: gtok,
                dry_run,
            };
            sheets::sync_us_equity(&bundle, sheets_cfg, &sa).await?;
        }
        "dhan" => {
            let mut da = dhan::DhanArgs {
                credentials_file: std::env::var("DHAN_ENV_FILE")
                    .unwrap_or_else(|_| "~/.config/money/dhan.env".to_string()),
                client_id: None,
                access_token: None,
                out_dir: None,
                auth_check: false,
                generate_token: false,
                pin: None,
                totp: None,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--credentials-file" => {
                        i += 1;
                        if let Some(v) = rest.get(i) {
                            da.credentials_file = v.clone();
                        }
                    }
                    "--client-id" => {
                        i += 1;
                        da.client_id = rest.get(i).cloned();
                    }
                    "--access-token" => {
                        i += 1;
                        da.access_token = rest.get(i).cloned();
                    }
                    "--out" => {
                        i += 1;
                        da.out_dir = rest.get(i).cloned();
                    }
                    "--pin" => {
                        i += 1;
                        da.pin = rest.get(i).cloned();
                    }
                    "--totp" => {
                        i += 1;
                        da.totp = rest.get(i).cloned();
                    }
                    "--auth-check" => da.auth_check = true,
                    "--generate-token" => da.generate_token = true,
                    "-h" | "--help" => usage(),
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            dhan::run(da).await?;
        }
        "simplefin" => {
            let mut sa = simplefin::SimplefinArgs {
                env_file: "~/.config/money/simplefin.env".to_string(),
                setup_token: None,
                claim_only: false,
                out_dir: None,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--env-file" => {
                        i += 1;
                        if let Some(v) = rest.get(i) {
                            sa.env_file = v.clone();
                        }
                    }
                    "--setup-token" => {
                        i += 1;
                        sa.setup_token = rest.get(i).cloned();
                    }
                    "--out" => {
                        i += 1;
                        sa.out_dir = rest.get(i).cloned();
                    }
                    "--claim-only" => sa.claim_only = true,
                    "-h" | "--help" => usage(),
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            simplefin::run(sa).await?;
        }
        "teller" => {
            let mut ta = teller::TellerArgs {
                env_file: "~/.config/money/teller.env".to_string(),
                access_token: None,
                out_dir: None,
                transactions: false,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--env-file" => {
                        i += 1;
                        if let Some(v) = rest.get(i) {
                            ta.env_file = v.clone();
                        }
                    }
                    "--access-token" => {
                        i += 1;
                        ta.access_token = rest.get(i).cloned();
                    }
                    "--out" => {
                        i += 1;
                        ta.out_dir = rest.get(i).cloned();
                    }
                    "--transactions" => ta.transactions = true,
                    "-h" | "--help" => usage(),
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            teller::run(ta).await?;
        }
        "sort-downloads" => {
            let mut provider: Option<String> = None;
            let mut config_path: Option<String> = None;
            let mut out_dir: Option<String> = None;
            let mut files: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--provider" => {
                        i += 1;
                        provider = rest.get(i).cloned();
                    }
                    "--config" => {
                        i += 1;
                        config_path = rest.get(i).cloned();
                    }
                    "--out-dir" => {
                        i += 1;
                        out_dir = rest.get(i).cloned();
                    }
                    "-h" | "--help" => usage(),
                    other if !other.starts_with('-') => files.push(other.to_string()),
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let p = provider.ok_or("--provider ally|xoom is required")?;
            let cfg = config::load_config(config_path.as_deref())?;
            let effective_dir = out_dir.or_else(|| {
                cfg.sort_downloads.as_ref().and_then(|sd| match p.as_str() {
                    "ally" => sd.ally_dir.clone(),
                    "xoom" => sd.xoom_dir.clone(),
                    _ => None,
                })
            });
            sort_downloads::run(&p, &files, effective_dir.as_deref())?;
        }
        "-h" | "--help" | "help" => usage(),
        other => return Err(format!("unknown subcommand: {other}").into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_keeps_last_4() {
        assert_eq!(mask("12345678"), "...5678");
        assert_eq!(mask("999"), "***");
    }
}
