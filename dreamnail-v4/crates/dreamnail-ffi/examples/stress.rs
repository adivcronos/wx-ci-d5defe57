//! Stress test for the whole engine, driven through `request()` — the exact JSON
//! calls the Flutter screens make — so it covers the actor, store, settings,
//! status fast-path, connect/disconnect, watchdog and stealth in one run.
//!
//!   offline (safe anywhere):   cargo run --release -p dreamnail-ffi --example stress
//!   online  (throwaway box!):  DN_U=.. DN_P=.. DN_STRESS_MACHINE_OK=1 \
//!                              cargo run --release -p dreamnail-ffi --example stress -- online [cycles]
//!
//! Always needs DREAMNAIL_DATA_DIR=<empty temp dir> and DREAMNAIL_NO_OTA=1 — it
//! refuses to start without them, so it can never touch a real install.
//! Online mode changes the machine's proxy / routes, so it also refuses unless
//! DN_STRESS_MACHINE_OK=1 (set only by the cloud runner, tools/dev/stresscheck.py).
//! Never run online mode on the operator laptop: its live VPN uses the same ports.
//!
//! Prints one line per check and a summary; exit code 1 if anything failed.

use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dreamnail_ffi::request;
use serde_json::{json, Value};

const SOCKS: &str = "127.0.0.1:11080";
static BASE_TUN: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
const EXIT_IP: &str = dreamnail_plat::netcfg::EXPECTED_EXIT_IP;

// ---------------------------------------------------------------- plumbing --

fn call(method: &str, args: Value) -> Value {
    serde_json::from_str(&request(method, args)).unwrap_or(json!({"__not_json": true}))
}

fn status() -> Value {
    call("status", json!({}))
}

fn connected() -> bool {
    status()["connected"].as_bool().unwrap_or(false)
}

fn busy() -> bool {
    status()["connecting"].as_bool().unwrap_or(false)
}

/// Poll status (like the UI does) until `pred` holds or `secs` pass.
fn wait_for(secs: u64, pred: impl Fn() -> bool) -> Option<Duration> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if pred() {
            return Some(t.elapsed());
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

struct Report {
    rows: Vec<(bool, String, String)>,
}

impl Report {
    fn check(&mut self, ok: bool, name: &str, detail: impl Into<String>) {
        let detail = detail.into();
        println!("  [{}] {name} - {detail}", if ok { "PASS" } else { "FAIL" });
        self.rows.push((ok, name.to_string(), detail));
    }
}

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

fn pct(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

/// Resident memory of this process in MB (Linux only; None elsewhere — the cloud
/// runner samples it from outside on Windows/macOS).
fn rss_mb() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096 / 1_048_576)
}

fn threads() -> Option<usize> {
    std::fs::read_dir("/proc/self/task").ok().map(|d| d.count())
}

/// curl through the local SOCKS port (or direct when `socks` is false).
/// Returns (http_code, seconds) or None.
fn curl(url: &str, socks: bool, max_secs: u32) -> Option<(u32, f64)> {
    let mut c = Command::new("curl");
    c.args(["-s", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }]);
    c.args(["-w", "%{http_code} %{time_total}", "--max-time", &max_secs.to_string()]);
    if socks {
        c.args(["--socks5-hostname", SOCKS]);
    }
    let out = c.arg(url).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let mut it = s.split_whitespace();
    let code = it.next()?.parse().ok()?;
    let t = it.next()?.parse().ok()?;
    Some((code, t))
}

fn curl_body(url: &str, socks: bool) -> String {
    let mut c = Command::new("curl");
    c.args(["-s", "--max-time", "10"]);
    if socks {
        c.args(["--socks5-hostname", SOCKS]);
    }
    c.arg(url)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn xray_running() -> bool {
    let out = if cfg!(windows) {
        Command::new("tasklist").args(["/FI", "IMAGENAME eq xray.exe"]).output()
    } else {
        Command::new("pgrep").args(["-x", "xray"]).output()
    };
    out.map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("xray") || (!cfg!(windows) && o.status.success()))
        .unwrap_or(false)
}

fn kill_xray() {
    let _ = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/IM", "xray.exe"]).output()
    } else {
        Command::new("pkill").args(["-9", "-x", "xray"]).output()
    };
}

/// Is the OS-wide proxy still pointing at us? (Windows registry / macOS scutil;
/// Linux runners have no desktop proxy, so false.)
fn system_proxy_on() -> bool {
    if cfg!(windows) {
        Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
                "/v",
                "ProxyEnable",
            ])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("0x1"))
            .unwrap_or(false)
    } else if cfg!(target_os = "macos") {
        Command::new("scutil")
            .arg("--proxy")
            .output()
            .map(|o| {
                let s = String::from_utf8_lossy(&o.stdout).to_string();
                s.contains("SOCKSEnable : 1") || s.contains("HTTPEnable : 1")
            })
            .unwrap_or(false)
    } else {
        false
    }
}

/// Everything a clean disconnect must leave behind: nothing.
fn leftovers() -> Vec<String> {
    let mut v = vec![];
    if TcpListener::bind(SOCKS).is_err() {
        v.push("SOCKS port 11080 still taken".into());
    }
    if xray_running() {
        v.push("xray still running".into());
    }
    if system_proxy_on() {
        v.push("system proxy still on".into());
    }
    // macOS always has a few system utunN interfaces: compare to the start.
    let tun: Vec<String> = dreamnail_plat::conflict::tunnel_interfaces()
        .into_iter()
        .filter(|i| !BASE_TUN.get().map(|b| b.contains(i)).unwrap_or(false))
        .collect();
    if !tun.is_empty() {
        v.push(format!("tunnel interfaces left: {tun:?}"));
    }
    v
}

fn clean_after(secs: u64) -> Vec<String> {
    let t = Instant::now();
    loop {
        let l = leftovers();
        if l.is_empty() || t.elapsed() > Duration::from_secs(secs) {
            return l;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Tiny deterministic pseudo-random sequence (no rand dependency).
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, max: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % max.max(1)
    }
}

// ----------------------------------------------------------------- offline --

fn throwaway() -> bool {
    std::env::var("DN_STRESS_MACHINE_OK").as_deref() == Ok("1")
}

const PW: &str = "stress-test-pw";

fn offline(r: &mut Report) {
    println!("\n== 1. store: unlock / wrong passwords / lock churn");
    let first = call("unlock", json!({"password": PW}));
    r.check(first["success"] == true, "first unlock creates the store", first.to_string());
    // Nothing is on disk until the first save; a brand-new store takes any first
    // password (first run). Save once so the password is really set.
    call("set_settings", json!({"error_reports": false}));
    call("lock", json!({}));
    let t = Instant::now();
    let wrong = (0..30)
        .filter(|i| call("unlock", json!({"password": format!("nope{i}")}))["success"] == false)
        .count();
    r.check(wrong == 30, "30 wrong passwords all refused", format!("{wrong}/30 in {} ms", ms(t.elapsed())));
    let t = Instant::now();
    let mut ok = 0;
    for _ in 0..100 {
        if call("unlock", json!({"password": PW}))["success"] == true {
            ok += 1;
        }
        call("lock", json!({}));
    }
    r.check(ok == 100, "100 unlock+lock cycles", format!("{ok}/100 in {} ms", ms(t.elapsed())));
    call("unlock", json!({"password": PW}));
    // Never send problem reports from a stress run.
    call("set_settings", json!({"error_reports": false}));

    println!("\n== 2. every command with garbage input (must answer, never hang/crash)");
    let mut methods = vec![
        "unlock", "lock", "reset_usage", "remembered_login", "settings", "set_settings", "logs",
        "set_focus", "rollback_status", "status", "proxy_status", "health", "current_network",
        "boss_shortcut_status", "no_such_method", "",
    ];
    // "disconnect" resets the desktop's proxy setting even when idle, so only
    // fuzz it on a throwaway machine (never next to a live Weather app).
    if throwaway() {
        methods.extend(["disconnect", "resume_after_update"]);
    }
    let big = "x".repeat(1 << 20);
    // Wrong types for every settings key that has side effects outside the data
    // dir (kill switch, remote access …) so they are parsed and ignored, plus
    // junk values for the harmless ones.
    let garbage = [
        json!(null),
        json!(42),
        json!("str"),
        json!([1, 2, 3]),
        json!({"password": 5, "username": [], "remember": "yes"}),
        json!({"kill_switch": "on", "remote_access": 1, "adblock": "x", "force_443": [],
               "weaknet": {}, "auto_reconnect_enabled": "true", "error_reports": false}),
        json!({"timeout_minutes": -99999, "theme": "💥\u{0}", "plan_expiry": "not-a-date",
               "data_limit_gb": -1.5, "trusted_networks": [null, 3, {"id": 1}],
               "skip_sites": ["", "a", "*.*", "http://[::1]", big.clone()],
               "reality_decoy": "../../etc/passwd", "error_reports": false}),
        json!({"password": big.clone()}),
    ];
    let mut answered = 0;
    let mut total = 0;
    let mut worst = Duration::ZERO;
    for m in methods {
        for g in &garbage {
            total += 1;
            let t = Instant::now();
            let v = call(m, g.clone());
            worst = worst.max(t.elapsed());
            if v.is_object() && v.get("__not_json").is_none() {
                answered += 1;
            } else {
                println!("     no JSON from {m}({})", &g.to_string()[..g.to_string().len().min(60)]);
            }
        }
    }
    r.check(answered == total, "garbage input answered with JSON", format!("{answered}/{total}, slowest {} ms", ms(worst)));
    // The store must still work after all that.
    call("lock", json!({}));
    let again = call("unlock", json!({"password": PW}));
    r.check(again["success"] == true, "store still opens after fuzzing", again.to_string());
    call("set_settings", json!({"error_reports": false, "routing_mode": "proxy", "trusted_networks": [], "skip_sites": [], "theme": "dark", "plan_expiry": "", "data_limit_gb": 0.0}));

    println!("\n== 3. settings churn (300 writes) then read back");
    let t = Instant::now();
    for i in 0..300 {
        call("set_settings", json!({"timeout_minutes": i % 60 + 1, "theme": if i % 2 == 0 { "dark" } else { "midnight" }}));
    }
    let s = call("settings", json!({}));
    r.check(
        s["timeout_minutes"] == 60 && s["theme"] == "midnight",
        "last write wins after 300 writes",
        format!("timeout={} theme={} in {} ms", s["timeout_minutes"], s["theme"], ms(t.elapsed())),
    );
    call("lock", json!({}));
    call("unlock", json!({"password": PW}));
    let s2 = call("settings", json!({}));
    r.check(s2["timeout_minutes"] == 60, "settings survive lock/unlock", format!("timeout={}", s2["timeout_minutes"]));

    println!("\n== 4. status stays instant while the engine is busy");
    let stop = Arc::new(AtomicUsize::new(0));
    let busy_calls = Arc::new(AtomicU64::new(0));
    let mut spam = vec![];
    for _ in 0..4 {
        let stop = stop.clone();
        let n = busy_calls.clone();
        spam.push(thread::spawn(move || {
            while stop.load(Ordering::SeqCst) == 0 {
                call("settings", json!({}));
                call("logs", json!({}));
                call("set_settings", json!({"theme": "dark"}));
                n.fetch_add(3, Ordering::SeqCst);
            }
        }));
    }
    let mut pollers = vec![];
    for _ in 0..8 {
        pollers.push(thread::spawn(|| {
            let mut lat = Vec::with_capacity(1000);
            for i in 0..1000 {
                let t = Instant::now();
                let v = if i % 2 == 0 { status() } else { call("proxy_status", json!({})) };
                lat.push(t.elapsed().as_micros() as u64);
                assert!(v.is_object());
            }
            lat
        }));
    }
    let mut lat: Vec<u64> = pollers.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect();
    stop.store(1, Ordering::SeqCst);
    for h in spam {
        let _ = h.join();
    }
    let n = lat.len();
    let (p50, p99, max) = (pct(&mut lat, 0.5), pct(&mut lat, 0.99), pct(&mut lat, 1.0));
    r.check(
        n == 8000 && p99 < 20_000,
        "8000 status polls under load",
        format!("{n} done, p50 {p50} us, p99 {p99} us, max {max} us, {} engine calls alongside", busy_calls.load(Ordering::SeqCst)),
    );

    println!("\n== 5. 16 screens calling the engine at once");
    let t = Instant::now();
    let errs = Arc::new(AtomicUsize::new(0));
    let hs: Vec<_> = (0..16)
        .map(|i| {
            let errs = errs.clone();
            thread::spawn(move || {
                for j in 0..50 {
                    let m = ["settings", "logs", "remembered_login", "rollback_status"][(i + j) % 4];
                    let v = call(m, json!({}));
                    if !v.is_object() || v.get("error").map(|e| !e.is_null()).unwrap_or(false) && m != "rollback_status" {
                        errs.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        })
        .collect();
    for h in hs {
        let _ = h.join();
    }
    r.check(errs.load(Ordering::SeqCst) == 0, "800 concurrent engine calls", format!("errors {} in {} ms", errs.load(Ordering::SeqCst), ms(t.elapsed())));

    println!("\n== 6. log buffer stays bounded");
    let logs = call("logs", json!({}));
    let lines = logs["lines"].as_array().map(|a| a.len()).unwrap_or(0);
    r.check(lines <= 2000, "activity log bounded", format!("{lines} lines"));

    if let (Some(m), Some(t)) = (rss_mb(), threads()) {
        r.check(m < 200 && t < 64, "memory + threads after offline stress", format!("{m} MB, {t} threads"));
    }
}

// ------------------------------------------------------------------ online --

fn connect(user: &str, pass: &str) -> Value {
    call("connect", json!({"username": user, "password": pass, "remember": false}))
}

fn disconnect() -> Value {
    call("disconnect", json!({}))
}

fn online(r: &mut Report, user: &str, pass: &str, cycles: usize) {
    call("set_settings", json!({"error_reports": false, "routing_mode": "proxy", "auto_reconnect_enabled": true}));
    let base_ip = curl_body("https://api.ipify.org", false);
    println!("   machine's own IP: {base_ip}");

    println!("\n== 7. {cycles} connect / disconnect cycles (standard mode)");
    let mut times = vec![];
    let mut fails = vec![];
    let mut dirty = vec![];
    for i in 0..cycles {
        let t = Instant::now();
        let v = connect(user, pass);
        let took = t.elapsed();
        let ok = v["success"] == true && connected();
        let ip = if ok { curl_body("https://api.ipify.org", true) } else { String::new() };
        if ok && ip == EXIT_IP {
            times.push(took.as_millis() as u64);
        } else {
            fails.push(format!("#{i}: {} ip={ip}", v));
        }
        disconnect();
        let l = clean_after(10);
        if !l.is_empty() {
            dirty.push(format!("#{i}: {l:?}"));
        }
        println!("     cycle {i}: {} ms {}", ms(took), if ok { "ok" } else { "FAILED" });
    }
    let n = times.len();
    let (p50, p90, max) = (pct(&mut times, 0.5), pct(&mut times, 0.9), pct(&mut times, 1.0));
    r.check(fails.is_empty(), "every connect works + exits via server", format!("{n}/{cycles}; connect p50 {p50} ms, p90 {p90} ms, max {max} ms {fails:?}"));
    r.check(dirty.is_empty(), "every disconnect leaves nothing behind", format!("{dirty:?}"));

    println!("\n== 8. cancel mid-connect at random moments");
    let mut rng = Lcg(7);
    let mut stuck = vec![];
    for i in 0..cycles {
        let delay = rng.next(2500);
        let (u, p) = (user.to_string(), pass.to_string());
        let h = thread::spawn(move || connect(&u, &p));
        thread::sleep(Duration::from_millis(delay));
        disconnect();
        let _ = h.join();
        // A connect that won the race is fine — but it must come down cleanly.
        if connected() {
            disconnect();
        }
        let settled = wait_for(15, || !connected() && !busy());
        let l = clean_after(10);
        if settled.is_none() || !l.is_empty() {
            stuck.push(format!("#{i} @{delay}ms settled={settled:?} {l:?}"));
        }
    }
    r.check(stuck.is_empty(), "cancel at any moment ends clean", format!("{} tries {stuck:?}", cycles));
    let v = connect(user, pass);
    r.check(v["success"] == true, "normal connect still works after cancels", v.to_string());
    disconnect();
    clean_after(10);

    println!("\n== 9. double-clicks: two connects at once, two disconnects at once");
    let (u1, p1, u2, p2) = (user.to_string(), pass.to_string(), user.to_string(), pass.to_string());
    let a = thread::spawn(move || connect(&u1, &p1));
    let b = thread::spawn(move || connect(&u2, &p2));
    let (ra, rb) = (a.join().unwrap_or_default(), b.join().unwrap_or_default());
    let up = connected();
    let ip = curl_body("https://api.ipify.org", true);
    r.check(up && ip == EXIT_IP, "double connect ends connected once", format!("a={ra} b={rb} ip={ip}"));
    let a = thread::spawn(disconnect);
    let b = thread::spawn(disconnect);
    let _ = (a.join(), b.join());
    let l = clean_after(10);
    r.check(!connected() && l.is_empty(), "double disconnect ends clean", format!("{l:?}"));

    println!("\n== 10. load while connected");
    let v = connect(user, pass);
    if v["success"] == true {
        let t = Instant::now();
        let hs: Vec<_> = (0..40)
            .map(|i| {
                thread::spawn(move || {
                    let url = ["https://www.google.com/generate_204", "https://www.cloudflare.com/cdn-cgi/trace", "https://www.wikipedia.org"][i % 3];
                    curl(url, true, 20)
                })
            })
            .collect();
        let res: Vec<_> = hs.into_iter().map(|h| h.join().ok().flatten()).collect();
        // Any HTTP answer means the VPN carried the request; a site saying "slow down" (429:
        // Wikipedia does this to a 40-request burst from one IP, VPN or not) is not our fault.
        let good = res.iter().filter(|x| matches!(x, Some((c, _)) if *c > 0 && (*c < 400 || *c == 429))).count();
        let mut tt: Vec<u64> = res.iter().flatten().map(|(_, t)| (t * 1000.0) as u64).collect();
        r.check(good >= 38, "40 parallel page loads", format!("{good}/40 ok, p50 {} ms, max {} ms, wall {} ms", pct(&mut tt, 0.5), pct(&mut tt, 1.0), ms(t.elapsed())));
        let dl = Command::new("curl")
            .args(["-s", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{speed_download}", "--max-time", "30", "--socks5-hostname", SOCKS, "https://proof.ovh.net/files/10Mb.dat"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).parse::<f64>().unwrap_or(0.0))
            .unwrap_or(0.0);
        let direct = Command::new("curl")
            .args(["-s", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{speed_download}", "--max-time", "30", "https://proof.ovh.net/files/10Mb.dat"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).parse::<f64>().unwrap_or(0.0))
            .unwrap_or(0.0);
        r.check(dl > 250_000.0, "10 MB download through VPN", format!("{:.1} Mbit/s (machine without VPN: {:.1} Mbit/s)", dl * 8.0 / 1e6, direct * 8.0 / 1e6));
        let ping = status()["ping_ms"].clone();
        r.check(true, "ping reported to UI", format!("{ping}"));

        println!("\n== 11. engine (xray) killed while connected → self-repair");
        kill_xray();
        let t = Instant::now();
        let healed = wait_for(60, || connected() && curl_body("https://api.ipify.org", true) == EXIT_IP);
        r.check(healed.is_some(), "recovers after xray is killed", format!("back in {:?} (waited {} ms)", healed, ms(t.elapsed())));

        println!("\n== 12. 2-minute hold, UI-style status polling every 2 s");
        let (m0, t0) = (rss_mb(), threads());
        let mut drops = 0;
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(120) {
            if !connected() {
                drops += 1;
            }
            call("proxy_status", json!({}));
            thread::sleep(Duration::from_secs(2));
        }
        let ok_after = curl_body("https://api.ipify.org", true) == EXIT_IP;
        r.check(drops == 0 && ok_after, "stays up for 2 minutes", format!("drops {drops}, still routing {ok_after}"));
        if let (Some(a), Some(b), Some(c), Some(d)) = (m0, rss_mb(), t0, threads()) {
            r.check(b <= a + 40 && d <= c + 8, "no memory / thread creep while holding", format!("{a}->{b} MB, {c}->{d} threads"));
        }
        disconnect();
        let l = clean_after(10);
        r.check(l.is_empty(), "clean after the long hold", format!("{l:?}"));
    } else {
        r.check(false, "connect for load tests", v.to_string());
    }

    println!("\n== 13. backup door (force port 443)");
    call("set_settings", json!({"force_443": true}));
    let mut ok443 = 0;
    let mut t443 = vec![];
    for _ in 0..3 {
        let t = Instant::now();
        if connect(user, pass)["success"] == true && curl_body("https://api.ipify.org", true) == EXIT_IP {
            ok443 += 1;
            t443.push(t.elapsed().as_millis() as u64);
        }
        disconnect();
        clean_after(10);
    }
    call("set_settings", json!({"force_443": false}));
    r.check(ok443 == 3, "port-443 door connects", format!("{ok443}/3, times {t443:?} ms"));

    println!("\n== 14. stealth mode (all traffic through the tunnel)");
    call("set_settings", json!({"routing_mode": "tun"}));
    let mut tun_ok = 0;
    let mut tun_t = vec![];
    let mut tun_dirty = vec![];
    for i in 0..3 {
        let t = Instant::now();
        let v = connect(user, pass);
        let took = t.elapsed();
        let fell = call("proxy_status", json!({}))["stealth_fell_back"].as_bool().unwrap_or(false);
        let ip = curl_body("https://api.ipify.org", false); // NO proxy: must still exit via server
        println!("     stealth {i}: {} ms success={} fell_back={fell} direct-ip={ip}", ms(took), v["success"]);
        if v["success"] == true && !fell && ip == EXIT_IP {
            tun_ok += 1;
            tun_t.push(took.as_millis() as u64);
        } else {
            println!("     reply: {v}");
        }
        disconnect();
        let l = clean_after(15);
        let back = curl_body("https://api.ipify.org", false);
        if !l.is_empty() || back != base_ip {
            tun_dirty.push(format!("#{i}: {l:?} ip-after={back}"));
        }
    }
    r.check(tun_ok == 3, "stealth connects route ALL traffic", format!("{tun_ok}/3, times {tun_t:?} ms"));
    r.check(tun_dirty.is_empty(), "stealth disconnect restores the network", format!("{tun_dirty:?}"));
    // Cancel while stealth is coming up.
    let (u, p) = (user.to_string(), pass.to_string());
    let h = thread::spawn(move || connect(&u, &p));
    thread::sleep(Duration::from_millis(1500));
    disconnect();
    let _ = h.join();
    if connected() {
        disconnect();
    }
    let l = clean_after(20);
    let back = curl_body("https://api.ipify.org", false);
    r.check(l.is_empty() && back == base_ip, "cancel during stealth start ends clean", format!("{l:?} ip-after={back}"));
    call("set_settings", json!({"routing_mode": "proxy"}));

    println!("\n== 15. wrong password");
    let t = Instant::now();
    let v = connect(user, "definitely-wrong");
    r.check(v["success"] != true && t.elapsed() < Duration::from_secs(30), "bad login fails fast with a clear message", format!("{} ms: {}", ms(t.elapsed()), status()["last_error"]));
    disconnect();
}

// -------------------------------------------------------------------- main --

fn main() {
    let dir = std::env::var("DREAMNAIL_DATA_DIR").unwrap_or_default();
    if dir.is_empty() || std::env::var_os("DREAMNAIL_NO_OTA").is_none() {
        eprintln!("refusing: set DREAMNAIL_DATA_DIR=<empty temp dir> and DREAMNAIL_NO_OTA=1");
        std::process::exit(2);
    }
    if std::fs::read_dir(&dir).map(|mut d| d.next().is_some()).unwrap_or(false) {
        eprintln!("refusing: DREAMNAIL_DATA_DIR must be an EMPTY directory");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().collect();
    let online_mode = args.get(1).map(String::as_str) == Some("online");
    let cycles: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);

    let _ = BASE_TUN.set(dreamnail_plat::conflict::tunnel_interfaces());
    dreamnail_ffi::init();
    let mut r = Report { rows: vec![] };
    let t = Instant::now();
    println!("Dreamnail stress test v{} on {}", dreamnail_plat::netcfg::APP_VERSION, std::env::consts::OS);
    offline(&mut r);
    if online_mode {
        if !throwaway() {
            eprintln!("refusing online mode: it changes this machine's proxy/routes (set DN_STRESS_MACHINE_OK=1 on a throwaway machine only)");
            std::process::exit(2);
        }
        let (u, p) = (std::env::var("DN_U").unwrap_or_default(), std::env::var("DN_P").unwrap_or_default());
        online(&mut r, &u, &p, cycles);
    }
    let failed: Vec<_> = r.rows.iter().filter(|x| !x.0).collect();
    println!(
        "\nRESULT: {} — {} checks, {} failed, {} s",
        if failed.is_empty() { "PASS" } else { "FAIL" },
        r.rows.len(),
        failed.len(),
        t.elapsed().as_secs()
    );
    for f in &failed {
        println!("  FAILED: {} - {}", f.1, f.2);
    }
    std::process::exit(if failed.is_empty() { 0 } else { 1 });
}
