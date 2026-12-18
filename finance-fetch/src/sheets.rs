use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::SheetsConfig;
use crate::snaptrade::{AccountSnapshot, SnapTradeBundle};
use crate::{expand_home, Result};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SHEETS_API: &str = "https://sheets.googleapis.com/v4/spreadsheets";

#[derive(Deserialize)]
struct GoogleTokenFile {
    refresh_token: Option<String>,
    client_id: String,
    client_secret: String,
    token_uri: Option<String>,
}

pub struct SyncArgs {
    pub spreadsheet_id: Option<String>,
    pub google_tokens: String,
    pub dry_run: bool,
}

async fn get_access_token(client: &reqwest::Client, tokens_path: &str) -> Result<String> {
    let p = expand_home(tokens_path);
    let text =
        std::fs::read_to_string(&p).map_err(|e| format!("failed to read {}: {e}", p.display()))?;
    let tf: GoogleTokenFile = serde_json::from_str(&text)?;
    let refresh = tf
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or("no refresh_token in Google tokens.json")?;
    let uri = tf.token_uri.as_deref().unwrap_or(TOKEN_URL);
    let resp = client
        .post(uri)
        .form(&[
            ("client_id", tf.client_id.as_str()),
            ("client_secret", tf.client_secret.as_str()),
            ("refresh_token", refresh),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await?;
    let v: Value = resp.json().await?;
    v["access_token"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| format!("Google token refresh failed: {v}").into())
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

async fn sheets_get_values(
    client: &reqwest::Client,
    token: &str,
    sid: &str,
    range: &str,
) -> Result<Vec<Vec<Value>>> {
    let url = format!("{SHEETS_API}/{sid}/values/{}", urlenc(range));
    let resp = client.get(&url).bearer_auth(token).send().await?;
    let st = resp.status();
    let v: Value = resp.json().await?;
    if !st.is_success() {
        return Err(format!("GET values {range} HTTP {st}: {v}").into());
    }
    Ok(v["values"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.as_array().cloned().unwrap_or_default())
        .collect())
}

async fn sheets_batch_update_structural(
    client: &reqwest::Client,
    token: &str,
    sid: &str,
    requests: Value,
) -> Result<()> {
    let url = format!("{SHEETS_API}/{sid}:batchUpdate");
    let resp = client
        .post(&url)
        .bearer_auth(token)
        .json(&json!({ "requests": requests }))
        .send()
        .await?;
    let st = resp.status();
    let body: Value = resp.json().await?;
    if !st.is_success() {
        return Err(format!("batchUpdate HTTP {st}: {body}").into());
    }
    Ok(())
}

async fn sheets_values_batch_update(
    client: &reqwest::Client,
    token: &str,
    sid: &str,
    data: Vec<Value>,
) -> Result<()> {
    let url = format!("{SHEETS_API}/{sid}/values:batchUpdate");
    let resp = client
        .post(&url)
        .bearer_auth(token)
        .json(&json!({
            "valueInputOption": "USER_ENTERED",
            "data": data
        }))
        .send()
        .await?;
    let st = resp.status();
    let body: Value = resp.json().await?;
    if !st.is_success() {
        return Err(format!("values:batchUpdate HTTP {st}: {body}").into());
    }
    Ok(())
}

fn find_account<'a>(bundle: &'a SnapTradeBundle, needle: &str) -> Result<&'a AccountSnapshot> {
    bundle
        .accounts
        .iter()
        .find(|s| {
            let name = s.account["display_name"].as_str().unwrap_or("");
            let masked = s.account["masked_account_number"].as_str().unwrap_or("");
            name.contains(needle) || masked.contains(needle)
        })
        .ok_or_else(|| format!("SnapTrade bundle missing account matching '{needle}'").into())
}

fn pos_metrics(acct: &AccountSnapshot, ticker: &str) -> (Option<f64>, Option<f64>) {
    let arr = match acct.positions.as_array() {
        Some(a) => a,
        None => return (None, None),
    };
    for p in arr {
        let sym = p["instrument"]["symbol"]
            .as_str()
            .or_else(|| p["instrument"]["raw_symbol"].as_str())
            .unwrap_or("");
        if sym.eq_ignore_ascii_case(ticker) {
            let units = p["units"]
                .as_f64()
                .or_else(|| p["units"].as_str().and_then(|s| s.parse().ok()))
                .unwrap_or(0.0);
            let price = p["price"]
                .as_f64()
                .or_else(|| p["price"].as_str().and_then(|s| s.parse().ok()))
                .unwrap_or(0.0);
            let mv = (units * price * 100.0).round() / 100.0;
            let cb = p["cost_basis"]
                .as_f64()
                .or_else(|| p["cost_basis"].as_str().and_then(|s| s.parse().ok()))
                .map(|per_sh| (units * per_sh * 100.0).round() / 100.0);
            return (cb, Some(mv));
        }
    }
    (None, None)
}

fn cash_amount(acct: &AccountSnapshot) -> f64 {
    acct.balances["cash"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    c["amount"]
                        .as_f64()
                        .or_else(|| c["amount"].as_str().and_then(|s| s.parse().ok()))
                })
                .sum()
        })
        .unwrap_or(0.0)
}

fn net_value_amount(acct: &AccountSnapshot) -> f64 {
    acct.balances["net_value"]["amount"]
        .as_f64()
        .or_else(|| {
            acct.balances["net_value"]["amount"]
                .as_str()
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(0.0)
}

fn as_of_date_us(acct: &AccountSnapshot) -> String {
    if let Some(s) = acct.balances["data_freshness"]["as_of"].as_str() {
        if s.len() >= 10 {
            if let Ok(d) = NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d") {
                return d.format("%-m/%-d/%Y").to_string();
            }
        }
    }
    chrono::Local::now().format("%-m/%-d/%Y").to_string()
}

fn row_4col_cb_val(row: usize, cb: Option<f64>, val: Option<f64>) -> Vec<Value> {
    let cb_cell = match cb {
        Some(v) => json!(v),
        None => json!(""),
    };
    let cb_inr = match cb {
        Some(_) => json!(format!("=B{row}*GoogleFinance(\"CURRENCY:USDINR\")")),
        None => json!(""),
    };
    let val_cell = match val {
        Some(v) => json!(v),
        None => json!(""),
    };
    let val_inr = match val {
        Some(_) => json!(format!("=D{row}*GoogleFinance(\"CURRENCY:USDINR\")")),
        None => json!(""),
    };
    vec![cb_cell, cb_inr, val_cell, val_inr]
}

fn row_4col_val_only(row: usize, val: f64) -> Vec<Value> {
    vec![
        json!(""),
        json!(""),
        json!(val),
        json!(format!("=D{row}*GoogleFinance(\"CURRENCY:USDINR\")")),
    ]
}

pub async fn sync_us_equity(
    bundle: &SnapTradeBundle,
    cfg: &SheetsConfig,
    args: &SyncArgs,
) -> Result<()> {
    let mut matched: Vec<(&crate::config::SheetAccountMap, &AccountSnapshot)> =
        Vec::with_capacity(cfg.accounts.len());
    println!("\nSnapTrade -> {} mapping preview:", cfg.us_equity_tab);
    for am in &cfg.accounts {
        let acct = find_account(bundle, &am.match_id)?;
        println!(
            "  {:38} net=${:>12.2}  cash=${:.2}  date={}",
            am.summary_name,
            net_value_amount(acct),
            cash_amount(acct),
            as_of_date_us(acct)
        );
        matched.push((am, acct));
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;
    let token = get_access_token(&client, &args.google_tokens).await?;
    let sid = args
        .spreadsheet_id
        .as_deref()
        .unwrap_or(&cfg.spreadsheet_id);
    let tab = &cfg.us_equity_tab;
    let first_hdr = cfg
        .accounts
        .first()
        .map(|a| a.header_row)
        .ok_or("no accounts configured in [sheets]")?;

    let hdr_vals =
        sheets_get_values(&client, &token, sid, &format!("'{tab}'!D{first_hdr}")).await?;
    let cur_d = hdr_vals
        .first()
        .and_then(|r| r.first())
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let need_insert = !cur_d.contains("2026");
    println!("{tab}!D{first_hdr} = {cur_d:?} -> need_insert_2026_cols={need_insert}");

    if args.dry_run {
        println!("--dry-run set: stopping before writing to Google Sheets");
        return Ok(());
    }

    if need_insert {
        sheets_batch_update_structural(
            &client,
            &token,
            sid,
            json!([{
                "insertDimension": {
                    "range": {
                        "sheetId": cfg.us_equity_gid,
                        "dimension": "COLUMNS",
                        "startIndex": 1,
                        "endIndex": 5
                    },
                    "inheritFromBefore": false
                }
            }]),
        )
        .await?;
        println!("Inserted 4 columns B:E in {tab} (2025 shifted to F:I)");
    }

    let hdr_row = vec![
        json!("Cost basis 2026 (USD)"),
        json!("Cost basis 2026 (INR)"),
        json!("2026 (USD)"),
        json!("2026 (INR)"),
    ];
    let mut updates: Vec<Value> = Vec::new();

    for (am, acct) in &matched {
        updates.push(json!({
            "range": format!("'{tab}'!B{r}:E{r}", r = am.header_row),
            "values": [hdr_row.clone()]
        }));
        for pm in &am.positions {
            let (cb, mv) = pos_metrics(acct, &pm.ticker);
            updates.push(json!({
                "range": format!("'{tab}'!B{r}:E{r}", r = pm.row),
                "values": [row_4col_cb_val(pm.row, cb, mv)]
            }));
        }
        for gs in &am.group_sums {
            let refs_b: Vec<String> = gs.parts.iter().map(|p| format!("B{p}")).collect();
            let refs_d: Vec<String> = gs.parts.iter().map(|p| format!("D{p}")).collect();
            updates.push(json!({
                "range": format!("'{tab}'!B{r}:E{r}", r = gs.row),
                "values": [[
                    json!(format!("=SUM({})", refs_b.join(","))),
                    json!(format!("=B{r}*GoogleFinance(\"CURRENCY:USDINR\")", r = gs.row)),
                    json!(format!("=SUM({})", refs_d.join(","))),
                    json!(format!("=D{r}*GoogleFinance(\"CURRENCY:USDINR\")", r = gs.row)),
                ]]
            }));
        }
        if let Some(cr) = am.cash_row {
            updates.push(json!({
                "range": format!("'{tab}'!B{cr}:E{cr}"),
                "values": [row_4col_val_only(cr, cash_amount(acct))]
            }));
        }
        let start_r = am.total_sum_start_row.unwrap_or_else(|| {
            am.positions
                .iter()
                .map(|p| p.row)
                .min()
                .unwrap_or(am.total_row - 1)
        });
        let end_r = am.total_sum_end_row.unwrap_or_else(|| {
            let max_pos = am.positions.iter().map(|p| p.row).max().unwrap_or(start_r);
            am.cash_row.map(|c| c.max(max_pos)).unwrap_or(max_pos)
        });
        updates.push(json!({
            "range": format!("'{tab}'!B{tr}:E{tr}", tr = am.total_row),
            "values": [[
                json!(""),
                json!(""),
                json!(format!("=SUM(D{start_r}:D{end_r})")),
                json!(format!("=SUM(E{start_r}:E{end_r})")),
            ]]
        }));
        if let Some(ar) = am.accounts_tab_row {
            updates.push(json!({
                "range": format!("'{}'!I{ar}:J{ar}", cfg.accounts_tab),
                "values": [[
                    json!(as_of_date_us(acct)),
                    json!(format!("='{tab}'!D{tr}", tr = am.total_row)),
                ]]
            }));
        }
    }

    for sc in &cfg.static_cash {
        for r in &sc.rows {
            updates.push(json!({
                "range": format!("'{tab}'!B{row}:E{row}", row = r.row),
                "values": [row_4col_val_only(r.row, r.amount)]
            }));
        }
    }

    // Build ordered summary rows (accounts + static_cash sorted by summary_order)
    struct SumItem {
        order: usize,
        name: String,
        custodian: String,
        acct_type: String,
        usd_26: String,
        inr_26: String,
        usd_25: String,
        inr_25: String,
    }
    let mut sum_items: Vec<SumItem> = Vec::new();
    for (am, _) in &matched {
        let tr = am.total_row;
        sum_items.push(SumItem {
            order: am.summary_order,
            name: am.summary_name.clone(),
            custodian: am.custodian.clone(),
            acct_type: am.account_type.clone(),
            usd_26: format!("=D{tr}"),
            inr_26: format!("=E{tr}"),
            usd_25: format!("=H{tr}"),
            inr_25: format!("=I{tr}"),
        });
    }
    for sc in &cfg.static_cash {
        let d_sum: Vec<String> = sc.rows.iter().map(|r| format!("D{}", r.row)).collect();
        let e_sum: Vec<String> = sc.rows.iter().map(|r| format!("E{}", r.row)).collect();
        let h_sum: Vec<String> = sc.rows.iter().map(|r| format!("H{}", r.row)).collect();
        let i_sum: Vec<String> = sc.rows.iter().map(|r| format!("I{}", r.row)).collect();
        sum_items.push(SumItem {
            order: sc.summary_order,
            name: sc.summary_name.clone(),
            custodian: sc.custodian.clone(),
            acct_type: sc.account_type.clone(),
            usd_26: format!("={}", d_sum.join("+")),
            inr_26: format!("={}", e_sum.join("+")),
            usd_25: format!("={}", h_sum.join("+")),
            inr_25: format!("={}", i_sum.join("+")),
        });
    }
    sum_items.sort_by_key(|x| x.order);

    let sum26_start = 89usize;
    let sum26_first = sum26_start + 2;
    let sum26_last = sum26_first + sum_items.len() - 1;
    let sum26_tot = sum26_last + 1;
    if need_insert {
        updates.push(json!({
            "range": format!("'{tab}'!F{sum26_start}:J{sum26_tot}"),
            "values": vec![vec![json!(""), json!(""), json!(""), json!(""), json!("")]; sum_items.len() + 3]
        }));
    }
    let mut rows26: Vec<Vec<Value>> = vec![
        vec![
            json!("Portfolio Valuation Summary (2026, live SnapTrade)"),
            json!(""),
            json!(""),
            json!(""),
            json!(""),
            json!(""),
        ],
        vec![
            json!("Account / Portfolio Component"),
            json!("Custodian"),
            json!("Account Type"),
            json!("2026 Value (USD)"),
            json!("2026 Value (INR)"),
            json!("% Allocation"),
        ],
    ];
    for (idx, it) in sum_items.iter().enumerate() {
        let r = sum26_first + idx;
        rows26.push(vec![
            json!(it.name),
            json!(it.custodian),
            json!(it.acct_type),
            json!(it.usd_26),
            json!(it.inr_26),
            json!(format!("=D{r}/$D${sum26_tot}")),
        ]);
    }
    rows26.push(vec![
        json!("Total US Portfolio Valuation"),
        json!(""),
        json!(""),
        json!(format!("=SUM(D{sum26_first}:D{sum26_last})")),
        json!(format!("=SUM(E{sum26_first}:E{sum26_last})")),
        json!(format!("=SUM(F{sum26_first}:F{sum26_last})")),
    ]);
    updates.push(json!({
        "range": format!("'{tab}'!A{sum26_start}:F{sum26_tot}"),
        "values": rows26
    }));

    let sum25_start = sum26_tot + 3;
    let sum25_first = sum25_start + 2;
    let sum25_last = sum25_first + sum_items.len() - 1;
    let sum25_tot = sum25_last + 1;
    let mut rows25: Vec<Vec<Value>> = vec![
        vec![
            json!("Portfolio Valuation Summary (2025)"),
            json!(""),
            json!(""),
            json!(""),
            json!(""),
            json!(""),
        ],
        vec![
            json!("Account / Portfolio Component"),
            json!("Custodian"),
            json!("Account Type"),
            json!("2025 Value (USD)"),
            json!("2025 Value (INR)"),
            json!("% Allocation"),
        ],
    ];
    for (idx, it) in sum_items.iter().enumerate() {
        let r = sum25_first + idx;
        rows25.push(vec![
            json!(it.name),
            json!(it.custodian),
            json!(it.acct_type),
            json!(it.usd_25),
            json!(it.inr_25),
            json!(format!("=D{r}/$D${sum25_tot}")),
        ]);
    }
    rows25.push(vec![
        json!("Total US Portfolio Valuation"),
        json!(""),
        json!(""),
        json!(format!("=SUM(D{sum25_first}:D{sum25_last})")),
        json!(format!("=SUM(E{sum25_first}:E{sum25_last})")),
        json!(format!("=SUM(F{sum25_first}:F{sum25_last})")),
    ]);
    updates.push(json!({
        "range": format!("'{tab}'!A{sum25_start}:F{sum25_tot}"),
        "values": rows25
    }));

    // Fix any date strings mistakenly placed in col J instead of col I on configured rows
    for &r in &cfg.date_in_usd_fix_rows {
        let vals = sheets_get_values(
            &client,
            &token,
            sid,
            &format!("'{}'!I{r}:J{r}", cfg.accounts_tab),
        )
        .await?;
        if let Some(row_vals) = vals.first() {
            let i_val = row_vals.first().and_then(|v| v.as_str()).unwrap_or("");
            let j_val = row_vals.get(1).and_then(|v| v.as_str()).unwrap_or("");
            if i_val.is_empty() && j_val.contains('/') {
                updates.push(json!({
                    "range": format!("'{}'!I{r}:J{r}", cfg.accounts_tab),
                    "values": [[json!(j_val), json!("")]]
                }));
                println!("Fixed misplaced date in {}!J{r} -> I{r}", cfg.accounts_tab);
            }
        }
    }

    sheets_values_batch_update(&client, &token, sid, updates).await?;
    println!(
        "Updated {tab} (2026) and {} in spreadsheet.",
        cfg.accounts_tab
    );
    Ok(())
}
