use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use serde_json::Value;

use crate::{expand_home, load_env_file, mask, write_env_0600, Result};

pub struct SimplefinArgs {
    pub env_file: String,
    pub setup_token: Option<String>,
    pub claim_only: bool,
    pub out_dir: Option<String>,
}

pub async fn run(args: SimplefinArgs) -> Result<()> {
    let env_path = expand_home(&args.env_file);
    let mut env_map = load_env_file(&env_path);
    let mut access_url = env_map
        .get("SIMPLEFIN_ACCESS_URL")
        .cloned()
        .or_else(|| std::env::var("SIMPLEFIN_ACCESS_URL").ok())
        .unwrap_or_default();
    let setup_token = args
        .setup_token
        .or_else(|| env_map.get("SIMPLEFIN_SETUP_TOKEN").cloned())
        .or_else(|| std::env::var("SIMPLEFIN_SETUP_TOKEN").ok())
        .unwrap_or_default();

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    if access_url.is_empty() {
        if setup_token.is_empty() {
            return Err(format!(
                "No SIMPLEFIN_ACCESS_URL or SIMPLEFIN_SETUP_TOKEN. Put it in {} (0600).",
                env_path.display()
            )
            .into());
        }
        let claim_bytes = STANDARD
            .decode(setup_token.trim())
            .map_err(|e| format!("setup token is not valid base64: {e}"))?;
        let claim_url = String::from_utf8(claim_bytes)?;
        let resp = client.post(&claim_url).send().await?;
        let st = resp.status();
        let body = resp.text().await?;
        if !st.is_success() {
            return Err(format!("SimpleFIN claim HTTP {st}: {body}").into());
        }
        access_url = body.trim().to_string();
        env_map.insert("SIMPLEFIN_ACCESS_URL".to_string(), access_url.clone());
        write_env_0600(&env_path, &env_map)?;
        println!(
            "claimed SimpleFIN Access URL -> {} (0o600)",
            env_path.display()
        );
    }

    if args.claim_only {
        return Ok(());
    }
    let out_dir_str = args
        .out_dir
        .ok_or("--out is required unless --claim-only is given")?;
    let out_dir = expand_home(&out_dir_str);
    std::fs::create_dir_all(&out_dir)?;

    let url = format!("{}/accounts", access_url.trim_end_matches('/'));
    let resp = client.get(&url).send().await?;
    let st = resp.status();
    let data: Value = resp.json().await?;
    if !st.is_success() {
        return Err(format!("SimpleFIN GET /accounts HTTP {st}: {data}").into());
    }

    if let Some(accts) = data.get("accounts").and_then(|v| v.as_array()) {
        for a in accts {
            let org = a["org"]["name"].as_str().unwrap_or("?");
            let id = a["id"].as_str().unwrap_or("");
            let name = a["name"].as_str().unwrap_or("?");
            let bal = a["balance"].as_str().unwrap_or("?");
            let cur = a["currency"].as_str().unwrap_or("");
            println!("{org} | acct {} ({name}) | balance={bal} {cur}", mask(id));
        }
    }

    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let out_path = out_dir.join(format!("simplefin-accounts-{stamp}.json"));
    std::fs::write(&out_path, serde_json::to_string_pretty(&data)?)?;
    println!("-> {}", out_path.display());
    Ok(())
}
