//! cpu-table: "what's grinding the CPU?" as a Markdown table, with an
//! extra column linking each top process to the LLM session that spawned it.
//!
//! Method (see the `session-attribution` skill):
//!   1. Two-sample /proc snapshot -> instantaneous %CPU, RSS, ppid chains.
//!   2. Walk ancestors: opencode-pty daemon => OpenCode session shell job;
//!      .agy-pin.* pinned worker => session that launched the worker;
//!      PPID=1 => ORPHAN; VS Code/Chrome/etc. => desktop app (no session).
//!   3. For session jobs, search ~/.local/share/opencode/opencode.db
//!      (session_v2 + session_part) for the job's most distinctive cmdline
//!      token within +-10 min of the process start, via the sqlite3 CLI.
//!      The invoking session itself is detected (search for this binary's
//!      name in the last 10 min) and excluded from its own results.
//!
//! Usage: cpu-table [--top N] [--db PATH] [--sample-ms N] [--query-timeout N]
//!                  [--exclude-session ses_ID]

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
struct Proc {
    pid: u32,
    ppid: u32,
    comm: String,
    cmdline: String,
    args: Vec<String>,
    rss_kb: u64,
    ticks: u64, // utime + stime
    start_epoch: i64,
    state: String,
}

fn hz() -> u64 {
    Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(100)
}

fn btime() -> i64 {
    std::fs::read_to_string("/proc/stat")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse().ok()))
        .unwrap_or(0)
}

fn read_proc(pid: u32, hz: u64, btime: i64) -> Option<Proc> {
    let base = format!("/proc/{pid}");
    let stat = std::fs::read_to_string(format!("{base}/stat")).ok()?;
    let lparen = stat.find('(')?;
    let rparen = stat.rfind(')')?;
    let comm = stat[lparen + 1..rparen].to_string();
    let rest: Vec<&str> = stat[rparen + 2..].split_whitespace().collect();
    if rest.len() < 20 {
        return None;
    }
    let state = rest[0].to_string();
    let ppid: u32 = rest[1].parse().ok()?;
    let utime: u64 = rest[11].parse().ok()?;
    let stime: u64 = rest[12].parse().ok()?;
    let starttime: u64 = rest[19].parse().ok()?;
    let rss_kb = std::fs::read_to_string(format!("{base}/status"))
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("VmRSS:")
                    .and_then(|v| v.trim().trim_end_matches(" kB").parse().ok())
            })
        })
        .unwrap_or(0);
    let raw = std::fs::read(format!("{base}/cmdline")).unwrap_or_default();
    let args: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    Some(Proc {
        pid,
        ppid,
        cmdline: if args.is_empty() {
            format!("[{comm}]")
        } else {
            args.join(" ")
        },
        args,
        comm,
        rss_kb,
        ticks: utime + stime,
        start_epoch: btime + (starttime / hz) as i64,
        state,
    })
}

fn snapshot(hz: u64, btime: i64) -> HashMap<u32, Proc> {
    let mut map = HashMap::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            if let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() {
                if let Some(p) = read_proc(pid, hz, btime) {
                    map.insert(pid, p);
                }
            }
        }
    }
    map
}

/// Most distinctive searchable token from a cmdline: a script/data filename
/// basename if present, else the longest "identifier-ish" word.
fn distinctive_token(args: &[String]) -> Option<String> {
    const EXT: [&str; 8] = [".py", ".md", ".txt", ".toml", ".rs", ".sh", ".pdf", ".json"];
    let mut best_file: Option<String> = None;
    let mut best_word: Option<String> = None;
    for a in args.iter().skip(1) {
        if EXT.iter().any(|e| a.ends_with(e)) && a.len() >= 8 {
            let base = a.rsplit('/').next().unwrap_or(a);
            if best_file.as_ref().map(|b| b.len()).unwrap_or(0) < base.len() {
                best_file = Some(base.to_string());
            }
        }
        for w in a.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.') {
            if w.len() >= 12 && (w.contains('_') || w.contains('.')) {
                if best_word.as_ref().map(|b| b.len()).unwrap_or(0) < w.len() {
                    best_word = Some(w.to_string());
                }
            }
        }
    }
    best_file.or(best_word)
}

fn sql_escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn run_sqlite(db: &str, sql: &str, timeout: Duration) -> Option<String> {
    let mut child: Child = Command::new("sqlite3")
        .args(["-noheader", "-separator", "\t", db, sql])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let mut out = String::new();
                if let Some(mut so) = child.stdout.take() {
                    let _ = so.read_to_string(&mut out);
                }
                return Some(out);
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Search session_part for `token` within [center-600, center+600]s.
/// Returns (session_id, "title (agent)") of the newest hit, or
/// ("—", status text) when unattributed/timed out.
fn lookup_session(
    db: &str,
    token: &str,
    center_epoch: i64,
    exclude: Option<&str>,
    timeout: Duration,
) -> (String, String) {
    let t1 = (center_epoch - 600) * 1000;
    let t2 = (center_epoch + 600) * 1000;
    let excl = exclude
        .map(|e| format!(" and sp.session_id != '{e}'"))
        .unwrap_or_default();
    let sql = format!(
        "select distinct sp.session_id, s.title, s.agent from session_part sp \
         join session_v2 s on s.id=sp.session_id \
         where sp.time_created between {t1} and {t2} \
         and sp.data like '%{}%' escape '\\'{excl} order by sp.time_created desc limit 3;",
        sql_escape_like(token)
    );
    match run_sqlite(db, &sql, timeout) {
        None => (
            "—".to_string(),
            format!("(attribution query timed out; token `{token}`)"),
        ),
        Some(out) => {
            let rows: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
            if rows.is_empty() {
                return (
                    "—".to_string(),
                    format!("(opencode-pty job, unattributed; token `{token}`)"),
                );
            }
            let f: Vec<&str> = rows[0].split('\t').collect();
            let extra = if rows.len() > 1 {
                format!(" +{} more", rows.len() - 1)
            } else {
                String::new()
            };
            if f.len() >= 3 {
                (f[0].to_string(), format!("{} ({}){extra}", f[1], f[2]))
            } else {
                (rows[0].to_string(), String::new())
            }
        }
    }
}

fn main() {
    let mut top_n: usize = 12;
    let mut db = home().join(".local/share/opencode/opencode.db");
    let mut sample_ms: u64 = 700;
    let mut qtimeout: u64 = 25;
    let mut exclude_session: Option<String> = None;
    let mut argv = std::env::args().skip(1);
    while let Some(a) = argv.next() {
        match a.as_str() {
            "--top" => top_n = argv.next().and_then(|v| v.parse().ok()).unwrap_or(top_n),
            "--db" => {
                if let Some(v) = argv.next() {
                    db = PathBuf::from(v);
                }
            }
            "--sample-ms" => {
                sample_ms = argv
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(sample_ms)
            }
            "--query-timeout" => {
                qtimeout = argv.next().and_then(|v| v.parse().ok()).unwrap_or(qtimeout)
            }
            "--exclude-session" => exclude_session = argv.next(),
            "-h" | "--help" => {
                println!("usage: cpu-table [--top N] [--db PATH] [--sample-ms N] [--query-timeout SECS] [--exclude-session ses_ID]");
                return;
            }
            other => eprintln!("warning: ignoring unknown arg {other}"),
        }
    }
    let timeout = Duration::from_secs(qtimeout);
    let hz = hz();
    let bt = btime();

    // Two samples for instantaneous %CPU.
    let s1 = snapshot(hz, bt);
    let t1 = Instant::now();
    std::thread::sleep(Duration::from_millis(sample_ms));
    let s2 = snapshot(hz, bt);
    let wall = t1.elapsed().as_secs_f64().max(0.001);

    let mem_total_kb: u64 = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("MemTotal:")
                    .and_then(|v| v.trim().trim_end_matches(" kB").trim().parse().ok())
            })
        })
        .unwrap_or(0);
    let loadavg = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let load = loadavg
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    let db_str = db.to_string_lossy().into_owned();
    let db_exists = db.exists();

    // Detect our own invoking session (contains this binary's name recently).
    let own_session = exclude_session.or_else(|| {
        if !db_exists {
            return None;
        }
        let name = std::env::args()
            .next()
            .and_then(|a| a.rsplit('/').next().map(|s| s.to_string()))
            .unwrap_or_else(|| "cpu-table".into());
        let t1 = (now_epoch() - 600) * 1000;
        let t2 = now_epoch() * 1000;
        let sql = format!(
            "select session_id from session_part where time_created between {t1} and {t2} \
             and data like '%{}%' escape '\\' order by time_created desc limit 1;",
            sql_escape_like(&name)
        );
        run_sqlite(&db_str, &sql, timeout)
            .and_then(|o| o.lines().next().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
    });

    // Rank by instantaneous CPU.
    let mut ranked: Vec<(u32, f64)> = Vec::new();
    for (pid, p2) in &s2 {
        if p2.state == "Z" || *pid == std::process::id() {
            continue;
        }
        if let Some(p1) = s1.get(pid) {
            let cpu = (p2.ticks.saturating_sub(p1.ticks)) as f64 / hz as f64 / wall * 100.0;
            ranked.push((*pid, cpu));
        }
    }
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // Orphan sweep across the whole snapshot.
    let orphans: Vec<String> = ranked
        .iter()
        .filter(|(pid, cpu)| {
            *cpu > 30.0
                && s2.get(pid).map(|p| {
                    p.ppid == 1
                        && !p.comm.contains("opencode-cli")
                        && !p.cmdline.contains("google-chrome-agent")
                }) == Some(true)
        })
        .map(|(pid, cpu)| format!("{pid} ({cpu:.0}%)"))
        .collect();

    println!(
        "Load (1/5/15m): {load} · top {top_n} by instantaneous %CPU ({} ms sample)",
        sample_ms
    );
    if !orphans.is_empty() {
        println!("Orphans (PPID=1, >30% CPU): {}", orphans.join(", "));
    }
    println!();
    println!("| %CPU | RAM% | RSS | PID | Process | Command gist | LLM session |");
    println!("|---:|---:|---:|---|---|---|---|");

    const APPS: [&str; 10] = [
        "code",
        "chrome",
        "chromium",
        "firefox",
        "idea",
        "cinnamon",
        "Xorg",
        "gnome-shell",
        "dolphin",
        "vlc",
    ];

    for (pid, cpu) in ranked.iter().take(top_n) {
        let p = &s2[pid];
        // Ancestor chain (pid, comm) from parent upward.
        let mut chain: Vec<(u32, String)> = Vec::new();
        let mut cur = p.ppid;
        for _ in 0..12 {
            match s2.get(&cur) {
                Some(a) => {
                    chain.push((cur, a.comm.clone()));
                    if cur == 1 {
                        break;
                    }
                    cur = a.ppid;
                }
                None => break,
            }
        }
        let comms: Vec<&str> = chain.iter().map(|c| c.1.as_str()).collect();
        let gist: String = p.cmdline.chars().take(90).collect();
        let gist = gist.replace('|', "\\|");

        let (session_col, title_col): (String, String) = if p.comm.contains("opencode-cli") {
            ("—".to_string(), "opencode server daemon".to_string())
        } else if p.ppid == 1 && p.cmdline.contains("google-chrome-agent") {
            (
                "—".to_string(),
                "chrome-agent daemon (detached)".to_string(),
            )
        } else if p.ppid == 1 {
            ("—".to_string(), "ORPHAN (PPID=1)".to_string())
        } else if let Some(agy) = chain.iter().find(|c| {
            c.1.starts_with(".agy-pin")
                || s2.get(&c.0).map(|a| {
                    a.cmdline.contains("agy-pin") || a.cmdline.contains("antigravity/bin/agy")
                }) == Some(true)
        }) {
            // Nested pinned worker: search for the launching bash's prompt file.
            let launch = s2.get(&agy.0).and_then(|a| pstree_parent(&s2, a.ppid));
            match launch {
                Some(bash) => {
                    let tok = distinctive_token(&bash.args).unwrap_or_else(|| "agy".to_string());
                    let (sid, ttl) = if db_exists {
                        lookup_session(
                            &db_str,
                            &tok,
                            bash.start_epoch,
                            own_session.as_deref(),
                            timeout,
                        )
                    } else {
                        ("—".to_string(), format!("(no db; token `{tok}`)"))
                    };
                    (
                        sid,
                        if ttl.starts_with('(') {
                            format!("nested agy-pin worker {ttl}")
                        } else {
                            format!("nested agy-pin worker → {ttl}")
                        },
                    )
                }
                None => (
                    "—".to_string(),
                    "nested agy-pin worker (launcher gone)".to_string(),
                ),
            }
        } else if comms
            .iter()
            .any(|c| c.contains("opencode-pty") || c.contains("opencode-cli"))
        {
            if !db_exists {
                ("—".to_string(), "opencode-pty job (no db)".to_string())
            } else {
                match distinctive_token(&p.args) {
                    Some(tok) => lookup_session(
                        &db_str,
                        &tok,
                        p.start_epoch,
                        own_session.as_deref(),
                        timeout,
                    ),
                    None => (
                        "—".to_string(),
                        "(opencode-pty job, no distinctive token)".to_string(),
                    ),
                }
            }
        } else if p.comm.contains("ai.opencode") {
            ("—".to_string(), "OpenCode desktop".to_string())
        } else if APPS.contains(&p.comm.as_str()) {
            ("—".to_string(), format!("desktop app: {} (self)", p.comm))
        } else if comms.iter().any(|c| c.contains("ai.opencode")) {
            ("—".to_string(), "OpenCode desktop".to_string())
        } else if let Some(app) = comms.iter().find(|c| APPS.contains(c)) {
            ("—".to_string(), format!("desktop app: {app}"))
        } else {
            let names: Vec<String> = chain.iter().map(|c| c.1.clone()).collect();
            ("—".to_string(), format!("chain: {}", names.join(" ← ")))
        };

        let combined = if session_col == "—" {
            title_col.clone()
        } else if title_col.is_empty() {
            session_col.clone()
        } else {
            format!("{title_col} · {session_col}")
        };
        let ram_pct = if mem_total_kb > 0 {
            p.rss_kb as f64 * 100.0 / mem_total_kb as f64
        } else {
            0.0
        };
        println!(
            "| {:.0} | {:.1} | {:.0} MB | {} | {} | {} | {} |",
            cpu,
            ram_pct,
            p.rss_kb as f64 / 1024.0,
            p.pid,
            p.comm,
            gist,
            combined.replace('|', "\\|")
        );
    }
}

fn pstree_parent(map: &HashMap<u32, Proc>, pid: u32) -> Option<&Proc> {
    map.get(&pid)
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
