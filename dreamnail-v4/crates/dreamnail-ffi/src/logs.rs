//! In-memory activity log, connect timings and the log lines attached to
//! "Report a problem".

use super::*;

// --- in-memory activity log (drained by the "logs" command) ----------------
// A small ring buffer of human-readable, timestamped lines describing the
// connection lifecycle. No secrets (never the password) — usernames/mode only.
pub(crate) static LOGS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
pub(crate) const LOG_CAP: usize = 200;

pub(crate) fn log_line(msg: impl AsRef<str>) {
    dreamnail_plat::debuglog::write("engine", msg.as_ref());
    let t = now_secs();
    let line = format!(
        "{:02}:{:02}:{:02}  {}",
        (t / 3600) % 24,
        (t / 60) % 60,
        t % 60,
        msg.as_ref()
    );
    let mut q = lock_or_recover(&LOGS);
    if q.len() >= LOG_CAP {
        q.pop_front();
    }
    q.push_back(line);
}
/// "tunnel 1.2 s · xray 0.3 s · …" for a report field.
pub(crate) fn timings_text(t: &[(&'static str, u64)]) -> String {
    t.iter()
        .map(|(k, ms)| format!("{k} {:.1} s", *ms as f64 / 1000.0))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// One log line with how long each connect step took — e.g.
/// "> connect timing (ok): tunnel 1.2 s · xray 0.3 s · proxy 8.0 s · verify 0.9 s = 10.4 s".
/// Read from reports / the debug log to see WHERE a slow connect spends its time.
pub(crate) fn log_timings(what: &str, t: &[(&'static str, u64)], ok: bool) {
    if t.is_empty() {
        return;
    }
    let secs = |ms: u64| format!("{:.1} s", ms as f64 / 1000.0);
    let parts: Vec<String> = t.iter().map(|(k, ms)| format!("{k} {}", secs(*ms))).collect();
    let total: u64 = t.iter().map(|(_, ms)| ms).sum();
    log_line(format!(
        "> {what} timing ({}): {} = {}",
        if ok { "ok" } else { "failed" },
        parts.join(" · "),
        secs(total)
    ));
}

/// The newest engine log lines packed into report fields "log1", "log2", …
/// (the server keeps up to 2000 chars per field), oldest first, so a "Report a
/// problem" shows support exactly what happened — connect timings, errors,
/// updates. Never contains passwords (they are never logged).
pub(crate) fn log_report_fields(max_lines: usize, max_fields: usize) -> Vec<(String, String)> {
    let lines = logs_snapshot();
    let tail = &lines[lines.len().saturating_sub(max_lines)..];
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for l in tail {
        let l: String = l.chars().take(400).collect();
        if !cur.is_empty() && cur.len() + l.len() + 1 > 1900 {
            chunks.push(std::mem::take(&mut cur));
        }
        cur.push_str(&l);
        cur.push('\n');
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    let skip = chunks.len().saturating_sub(max_fields); // keep the newest
    chunks
        .into_iter()
        .skip(skip)
        .enumerate()
        .map(|(i, c)| (format!("log{}", i + 1), c))
        .collect()
}

pub(crate) fn logs_snapshot() -> Vec<String> {
    lock_or_recover(&LOGS).iter().cloned().collect()
}
