use serde::Deserialize;
use std::path::Path;

use crate::{expand_home, Result};

#[derive(Debug, Default, Deserialize)]
pub struct FinanceConfig {
    pub snaptrade: Option<SnapTradeSection>,
    pub google: Option<GoogleSection>,
    pub sort_downloads: Option<SortDownloadsSection>,
    pub sheets: Option<SheetsConfig>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SnapTradeSection {
    pub tokens_toml: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct GoogleSection {
    pub tokens_json: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SortDownloadsSection {
    pub ally_dir: Option<String>,
    pub xoom_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SheetsConfig {
    pub spreadsheet_id: String,
    pub us_equity_tab: String,
    pub us_equity_gid: i64,
    pub accounts_tab: String,
    #[serde(default)]
    pub date_in_usd_fix_rows: Vec<usize>,
    pub accounts: Vec<SheetAccountMap>,
    #[serde(default)]
    pub static_cash: Vec<StaticCashMap>,
}

#[derive(Debug, Deserialize)]
pub struct SheetAccountMap {
    pub match_id: String,
    pub summary_name: String,
    pub custodian: String,
    pub account_type: String,
    pub summary_order: usize,
    pub header_row: usize,
    pub total_row: usize,
    pub total_sum_start_row: Option<usize>,
    pub total_sum_end_row: Option<usize>,
    pub cash_row: Option<usize>,
    pub accounts_tab_row: Option<usize>,
    pub positions: Vec<PositionRowMap>,
    #[serde(default)]
    pub group_sums: Vec<GroupSumMap>,
}

#[derive(Debug, Deserialize)]
pub struct PositionRowMap {
    pub ticker: String,
    pub row: usize,
}

#[derive(Debug, Deserialize)]
pub struct GroupSumMap {
    pub row: usize,
    pub parts: Vec<usize>,
}

#[derive(Debug, Deserialize)]
pub struct StaticCashMap {
    pub summary_name: String,
    pub custodian: String,
    pub account_type: String,
    pub summary_order: usize,
    pub rows: Vec<StaticCashRow>,
}

#[derive(Debug, Deserialize)]
pub struct StaticCashRow {
    pub row: usize,
    pub amount: f64,
}

pub fn load_config(path: Option<&str>) -> Result<FinanceConfig> {
    let resolved = path
        .map(expand_home)
        .or_else(|| {
            std::env::var("FINANCE_FETCH_CONFIG")
                .ok()
                .map(|s| expand_home(&s))
        })
        .unwrap_or_else(|| expand_home("~/.config/finance-fetch/config.toml"));
    if !Path::new(&resolved).exists() {
        if path.is_some() {
            return Err(format!("config file not found: {}", resolved.display()).into());
        }
        return Ok(FinanceConfig::default());
    }
    let text = std::fs::read_to_string(&resolved)
        .map_err(|e| format!("failed to read {}: {e}", resolved.display()))?;
    Ok(toml::from_str(&text)?)
}
