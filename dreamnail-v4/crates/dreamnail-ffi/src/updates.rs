//! Everything about updating: failures + progress, the operator's
//! update/rollback directives, reconnect-after-update, and the silent OTA loop.

use super::*;

// --- update problems + progress (7.0.5) -----------------------------------
/// Why the last automatic update didn't go through, in plain words. Shown in
/// the update banner and sent to the operator; empty once one works.
pub(crate) static UPDATE_PROBLEM: Mutex<String> = Mutex::new(String::new());
/// The version being downloaded right now ("" when not downloading).
pub(crate) static OTA_DOWNLOADING: Mutex<String> = Mutex::new(String::new());
/// The customer's login once a connect has worked this run — lets a failed
/// update be reported to the operator. Never written to disk.
pub(crate) static REPORT_LOGIN: Mutex<Option<(String, String)>> = Mutex::new(None);
/// A failed update waiting for a login to report with: (version, reason).
pub(crate) static PENDING_UPDATE_REPORT: Mutex<Option<(String, String)>> = Mutex::new(None);

/// An automatic update of `ver` didn't go through: remember why (banner +
/// log), fall back to the download link, and tell the operator (now if we
/// have a login, else on the next connect). Same version + reason twice is
/// logged and reported once.
pub(crate) fn update_failed(ver: &str, reason: &str) {
    AUTO_UPDATE_FAILED.store(true, Ordering::SeqCst);
    let msg = if ver.is_empty() {
        reason.to_string()
    } else {
        format!("v{ver} couldn't install by itself: {reason}")
    };
    {
        let mut p = lock_or_recover(&UPDATE_PROBLEM);
        if *p == msg {
            return;
        }
        *p = msg.clone();
    }
    log_line(format!("> update problem — {msg}"));
    let login = lock_or_recover(&REPORT_LOGIN).clone();
    match login {
        Some((u, pw)) => send_update_report(&u, &pw, ver, reason),
        None => *lock_or_recover(&PENDING_UPDATE_REPORT) = Some((ver.to_string(), reason.to_string())),
    }
}

pub(crate) fn send_update_report(user: &str, pass: &str, ver: &str, reason: &str) {
    report::send_report(
        user,
        pass,
        "update_fail",
        reason,
        vec![
            ("target".into(), ver.to_string()),
            ("from".into(), netcfg::APP_VERSION.to_string()),
            ("install".into(), dreamnail_plat::updater::platform_key().to_string()),
        ],
        None,
        false,
    );
}

/// A connect worked: keep the login for update reports and send any waiting one.
pub(crate) fn note_report_login(user: &str, pass: &str) {
    *lock_or_recover(&REPORT_LOGIN) = Some((user.to_string(), pass.to_string()));
    if let Some((v, r)) = lock_or_recover(&PENDING_UPDATE_REPORT).take() {
        send_update_report(user, pass, &v, &r);
    }
}

/// Download `ver` with the banner showing progress; on failure records why.
pub(crate) fn ota_fetch(ver: &str) -> Option<dreamnail_plat::updater::Build> {
    *lock_or_recover(&OTA_DOWNLOADING) = ver.to_string();
    let got = dreamnail_plat::updater::fetch_net_update(netcfg::APP_VERSION);
    lock_or_recover(&OTA_DOWNLOADING).clear();
    match &got {
        Some(_) => {
            lock_or_recover(&UPDATE_PROBLEM).clear();
            AUTO_UPDATE_FAILED.store(false, Ordering::SeqCst);
        }
        None => update_failed(
            ver,
            &dreamnail_plat::updater::last_net_problem()
                .unwrap_or_else(|| "the download didn't finish — it will try again later".into()),
        ),
    }
    got
}

/// Will a required update reach this install with nothing from the customer?
/// Yes when it's required, something will fetch it (the operator's auto-update
/// directive, or the background OTA loop), this install can apply it silently
/// (an AppImage swaps itself; a .deb needs the remembered admin helper), and no
/// attempt this run has failed. 7.0.0 bug: the banner ignored all of this and
/// told every customer to copy a download link while the update was already
/// installing itself.
pub(crate) fn update_installs_itself(
    required: bool,
    directive: bool,
    ota_loop: bool,
    silent_ok: bool,
    failed: bool,
) -> bool {
    required && (directive || ota_loop) && silent_ok && !failed
}

/// Dotted-number version compare: is `a` strictly older than `b`? Missing /
/// non-numeric components read as 0 (e.g. "5.4" < "5.4.1"). Pre-release suffixes
/// are ignored (we compare the leading numeric parts only).
pub(crate) fn version_lt(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.split(|c: char| c == '.' || c == '-' || c == '+')
            .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    }
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        if x != y {
            return x < y;
        }
    }
    false
}

/// Marker recording that this install already actioned a rollback directive
/// (so it doesn't re-roll on every plan poll). Cleared when the operator clears
/// the directive — see apply_entitlements.
pub(crate) fn rollback_marker_path() -> std::path::PathBuf {
    data_dir().join("updates").join("rolled_back")
}

/// Operator asked this install to roll back to the previous build. Runs the same
/// local rollback as the in-app button (the cached previous OTA build), launching
/// the OS installer wizard, then quits so the older build can replace the
/// running one. Guarded so it fires once per directive. The caller (actor)
/// disconnects the tunnel first.
pub(crate) fn remote_rollback() {
    let marker = rollback_marker_path();
    if marker.is_file() {
        return; // already rolled back for this directive; wait for operator to clear it
    }
    let Some(b) = dreamnail_plat::updater::find_net_fallback() else {
        // Nothing to roll back to (no cached previous OTA build).
        // Say so once rather than every poll.
        if !ROLLBACK_NOTED.swap(true, Ordering::SeqCst) {
            log_line("> operator asked for a rollback, but there's no previous build to roll back to");
        }
        return;
    };
    log_line(format!("> operator rollback — reverting to v{}", b.version));
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&marker, netcfg::APP_VERSION);
    let _ = std::fs::write(rollback_hold_path(), netcfg::APP_VERSION);
    match dreamnail_plat::updater::apply(&b.package) {
        Ok(()) => {
            log_line("> rollback installer launched — the app will close to finish");
            std::process::exit(0);
        }
        Err(e) => {
            // Launch failed: drop the marker so it can be retried, and report.
            let _ = std::fs::remove_file(&marker);
            log_line(format!("> rollback failed to launch: {e}"));
        }
    }
}

/// Operator asked this install to update itself now. Unlike rollback (which uses
/// a locally-cached build), a forward update must DOWNLOAD the latest build — so
/// the caller runs this only while the tunnel is up, and the OTA client routes
/// the fetch through it (surviving a network that IP-blocks the server). We grab
/// + verify the build first, THEN drop the tunnel and launch the OS installer,
/// quitting so it can replace the running app. Fires once per target version.
pub(crate) fn remote_update(engine: &mut Engine, before_install: impl FnOnce()) {
    // Cheap manifest check first (no download): is a newer build published?
    let Some(ver) = dreamnail_plat::updater::check_net_update(netcfg::APP_VERSION) else {
        // Up to date is the normal case (the directive stays armed for everyone,
        // so it reaches the next build too): nothing to tell the customer. Only
        // when this build is BELOW the required version is "nothing to install"
        // a real problem — then the banner falls back to the download link.
        if UPDATE_REQUIRED.load(Ordering::SeqCst) {
            if !AUTO_UPDATE_NOTED.swap(true, Ordering::SeqCst) {
                log_line("> an update is required, but no newer build is published yet");
            }
            update_failed(
                "",
                &dreamnail_plat::updater::last_net_problem().unwrap_or_else(|| {
                    "an update is required but the new version isn't available to download yet".into()
                }),
            );
        }
        return;
    };
    if ota_held(&ver) {
        update_failed(&ver, "this version was rolled back, so it won't install automatically");
        return;
    }
    // Tried recently (by this path OR the background updater — one shared
    // memory) and we're still on the old build: don't take the live VPN down
    // for another try for a few hours. (Two separate memories used to let a
    // failed install be retried straight away on the next Connect — the app
    // closing in a loop.)
    if ota_recently_tried(&ver) {
        update_failed(&ver, "the last try didn't finish — it will try again in a few hours");
        return;
    }
    // Download + sha256-verify the build THROUGH the live tunnel.
    let Some(b) = ota_fetch(&ver) else {
        return;
    };
    log_line(format!("> operator update — installing v{}", b.version));
    ota_note_try(&b.version);
    // The installer is already local + verified; drop the tunnel (restores the
    // system proxy) and hand it to the OS wizard. First note that the VPN was ON,
    // so the new build switches it straight back on when it starts (7.0.2 — it
    // used to come back up on the weather screen with the VPN off).
    before_install();
    engine.disconnect();
    // 6.5.6+: install SILENTLY when this install allows it (saves the rollback
    // point itself); only fall back to the installer wizard when it can't.
    if ota_install(&b) {
        return;
    }
    match dreamnail_plat::updater::apply(&b.package) {
        Ok(()) => {
            log_line("> update installer launched — the app will close to finish");
            std::process::exit(0);
        }
        Err(e) => {
            // Launch failed. Nothing will restart, so nothing to resume into.
            let _ = std::fs::remove_file(resume_flag_path());
            update_failed(&b.version, &format!("the installer couldn't start ({e})"));
        }
    }
}

// --- reconnect after an update (7.0.2) --------------------------------------
// An operator-pushed update downloads while the VPN is up, then drops the VPN,
// installs and restarts. The restarted app came up on the weather screen with
// the hidden layer locked, so nothing turned the VPN back on: customers were
// silently left unprotected after every pushed update (all OSes). Now, right
// before the drop, the live session's login is written INTO the encrypted
// store (never in plain text) plus a plain "resume" flag; the new build sees
// the flag at startup, reconnects once, and wipes both.

/// Plain marker: "an update interrupted a live VPN at <epoch>". No secrets.
pub(crate) fn resume_flag_path() -> PathBuf {
    data_dir().join("resume_connect")
}

/// How long after the update the new build may still reconnect by itself.
pub(crate) const RESUME_WINDOW_SECS: u64 = 15 * 60;

pub(crate) fn save_resume(store: Option<&mut EncryptedStore>, creds: Option<(String, String)>) {
    let (Some(s), Some((user, pass))) = (store, creds) else {
        return;
    };
    if user.is_empty() || pass.is_empty() {
        return;
    }
    s.set("resume_user", user);
    s.set("resume_pass", pass);
    s.set("resume_at", now_secs().to_string());
    if s.save().is_ok() {
        let _ = std::fs::create_dir_all(data_dir());
        let _ = std::fs::write(resume_flag_path(), now_secs().to_string());
    }
}

/// [`save_resume`], also when the hidden layer is locked (the store is closed):
/// reopen it for a moment with the password it was last unlocked with.
pub(crate) fn save_resume_even_locked(
    store: &mut Option<EncryptedStore>,
    unlock_pw: Option<&str>,
    creds: Option<(String, String)>,
) {
    match (store.as_mut(), unlock_pw) {
        (Some(s), _) => save_resume(Some(s), creds),
        (None, Some(pw)) => {
            if let Ok(mut s) = EncryptedStore::open(store_path(), pw) {
                save_resume(Some(&mut s), creds);
            }
        }
        (None, None) => {}
    }
}

/// Safety net: a restart for an update is pending and something is taking the
/// session down for it. Save the login for the new build only when there really
/// is a live session to bring back.
pub(crate) fn resume_before_restart(restart_pending: bool, connected: bool) -> bool {
    restart_pending && connected
}

/// May a background install start (and with it, a restart)? Only when nothing
/// is up, coming up, or about to be retried — once a connect has happened the
/// downloaded build is simply held until the VPN is next off.
pub(crate) fn install_may_start(state: u8, reconnect_attempt: u32) -> bool {
    state == 0 && reconnect_attempt == 0
}

/// One lock for the two decisions that must never interleave: "a connect is
/// starting" and "an install is starting". Without it a Connect could pass the
/// "is an update installing?" check a moment before the updater's "is the VPN
/// idle?" check — both said yes, and the app restarted under a fresh session.
pub(crate) static OTA_GATE: Mutex<()> = Mutex::new(());

/// The updater claims the idle moment. False = a session exists or is starting;
/// keep the build and wait.
pub(crate) fn ota_claim_install(version: &str) -> bool {
    let _g = lock_or_recover(&OTA_GATE);
    if !ota_safe_moment() {
        return false;
    }
    *lock_or_recover(&OTA_INSTALLING_VERSION) = version.to_string();
    OTA_INSTALLING.store(true, Ordering::SeqCst);
    true
}

/// A connect claims the engine. False = an install already claimed it.
pub(crate) fn connect_claim() -> bool {
    let _g = lock_or_recover(&OTA_GATE);
    if OTA_INSTALLING.load(Ordering::SeqCst) {
        return false;
    }
    set_state(State::Connecting);
    true
}

/// Take the saved resume login out of the store (always wiped). Returns it only
/// if it's complete and fresh.
pub(crate) fn take_resume(s: &mut EncryptedStore, now: u64) -> Option<(String, String)> {
    let user = s.get("resume_user").unwrap_or("").to_string();
    let pass = s.get("resume_pass").unwrap_or("").to_string();
    let at = s.get("resume_at").and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
    for k in ["resume_user", "resume_pass", "resume_at"] {
        s.remove(k);
    }
    let _ = s.save();
    let fresh = at <= now && now - at <= RESUME_WINDOW_SECS;
    (fresh && !user.is_empty() && !pass.is_empty()).then_some((user, pass))
}

// --- true OTA (6.5.6) ------------------------------------------------------
// Set once a silent update is installed and the new build's relaunch is
// scheduled: `status` reports `restart_for_update` and the UI quits.
pub(crate) static OTA_RESTART: AtomicBool = AtomicBool::new(false);

/// `auto_update.pref` = "off" disables silent updates (default ON).
pub(crate) fn ota_enabled() -> bool {
    std::fs::read_to_string(data_dir().join("auto_update.pref"))
        .map(|s| s.trim() != "off")
        .unwrap_or(true)
}

/// Don't retry the same version more often than this (a declined UAC prompt or
/// a failed install must not nag every cycle).
pub(crate) const OTA_RETRY_SECS: u64 = 12 * 3600;

pub(crate) fn ota_recently_tried(ver: &str) -> bool {
    let Ok(s) = std::fs::read_to_string(data_dir().join("ota-attempt")) else {
        return false;
    };
    let mut it = s.split_whitespace();
    let (Some(v), Some(t)) = (it.next(), it.next().and_then(|t| t.parse::<u64>().ok())) else {
        return false;
    };
    // A saved time in the future (clock was wrong, then fixed) counts as
    // expired rather than blocking this version until that date.
    let now = now_secs();
    v == ver && t <= now && now - t < OTA_RETRY_SECS
}

/// After an operator rollback, the version we rolled back FROM is held: the
/// silent updater must not reinstall the bad build 90 s after the older one
/// starts. Only that exact version is skipped; any newer fix installs normally.
pub(crate) fn rollback_hold_path() -> std::path::PathBuf {
    data_dir().join("updates").join("rollback_hold")
}

pub(crate) fn ota_held(ver: &str) -> bool {
    std::fs::read_to_string(rollback_hold_path())
        .map(|h| h.trim() == ver)
        .unwrap_or(false)
}

/// Set while a silent install is running; `connect` is refused meanwhile so
/// the app can't be killed mid-session by the installer / restart.
pub(crate) static OTA_INSTALLING: AtomicBool = AtomicBool::new(false);
/// The version that install is for (shown as "updating to vX").
pub(crate) static OTA_INSTALLING_VERSION: Mutex<String> = Mutex::new(String::new());

pub(crate) fn ota_note_try(ver: &str) {
    let _ = std::fs::create_dir_all(data_dir());
    let _ = std::fs::write(data_dir().join("ota-attempt"), format!("{ver} {}", now_secs()));
}

/// Engine is idle: not connected, not connecting, no pending auto-retry.
pub(crate) fn ota_safe_moment() -> bool {
    install_may_start(
        STATE.load(Ordering::SeqCst),
        RECONNECT_ATTEMPT.load(Ordering::SeqCst),
    )
}

/// Install `b` silently. Returns true if the app is about to restart / be
/// restarted by an installer; false = fall back to the normal prompt.
pub(crate) fn ota_install(b: &dreamnail_plat::updater::Build) -> bool {
    use dreamnail_plat::ota::{silent_apply, Outcome};
    if let Err(e) = dreamnail_plat::updater::save_rollback_point(&b.package, &b.version) {
        log_line(format!("> (rollback point not saved: {e})"));
    }
    match silent_apply(b) {
        Outcome::Restart => {
            log_line(format!("> updated to v{} — restarting into the new version", b.version));
            OTA_RESTART.store(true, Ordering::SeqCst);
            // The UI quits on `restart_for_update`; make sure we go even if it
            // doesn't (relaunch is already scheduled ~3s out).
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(10));
                // Still here, so the UI didn't quit. Never die with a session
                // up: take it down through the engine first (that also saves
                // the login for the new build — see the disconnect handler).
                // Bounded, so a stuck engine can't block the hand-over.
                if STATE.load(Ordering::SeqCst) != 0 {
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = request("disconnect", Value::Null);
                        let _ = tx.send(());
                    });
                    let _ = rx.recv_timeout(Duration::from_secs(8));
                }
                std::process::exit(0);
            });
            true
        }
        Outcome::Handoff => {
            log_line(format!("> installing v{} — the app will restart by itself", b.version));
            // The installer closes this app when it runs. Still here after 2
            // minutes = it never ran or died part-way (Windows, 2026-12-02):
            // release the install claim, or every Connect stays refused until
            // the app is restarted ("won't let me connect").
            let ver = b.version.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(120));
                if OTA_INSTALLING.swap(false, Ordering::SeqCst) {
                    lock_or_recover(&OTA_DOWNLOADING).clear();
                    log_line(format!("> update v{ver} didn't finish installing — carrying on with this version"));
                    update_failed(&ver, "the installer closed without finishing — it will try again in a few hours");
                }
            });
            true
        }
        Outcome::NeedsUser(why) => {
            update_failed(&b.version, &why);
            false
        }
    }
}

/// Update the moment the app opens (7.0.2)? Yes when silent updates are on,
/// this install can apply one with nothing from the customer, this is the only
/// engine on the data folder, and the app wasn't just restarted BY an update
/// (that build is current — and it has a VPN to bring back first). Otherwise
/// the first look waits for the usual grace period, exactly as before.
pub(crate) fn update_at_launch(
    ota_on: bool,
    silent_ok: bool,
    other_engine: bool,
    resuming_after_update: bool,
) -> bool {
    ota_on && silent_ok && !other_engine && !resuming_after_update
}

/// Background loop: the moment the app opens (see [`update_at_launch`]), ~90 s
/// later, and then every 6h, look for a newer signed build; download + verify
/// it; wait until the VPN is idle; install it silently and restart. Never
/// touches a live connection, never runs on the UI or engine thread, and any
/// failure (offline, blocked network) just leaves it to the next look.
pub(crate) fn start_ota_loop() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    // Unit tests must never look for, download or install an update.
    if cfg!(test) || std::env::var_os("DREAMNAIL_NO_OTA").is_some() {
        return;
    }
    STARTED.call_once(|| {
        // Read these NOW, before the UI's first call can consume the resume flag.
        let other_engine = other_engine_alive();
        let resuming = resume_flag_path().exists();
        let _ = std::thread::Builder::new().name("dn-ota".into()).spawn(move || {
            // An update may have left "remember admin" pinned to the previous
            // build's helper: put it back in step (from the manifest saved on
            // disk — no network needed). Only where that can't show a password
            // box; otherwise it waits for a manual Connect.
            if !other_engine {
                dreamnail_plat::elevation::repair_pin(false);
            }
            if update_at_launch(
                ota_enabled(),
                dreamnail_plat::ota::silent_possible(),
                other_engine,
                resuming,
            ) {
                ota_cycle();
            }
            // Again now that this run has fetched the current manifest.
            if !other_engine {
                dreamnail_plat::elevation::repair_pin(false);
            }
            std::thread::sleep(Duration::from_secs(90));
            loop {
                if ota_enabled() {
                    ota_cycle();
                }
                std::thread::sleep(Duration::from_secs(6 * 3600));
            }
        });
    });
}

pub(crate) fn ota_cycle() {
    let Some(ver) = dreamnail_plat::updater::check_net_update(netcfg::APP_VERSION) else {
        return;
    };
    if ota_held(&ver) {
        update_failed(&ver, "this version was rolled back, so it won't install automatically");
        return;
    }
    if ota_recently_tried(&ver) {
        // We're still on the old build, so the earlier try didn't take.
        if lock_or_recover(&UPDATE_PROBLEM).is_empty() {
            update_failed(&ver, "the last try didn't finish — it will try again in a few hours");
        }
        AUTO_UPDATE_FAILED.store(true, Ordering::SeqCst);
        return;
    }
    // Don't burn the customer's data downloading a build that can't be
    // installed without them anyway (e.g. a .deb without "remember admin").
    if !dreamnail_plat::ota::silent_possible() {
        return;
    }
    // Downloads fine while connected (through the tunnel when needed).
    let Some(b) = ota_fetch(&ver) else {
        return;
    };
    if ota_safe_moment() {
        log_line(format!("> update v{} downloaded + verified — installing", b.version));
    } else {
        log_line(format!("> update v{} downloaded + verified — will install when the VPN is off", b.version));
    }
    // Hold the build until the VPN is off: once a connect has happened (or is
    // starting, or a reconnect is pending) nothing is installed and nothing
    // restarts. Checked each minute for up to a day; the next cycle tries again
    // after that. The claim and a Connect's own claim share one lock, so they
    // can't both go ahead.
    let mut waited = 0u64;
    while !ota_claim_install(&b.version) {
        if waited >= 24 * 3600 || !ota_enabled() {
            return;
        }
        std::thread::sleep(Duration::from_secs(60));
        waited += 60;
    }
    // Only now is it a real attempt (a wait that ran out must not count as one
    // and block this version for 12 h).
    ota_note_try(&b.version);
    if !ota_install(&b) {
        OTA_INSTALLING.store(false, Ordering::SeqCst);
        AUTO_UPDATE_FAILED.store(true, Ordering::SeqCst);
    }
}
