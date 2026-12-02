//! Operator debug log (7.0.6). OFF everywhere unless the machine has a
//! `debug.pref` file in the data folder — only the operator's own machines get
//! one (it's never created by the app). When on, every engine log line and
//! every update step is appended to `<data>/debug.log` with a date + time, so
//! what the app did (connects, drops, update checks, downloads, installs,
//! restarts) can be read at any time — over "ssh access" or a cable — even
//! after the app has restarted. Kept to ~4 MB (one rotated `.1` copy).

use std::io::Write;
use std::path::PathBuf;

const MAX_BYTES: u64 = 2 * 1024 * 1024;

fn dir() -> PathBuf {
    crate::xray::data_dir()
}

/// Is the debug log switched on for this machine?
pub fn enabled() -> bool {
    dir().join("debug.pref").is_file()
}

/// Where the log goes (for display / the operator's notes).
pub fn path() -> PathBuf {
    dir().join("debug.log")
}

/// Append one line (no-op unless [`enabled`]). Never fails loudly.
pub fn write(tag: &str, msg: &str) {
    if !enabled() {
        return;
    }
    let p = path();
    if std::fs::metadata(&p).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(&p, p.with_extension("log.1"));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!(
        "{} [{}] v{} {}\n",
        utc_stamp(now),
        tag,
        crate::netcfg::APP_VERSION,
        msg
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// "2026-12-01 03:04:05Z" from a Unix time (UTC; no date crate needed).
fn utc_stamp(t: u64) -> String {
    let days = (t / 86_400) as i64;
    let secs = t % 86_400;
    // Hinnant's days→civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn stamp_is_a_real_date() {
        assert_eq!(super::utc_stamp(0), "1970-01-01 00:00:00Z");
        assert_eq!(super::utc_stamp(1_796_084_624), "2026-12-01 00:23:44Z");
    }
}
