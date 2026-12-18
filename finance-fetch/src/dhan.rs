use chrono::Utc;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use crate::{expand_home, load_env_file, write_env_0600, Result};

const AUTH_BASE: &str = "https://auth.dhan.co";
const API_BASE: &str = "https://api.dhan.co/v2";

pub struct DhanArgs {
    pub credentials_file: String,
    pub client_id: Option<String>,
    pub access_token: Option<String>,
    pub out_dir: Option<String>,
    pub auth_check: bool,
    pub generate_token: bool,
    pub pin: Option<String>,
    pub totp: Option<String>,
}

fn prompt_line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    let n = std::io::stdin().read_line(&mut s)?;
    if n == 0 {
        return Err("No interactive terminal: pass DHAN_PIN / DHAN_TOTP env vars".into());
    }
    Ok(s.trim().to_string())
}

pub async fn run(args: DhanArgs) -> Result<()> {
    let cred_path = expand_home(&args.credentials_file);
    let env_map = load_env_file(&cred_path);
    let mut client_id = args
        .client_id
        .or_else(|| std::env::var("DHAN_CLIENT_ID").ok())
        .or_else(|| env_map.get("DHAN_CLIENT_ID").cloned())
        .unwrap_or_default();
    let mut access_token = args
        .access_token
        .or_else(|| std::env::var("DHAN_ACCESS_TOKEN").ok())
        .or_else(|| env_map.get("DHAN_ACCESS_TOKEN").cloned())
        .unwrap_or_default();

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    if args.generate_token {
        if client_id.is_empty() {
            client_id = prompt_line("Dhan client ID: ")?;
        }
        let pin = match args.pin.or_else(|| std::env::var("DHAN_PIN").ok()) {
            Some(p) if !p.is_empty() => p,
            _ => prompt_line("Dhan PIN: ")?,
        };
        let totp = match args.totp.or_else(|| std::env::var("DHAN_TOTP").ok()) {
            Some(t) if !t.is_empty() => t,
            _ => prompt_line("Current TOTP (6 digits): ")?,
        };
        let resp = client
            .post(format!("{AUTH_BASE}/app/generateAccessToken"))
            .query(&[
                ("dhanClientId", client_id.as_str()),
                ("pin", pin.as_str()),
                ("totp", totp.as_str()),
            ])
            .send()
            .await?;
        let status = resp.status();
        let data: Value = resp.json().await?;
        if !status.is_success() {
            return Err(format!("token generation failed HTTP {status}: {data}").into());
        }
        let token = ["accessToken", "access_token", "token"]
            .iter()
            .find_map(|k| data.get(k).and_then(|v| v.as_str()))
            .ok_or_else(|| format!("no access token in response: {data}"))?
            .to_string();
        access_token = token.clone();
        let mut pairs = HashMap::new();
        pairs.insert("DHAN_CLIENT_ID".to_string(), client_id.clone());
        pairs.insert("DHAN_ACCESS_TOKEN".to_string(), token);
        write_env_0600(&cred_path, &pairs)?;
        println!("new token written to {} (0o600)", cred_path.display());
    }

    if client_id.is_empty() || access_token.is_empty() {
        return Err(format!(
            "Missing Dhan credentials. Put DHAN_CLIENT_ID and DHAN_ACCESS_TOKEN in {} (0600) or use --generate-token.",
            cred_path.display()
        )
        .into());
    }

    let prof_resp = client
        .get(format!("{API_BASE}/profile"))
        .header("access-token", &access_token)
        .header("dhanClientId", &client_id)
        .send()
        .await?;
    let prof_status = prof_resp.status();
    let profile: Value = prof_resp.json().await?;
    if !prof_status.is_success() {
        return Err(format!("profile check failed HTTP {prof_status}: {profile}").into());
    }
    if let Some(val) = profile.get("tokenValidity").and_then(|v| v.as_str()) {
        println!("profile OK; tokenValidity: {val}");
    } else {
        println!("profile status: {:?}", profile.get("status"));
    }
    if args.auth_check {
        println!("auth OK");
        return Ok(());
    }

    let out_dir_str = args
        .out_dir
        .ok_or("--out is required unless --auth-check is given")?;
    let out_dir = expand_home(&out_dir_str);
    std::fs::create_dir_all(&out_dir)?;
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");

    let mut wrote = 0;
    for (name, ep) in [
        ("holdings", "/holdings"),
        ("positions", "/positions"),
        ("fundlimit", "/fundlimit"),
    ] {
        let resp = client
            .get(format!("{API_BASE}{ep}"))
            .header("access-token", &access_token)
            .header("client-id", &client_id)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send()
            .await?;
        let st = resp.status();
        let body: Value = resp.json().await?;
        if !st.is_success() {
            eprintln!("{name}: HTTP {st} {body}");
            continue;
        }
        let path: std::path::PathBuf =
            Path::new(&out_dir).join(format!("dhan-{name}-{stamp}.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&body)?)?;
        let count = body
            .get("data")
            .unwrap_or(&body)
            .as_array()
            .map(|a| a.len())
            .or_else(|| {
                body.get("data")
                    .unwrap_or(&body)
                    .as_object()
                    .map(|o| o.len())
            })
            .unwrap_or(0);
        println!("{name}: {count} records -> {}", path.display());
        wrote += 1;
    }
    if wrote == 0 {
        return Err("all Dhan endpoints failed".into());
    }
    Ok(())
}
