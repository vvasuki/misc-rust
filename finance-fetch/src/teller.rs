use chrono::Utc;
use serde_json::{json, Value};
use std::collections::BTreeMap;

use crate::{expand_home, load_env_file, mask, Result};

const API: &str = "https://api.teller.io";

pub struct TellerArgs {
    pub env_file: String,
    pub access_token: Option<String>,
    pub out_dir: Option<String>,
    pub transactions: bool,
}

pub async fn run(args: TellerArgs) -> Result<()> {
    let env_path = expand_home(&args.env_file);
    let env_map = load_env_file(&env_path);
    let token = args
        .access_token
        .or_else(|| std::env::var("TELLER_ACCESS_TOKEN").ok())
        .or_else(|| env_map.get("TELLER_ACCESS_TOKEN").cloned())
        .ok_or_else(|| {
            format!(
                "Missing TELLER_ACCESS_TOKEN in {} or env",
                env_path.display()
            )
        })?;
    let out_dir_str = args.out_dir.ok_or("--out is required")?;
    let out_dir = expand_home(&out_dir_str);
    std::fs::create_dir_all(&out_dir)?;

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    let resp = client
        .get(format!("{API}/accounts"))
        .basic_auth(&token, Some(""))
        .send()
        .await?;
    let st = resp.status();
    let accounts: Value = resp.json().await?;
    if !st.is_success() {
        return Err(format!("GET /accounts HTTP {st}: {accounts}").into());
    }

    let mut balances: BTreeMap<String, Value> = BTreeMap::new();
    let mut transactions: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(arr) = accounts.as_array() {
        for a in arr {
            let aid = match a.get("id").and_then(|v| v.as_str()) {
                Some(s) => s,
                None => continue,
            };
            let bal_r = client
                .get(format!("{API}/accounts/{aid}/balances"))
                .basic_auth(&token, Some(""))
                .send()
                .await?;
            if bal_r.status().is_success() {
                balances.insert(aid.to_string(), bal_r.json().await?);
            }
            let inst = a["institution"]["name"].as_str().unwrap_or("?");
            let tail = a["last_four"].as_str().unwrap_or(aid);
            let atype = a["type"].as_str().unwrap_or("?");
            let subtype = a["subtype"].as_str().unwrap_or("?");
            let avail = balances
                .get(aid)
                .and_then(|b| b.get("available"))
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            println!(
                "{inst} | acct {} | type={atype}/{subtype} | balance={avail}",
                mask(tail)
            );
            if args.transactions {
                let tx_r = client
                    .get(format!("{API}/accounts/{aid}/transactions"))
                    .basic_auth(&token, Some(""))
                    .send()
                    .await?;
                if tx_r.status().is_success() {
                    transactions.insert(aid.to_string(), tx_r.json().await?);
                }
            }
        }
    }

    let payload = json!({
        "accounts": accounts,
        "balances": balances,
        "transactions": transactions,
    });
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let out_path = out_dir.join(format!("teller-accounts-{stamp}.json"));
    std::fs::write(&out_path, serde_json::to_string_pretty(&payload)?)?;
    println!("-> {}", out_path.display());
    Ok(())
}
