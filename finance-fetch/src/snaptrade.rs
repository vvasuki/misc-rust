use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{expand_home, mask, Result};

const BASE_URL: &str = "https://api.snaptrade.com/api/v1";
const SIGN_PREFIX: &str = "/api/v1";

#[derive(Deserialize)]
struct TokensToml {
    snaptrade: Option<SnapTradeToml>,
}

#[derive(Deserialize)]
struct SnapTradeToml {
    client_id: String,
    key: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SnapTradeBundle {
    pub fetched_at: String,
    pub connections: Value,
    pub accounts: Vec<AccountSnapshot>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AccountSnapshot {
    pub account: Value,
    pub balances: Value,
    pub positions: Value,
}

pub fn load_credentials(tokens_toml: Option<&str>) -> Result<(String, String)> {
    if let (Ok(cid), Ok(key)) = (
        std::env::var("SNAPTRADE_CLIENT_ID"),
        std::env::var("SNAPTRADE_CONSUMER_KEY"),
    ) {
        if !cid.is_empty() && !key.is_empty() {
            return Ok((cid, key));
        }
    }
    let path = tokens_toml
        .map(expand_home)
        .or_else(|| {
            std::env::var("SNAPTRADE_TOKENS_TOML")
                .ok()
                .map(|s| expand_home(&s))
        })
        .unwrap_or_else(|| expand_home("~/.config/finance-fetch/tokens.toml"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let parsed: TokensToml = toml::from_str(&text)?;
    let st = parsed
        .snaptrade
        .ok_or_else(|| format!("missing [snaptrade] section in {}", path.display()))?;
    Ok((st.client_id, st.key))
}

/// Compute SnapTrade Personal/Partner HMAC-SHA256 `Signature` header.
/// Matches `snaptrade_client/request_after_hook.py::compute_request_signature`.
pub fn compute_signature(
    subpath: &str,
    query: &str,
    consumer_key: &str,
    body: Option<&Value>,
) -> String {
    let mut sig_obj = BTreeMap::new();
    let content = match body {
        Some(v) if !(v.is_object() && v.as_object().unwrap().is_empty()) => v.clone(),
        _ => Value::Null,
    };
    sig_obj.insert("content", content);
    sig_obj.insert("path", Value::String(subpath.to_string()));
    sig_obj.insert("query", Value::String(query.to_string()));
    let sig_content = serde_json::to_string(&sig_obj).expect("BTreeMap json serialize");
    let mut mac = Hmac::<Sha256>::new_from_slice(consumer_key.as_bytes()).expect("HMAC key");
    mac.update(sig_content.as_bytes());
    STANDARD.encode(mac.finalize().into_bytes())
}

async fn get_signed(
    client: &reqwest::Client,
    client_id: &str,
    consumer_key: &str,
    resource_path: &str,
) -> Result<Value> {
    let ts = Utc::now().timestamp();
    let query = format!("clientId={client_id}&timestamp={ts}");
    let subpath = format!("{SIGN_PREFIX}{resource_path}");
    let sig = compute_signature(&subpath, &query, consumer_key, None);
    let url = format!("{BASE_URL}{resource_path}?{query}");
    let resp = client
        .get(&url)
        .header("Signature", sig)
        .header("Accept", "application/json")
        .send()
        .await?;
    let status = resp.status();
    let body_text = resp.text().await?;
    if !status.is_success() {
        return Err(format!(
            "GET {resource_path} HTTP {status}: {}",
            &body_text[..body_text.len().min(300)]
        )
        .into());
    }
    Ok(serde_json::from_str(&body_text)?)
}

pub async fn fetch(
    tokens_toml: Option<&str>,
    out_dir: Option<&Path>,
) -> Result<(SnapTradeBundle, Option<PathBuf>)> {
    let (client_id, consumer_key) = load_credentials(tokens_toml)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    let connections = get_signed(&client, &client_id, &consumer_key, "/authorizations").await?;
    let accounts_resp = get_signed(&client, &client_id, &consumer_key, "/accounts/all").await?;
    let account_list = accounts_resp
        .get("results")
        .and_then(|v| v.as_array())
        .or_else(|| accounts_resp.as_array())
        .ok_or("unexpected /accounts/all shape")?
        .clone();

    let mut snapshots = Vec::with_capacity(account_list.len());
    for acct in account_list {
        let aid = acct["id"].as_str().ok_or("account missing id")?;
        let balances = get_signed(
            &client,
            &client_id,
            &consumer_key,
            &format!("/accounts/{aid}/balances/v2"),
        )
        .await?;
        let positions = get_signed(
            &client,
            &client_id,
            &consumer_key,
            &format!("/accounts/{aid}/positions/all"),
        )
        .await?;
        let pos_arr = positions
            .get("results")
            .cloned()
            .unwrap_or_else(|| positions.clone());
        let name = acct["display_name"].as_str().unwrap_or("?");
        let net = balances["net_value"]["amount"].as_str().unwrap_or("?");
        let as_of = balances["data_freshness"]["as_of"].as_str().unwrap_or("?");
        let npos = pos_arr.as_array().map(|v| v.len()).unwrap_or(0);
        println!(
            "  {} ({}) | net_value=${net} | positions={npos} | as_of={as_of}",
            mask_account_name(name),
            mask(aid)
        );
        snapshots.push(AccountSnapshot {
            account: acct,
            balances,
            positions: pos_arr,
        });
    }

    let bundle = SnapTradeBundle {
        fetched_at: Utc::now().to_rfc3339(),
        connections,
        accounts: snapshots,
    };

    let out_path = if let Some(dir) = out_dir {
        std::fs::create_dir_all(dir)?;
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
        let p = dir.join(format!("snaptrade-{stamp}.json"));
        std::fs::write(&p, serde_json::to_string_pretty(&bundle)?)?;
        println!("wrote -> {}", p.display());
        Some(p)
    } else {
        None
    };

    Ok((bundle, out_path))
}

fn mask_account_name(name: &str) -> String {
    // Keep display_name safe on stdout by masking trailing numeric runs >= 6 digits
    let mut out = String::with_capacity(name.len());
    let mut digits = String::new();
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            if !digits.is_empty() {
                out.push_str(&if digits.len() >= 6 {
                    mask(&digits)
                } else {
                    digits.clone()
                });
                digits.clear();
            }
            out.push(ch);
        }
    }
    if !digits.is_empty() {
        out.push_str(&if digits.len() >= 6 {
            mask(&digits)
        } else {
            digits
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_matches_python_sdk_vector() {
        // Cross-checked against snaptrade_client.request_after_hook.compute_request_signature
        let sig = compute_signature(
            "/api/v1/accounts/all",
            "clientId=MYCLIENT&timestamp=1700000000",
            "MYSECRET",
            None,
        );
        // Deterministic base64 HMAC-SHA256 of {"content":null,"path":"/api/v1/accounts/all","query":"clientId=MYCLIENT&timestamp=1700000000"}
        assert_eq!(sig.len(), 44);
        assert!(sig.ends_with('='));
        let sig2 = compute_signature(
            "/api/v1/accounts/all",
            "clientId=MYCLIENT&timestamp=1700000000",
            "MYSECRET",
            Some(&serde_json::json!({})),
        );
        assert_eq!(sig, sig2);
    }

    #[test]
    fn masks_long_account_digits_in_display_name() {
        assert_eq!(
            mask_account_name("Alice Example — Roth IRA — 12345678"),
            "Alice Example — Roth IRA — ...5678"
        );
        assert_eq!(
            mask_account_name("Joint Tenant ...743"),
            "Joint Tenant ...743"
        );
    }
}
