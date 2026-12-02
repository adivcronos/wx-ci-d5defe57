//! Operator remote control: plan + directive check-in, remote wipe.

use super::*;

/// Remote wipe + uninstall, after the operator revoked this install (cancelled
/// subscription). The caller (the actor) disconnects the tunnel + clears the
/// system proxy first. Field bug (6.5.2): this used to delete only the data dir
/// and the folder holding the exe, leaving the Mac's whole Weather.app, the
/// Windows install (Program Files, shortcuts, Add/Remove entry), the Linux
/// AppImage + menu entry, and every root-level grant behind. Now it removes
/// everything it can, in an order that survives being killed part-way:
///   1. root-owned pieces via the helper's `--purge` (passwordless when
///      "remember admin" is on; on Windows that also runs the real uninstaller),
///   2. credentials + all user-level files (what actually stops reconnecting),
///   3. on Windows without the grant, the uninstaller directly (one UAC prompt),
///   4. the app itself where the user can delete it (Mac bundle, AppImage).
pub(crate) fn remote_wipe() -> ! {
    log_line("> this account was turned off by the operator — removing the app and its data");
    // 1) Root-owned pieces FIRST (grant, boot DNS-heal, root helper copy,
    //    package; on Windows: task, Defender exclusions + the real uninstaller).
    //    MUST run before the data dir goes: whether the passwordless grant is
    //    installed is read from a marker IN the data dir, so deleting it first
    //    (6.5.3/6.5.4) made this a silent no-op and left the grant behind.
    //    Windows: the uninstaller this launches closes the app, so the user-level
    //    removal below may not finish there — the uninstaller deletes that data.
    let purged = dreamnail_plat::elevation::purge_passwordless(Duration::from_secs(20));
    // 2) Credentials + all local data.
    let _ = std::fs::remove_dir_all(data_dir());
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    #[cfg(target_os = "linux")]
    if let Some(h) = &home {
        let _ = dreamnail_plat::shortcut::remove(&data_dir().join(dreamnail_plat::shortcut::TRIGGER_FILE));
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| h.join(".local/share"));
        for p in [
            "applications/weather.desktop",
            "icons/hicolor/scalable/apps/weather.svg",
            "icons/hicolor/512x512/apps/weather.png",
        ] {
            let _ = std::fs::remove_file(data_home.join(p));
        }
        for d in ["dreamnail", "com.dreamnail.dreamnail_ui"] {
            let _ = std::fs::remove_dir_all(data_home.join(d));
        }
        let _ = std::fs::remove_dir_all(h.join(".cache/com.dreamnail.dreamnail_ui"));
        // Launcher entries pointing at our AppImage/AppDir (e.g. a hand-made one).
        if let Ok(rd) = std::fs::read_dir(data_home.join("applications")) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_lowercase();
                if n.ends_with(".desktop") && (n.contains("dreamnail") || n.contains("weather")) {
                    let body = std::fs::read_to_string(e.path()).unwrap_or_default();
                    if body.contains("Dreamnail") || body.contains("dreamnail") {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
        let _ = std::process::Command::new("update-desktop-database")
            .arg(data_home.join("applications"))
            .status();
    }
    #[cfg(target_os = "macos")]
    if let Some(h) = &home {
        const ID: &str = "com.dreamnail.dreamnailUi";
        let lib = h.join("Library");
        for d in [
            "Logs/Dreamnail".to_string(),
            format!("Application Support/{ID}"),
            format!("Caches/{ID}"),
            format!("HTTPStorages/{ID}"),
            format!("WebKit/{ID}"),
            format!("Saved Application State/{ID}.savedState"),
        ] {
            let _ = std::fs::remove_dir_all(lib.join(d));
        }
        let _ = std::fs::remove_file(lib.join(format!("Preferences/{ID}.plist")));
    }
    #[cfg(windows)]
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
            let _ = std::fs::remove_dir_all(base.join("Dreamnail"));
            let _ = std::fs::remove_dir_all(base.join("com.dreamnail"));
        }
    }
    let _ = &home;

    // 3) Windows without the grant: run the uninstaller ourselves. It needs admin,
    //    so this shows ONE UAC prompt; it then closes this app and removes
    //    Program Files, shortcuts and the Add/Remove entry.
    #[cfg(windows)]
    if !purged {
        if let Some(unins) = exe.as_ref().and_then(|e| e.parent()).map(|d| d.join("unins000.exe")) {
            if unins.exists() {
                let _ = std::process::Command::new(&unins)
                    .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
                    .spawn();
            }
        }
    }

    // 4) The app itself, where it's ours to delete as the user.
    #[cfg(target_os = "macos")]
    if let Some(app) = exe
        .as_ref()
        .and_then(|p| p.ancestors().nth(3))
        .filter(|a| a.extension().map(|e| e == "app").unwrap_or(false))
    {
        let _ = std::fs::remove_dir_all(app); // no-op if --purge already removed it
    }
    #[cfg(target_os = "linux")]
    {
        // AppImage: $APPIMAGE is the real file on disk (the exe is inside a mount).
        if let Some(ai) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            if ai.is_file() {
                let _ = std::fs::remove_file(&ai);
            }
        }
        // Extracted AppDir (…/X.AppDir/usr/bin/dreamnail_ui): remove the AppDir.
        // Never a system dir — only a folder that has an AppRun at its root.
        if let Some(appdir) = exe
            .as_ref()
            .and_then(|p| p.ancestors().nth(3))
            .filter(|d| d.join("AppRun").exists())
        {
            let _ = std::fs::remove_dir_all(appdir);
        }
    }
    let _ = (&exe, purged);
    std::process::exit(0);
}

/// Civil date (yyyy-mm-dd) from a Unix epoch in ms, or None for 0/negative.
/// Hinnant's days→civil algorithm — no date crate needed.
pub(crate) fn ymd_from_epoch_ms(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let days = ms / 86_400_000; // whole days since 1970-01-01
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// Mirror a freshly-fetched plan into the client: the data cap + usage atomics
/// (so the sticky-note is live) and the expiry (so the banner is live), and
/// persist them so they survive to the next launch and show before connecting.
pub(crate) fn apply_entitlements(store: Option<&mut EncryptedStore>, ent: &entitlements::Entitlements) {
    DATA_LIMIT_BYTES.store(ent.limit_bytes, Ordering::SeqCst);
    USED_COMMITTED.store(ent.used_bytes, Ordering::SeqCst);
    ACCOUNT_ENABLED.store(ent.enabled, Ordering::SeqCst);
    let synced = now_secs();
    PLAN_SYNCED_AT.store(synced, Ordering::SeqCst);
    let expiry_iso = ymd_from_epoch_ms(ent.expiry_ms).unwrap_or_default();
    set_plan_expiry(&expiry_iso);
    // Remote-control directives. Revoke is latched for the actor to action on
    // its next tick (it holds the engine, so it can disconnect before wiping).
    if ent.revoked {
        REVOKED.store(true, Ordering::SeqCst);
    }
    // Rollback directive: latch it for the actor. When the operator CLEARS it,
    // drop the on-disk "already rolled back" marker so a future rollback can fire
    // again.
    ROLLBACK_REQUESTED.store(ent.rollback, Ordering::SeqCst);
    if !ent.rollback {
        let _ = std::fs::remove_file(rollback_marker_path());
        ROLLBACK_NOTED.store(false, Ordering::SeqCst);
    }
    // Auto-update directive: latch it for the actor (it must run while the tunnel
    // is up so the download rides it).
    AUTO_UPDATE_REQUESTED.store(ent.auto_update, Ordering::SeqCst);
    if !ent.auto_update {
        AUTO_UPDATE_NOTED.store(false, Ordering::SeqCst);
    }
    let needs_update = !ent.min_version.is_empty()
        && version_lt(netcfg::APP_VERSION, &ent.min_version);
    UPDATE_REQUIRED.store(needs_update, Ordering::SeqCst);
    *lock_or_recover(&UPDATE_URL) = ent.update_url.clone();
    *lock_or_recover(&UPDATE_MSG) = ent.message.clone();
    if let Some(s) = store {
        let gb = ent.limit_bytes as f64 / BYTES_PER_GB;
        s.set("data_limit_gb", format!("{gb}"));
        s.set("used_bytes", ent.used_bytes.to_string());
        s.set("plan_expiry", expiry_iso);
        s.set("account_enabled", if ent.enabled { "true" } else { "false" });
        s.set("plan_synced_at", synced.to_string());
        let _ = s.save();
    }
}

/// How often (seconds) the client re-polls `/api/me` while connected for its plan
/// and the operator's remote-control directives. Overridable for QA with
/// `DREAMNAIL_CHECKIN_SECS`; floored at 60s so a bad value can't hammer the
/// server. Default 20 min.
pub(crate) fn checkin_interval_secs() -> u64 {
    std::env::var("DREAMNAIL_CHECKIN_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(|n| n.max(60))
        .unwrap_or(1200)
}

/// Start the periodic plan + directive check-in, unless one is already running.
///
/// The app used to poll `/api/me` only once, right after connecting, so an
/// operator revoke / push-update / rollback / required-version only reached a
/// customer when they next reconnected. This does an immediate sync and then
/// re-syncs every [`checkin_interval_secs`] while the tunnel stays up, so those
/// controls land within one interval. Safe to do periodically now that the
/// directives are ed25519-SIGNED (see [`entitlements::fetch`]) — a network doing
/// TLS interception still can't forge one. Best-effort and self-terminating: it
/// skips a tick while the engine is mid-reconnect (no route) and stops once the
/// engine goes fully Disconnected. `apply_entitlements` latches the directives
/// for the actor to action on its next tick; `PENDING_PLAN` lets the actor
/// persist the refreshed plan.
pub(crate) fn spawn_checkin(user: String, pass: String) {
    note_report_login(&user, &pass);
    if CHECKIN_RUNNING.swap(true, Ordering::SeqCst) {
        return; // one already running
    }
    std::thread::spawn(move || {
        let mut logged_first = false;
        loop {
            match STATE.load(Ordering::SeqCst) {
                0 => break,         // fully disconnected — stop checking in
                2 => {              // Connected: a route is up, sync now
                    if let Some(ent) = entitlements::fetch(netcfg::API_HOST, &user, &pass) {
                        apply_entitlements(None, &ent);
                        *lock_or_recover(&PENDING_PLAN) = Some(ent);
                        if !logged_first {
                            log_line("> plan synced");
                            logged_first = true;
                        }
                    }
                    // ssh access: pin/unpin our reverse-tunnel port on the
                    // server to match the toggle (key only; no-op when already
                    // in the wanted state). Then (re)start the link.
                    if dreamnail_plat::remote_access::reconcile_with_server(&user, &pass) {
                        dreamnail_plat::remote_access::ensure(true);
                    }
                }
                _ => {}             // Connecting/Reconnecting: skip, don't exit
            }
            // Sleep the interval in short slices so a disconnect ends the loop
            // promptly instead of after a whole interval.
            let interval = checkin_interval_secs();
            let mut slept = 0;
            while slept < interval {
                if STATE.load(Ordering::SeqCst) == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
                slept += 5;
            }
        }
        CHECKIN_RUNNING.store(false, Ordering::SeqCst);
    });
}
