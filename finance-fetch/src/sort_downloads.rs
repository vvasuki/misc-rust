use std::path::{Path, PathBuf};

use crate::{expand_home, Result};

pub fn target_filename(provider: &str, base: &str) -> Result<String> {
    let ext = Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| match provider {
            "ally" => ".pdf".to_string(),
            _ => ".csv".to_string(),
        });
    if let Some((yyyy, mm)) = extract_year_month(base) {
        return Ok(match provider {
            "ally" => format!("{yyyy}_{mm}_statement{ext}"),
            "xoom" => format!("{yyyy}_{mm}_xoom_activity{ext}"),
            other => return Err(format!("unsupported provider: {other}").into()),
        });
    }
    Ok(base.to_string())
}

pub fn extract_year_month(s: &str) -> Option<(String, String)> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len().saturating_sub(6) {
        if bytes[i] == b'2'
            && bytes[i + 1] == b'0'
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && (bytes[i + 4] == b'-' || bytes[i + 4] == b'_')
            && bytes[i + 5].is_ascii_digit()
            && bytes[i + 6].is_ascii_digit()
        {
            let mm: u32 = std::str::from_utf8(&bytes[i + 5..i + 7])
                .ok()?
                .parse()
                .ok()?;
            if (1..=12).contains(&mm) {
                let yyyy = std::str::from_utf8(&bytes[i..i + 4]).ok()?.to_string();
                let mm_s = std::str::from_utf8(&bytes[i + 5..i + 7]).ok()?.to_string();
                return Some((yyyy, mm_s));
            }
        }
    }
    None
}

pub fn run(provider: &str, files: &[String], dest_override: Option<&str>) -> Result<()> {
    let trade_dir: PathBuf = match dest_override {
        Some(d) => expand_home(d),
        None => match provider {
            "ally" => expand_home(
                &std::env::var("FINANCE_ALLY_DIR")
                    .unwrap_or_else(|_| "~/Documents/trade/ally".to_string()),
            ),
            "xoom" => expand_home(
                &std::env::var("FINANCE_XOOM_DIR")
                    .unwrap_or_else(|_| "~/Documents/trade/xoom".to_string()),
            ),
            other => {
                return Err(
                    format!("unsupported provider '{other}' (expected ally or xoom)").into(),
                )
            }
        },
    };
    std::fs::create_dir_all(&trade_dir)?;

    let mut targets: Vec<PathBuf> = if files.is_empty() {
        let dl = expand_home("~/Downloads");
        let mut found = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dl) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_lowercase();
                let matches = match provider {
                    "ally" => name.contains("ally") && name.ends_with(".pdf"),
                    "xoom" => name.contains("xoom"),
                    _ => false,
                };
                if matches {
                    found.push(ent.path());
                }
            }
        }
        found.sort();
        found
    } else {
        files.iter().map(|s| expand_home(s)).collect()
    };

    if targets.is_empty() {
        println!("no matching {provider} files found to sort");
        return Ok(());
    }

    for src in targets.drain(..) {
        let base = src
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("bad filename: {}", src.display()))?;
        let dest_name = target_filename(provider, base)?;
        let dest = trade_dir.join(dest_name);
        if std::fs::rename(&src, &dest).is_err() {
            std::fs::copy(&src, &dest)?;
            std::fs::remove_file(&src)?;
        }
        println!("filed -> {}", dest.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_ally_and_xoom_filenames() {
        assert_eq!(
            target_filename("ally", "Ally_2026-03_statement.pdf").unwrap(),
            "2026_03_statement.pdf"
        );
        assert_eq!(
            target_filename("xoom", "xoom_2026_11_activity.csv").unwrap(),
            "2026_11_xoom_activity.csv"
        );
        assert_eq!(
            target_filename("ally", "statement.pdf").unwrap(),
            "statement.pdf"
        );
    }
}
