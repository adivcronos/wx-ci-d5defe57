//! Dreamnail v4 FFI — the boundary the Flutter app calls in-process (Phase B).
//!
//! One generic entry point, `dn_request(json) -> json`, backed by a small
//! [`Backend`] (engine + encrypted store) that runs on ONE dedicated actor
//! thread. FFI calls send a `{method, args}` request and get a JSON reply, so
//! the non-Send engine never crosses threads and there are no shared-state
//! locks around it. This replaces the v2 localhost HTTP backend method-for-
//! method, so the Dart `ApiClient` keeps the same surface with no separate
//! process, port, or token.
//!
//! `status`/`proxy_status`/`health` are answered from shared atomics WITHOUT
//! going through the actor, so the UI's 2s status poll stays instant even while a
//! multi-second `connect()` is running on the actor.

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dreamnail_core::ports::EngineError;
use dreamnail_core::{Credentials, Engine, Proxy, State};
use dreamnail_plat::{
    cancel, conflict, diag, elevation, entitlements, netcfg, netid, report, routing_fell_back,
    set_tun_routing, shortcut, traffic, tun_routing_selected,
    updater, EncryptedStore, HttpRouter, ModalProxy, RusshTunnel, SystemProxy, TunnelConfig,
    XrayProcess,
};
use serde_json::{json, Value};

// Where things live (each file starts with a one-line summary):
mod actor; //     the engine thread + 3 s watchdog loop
mod autonet; //   auto-connect on untrusted networks
mod backend; //   the handler for every UI command (connect, settings, …)
mod conflicts; // other VPN / proxy detection
mod errors; //    connect errors → retry? / report category / plain English
mod logs; //      activity log, connect timings, report log lines
mod prefs; //     data dir, plain pref files, crash recovery
mod remote; //    operator check-in + remote wipe
mod shared; //    lock-free status atomics + small shared helpers
mod status; //    fast-path status / proxy status / leak test / ping
mod updates; //   update failures, operator update/rollback, silent OTA loop
use actor::*;
use autonet::*;
use backend::*;
use conflicts::*;
use errors::*;
use logs::*;
use prefs::*;
use remote::*;
use shared::*;
use status::*;
use updates::*;

/// Dispatch a `{method, args}` request to JSON. Public so flutter_rust_bridge or
/// tests can call it directly.
pub fn request(method: &str, args: Value) -> String {
    match method {
        "health" => json!({"ok": true}).to_string(),
        "status" => status_json().to_string(),
        "proxy_status" => proxy_status_json().to_string(),
        // Runs on the caller's (background-isolate) thread, never queued behind
        // a long connect on the engine actor.
        "check_conflicts" => json!({"conflicts": findings_json(&run_conflict_check())}).to_string(),
        // The network we're on, for "trust this network" in Settings.
        "current_network" => match netid::current() {
            Some(n) => json!({"id": n.id, "label": n.label, "kind": n.kind}),
            None => json!({"id": null}),
        }
        .to_string(),
        // One-click leak test (several seconds of network probes — always called
        // from the background isolate, never queued behind a connect).
        "leak_test" => leak_test_json().to_string(),
        // Boss key on Wayland desktops (see plat::shortcut).
        "boss_shortcut_status" => {
            let trigger = boss_trigger();
            let needed = shortcut::needed();
            json!({
                "needed": needed,
                "desktop": shortcut::desktop().as_str(),
                "can_auto": needed && shortcut::can_auto(),
                "installed": needed && shortcut::installed(&trigger),
                "command": shortcut::manual_command(&trigger),
            })
            .to_string()
        }
        "install_boss_shortcut" => match shortcut::install(&boss_trigger()) {
            Ok(()) => {
                log_line("> quick-hide shortcut added to the desktop (Ctrl+Alt+Esc)");
                json!({"success": true, "error": null})
            }
            Err(e) => json!({"success": false, "error": e}),
        }
        .to_string(),
        "remove_boss_shortcut" => match shortcut::remove(&boss_trigger()) {
            Ok(()) => json!({"success": true, "error": null}),
            Err(e) => json!({"success": false, "error": e}),
        }
        .to_string(),
        _ => {
            // A disconnect must not queue politely behind the connect it is
            // cancelling: raise the abort flag FIRST, so every slow wait inside
            // the in-flight bring-up (SSH handshake, Xray readiness, and above all
            // the stealth elevation prompt) gives up and frees the engine thread.
            if method == "disconnect" {
                cancel::request_abort();
            }
            let sender = match actor() {
                Some(s) => s,
                None => return json!({"error": "engine unavailable"}).to_string(),
            };
            let (tx, rx) = sync_channel(1);
            let req = Request {
                method: method.to_string(),
                args,
                reply: tx,
            };
            if sender.send(req).is_err() {
                return json!({"error": "engine gone"}).to_string();
            }
            // Bounded, so a wedged step can never hang the caller forever. The
            // budget is generous because a legitimate stealth connect includes
            // human time at the elevation prompt.
            match rx.recv_timeout(Duration::from_secs(180)) {
                Ok(reply) => reply,
                Err(_) => json!({"error": "the local service is busy — try again"}).to_string(),
            }
        }
    }
}

/// Start the engine actor (idempotent).
pub fn init() {
    let _ = actor();
    start_ota_loop();
}

// --- C ABI -----------------------------------------------------------------
fn cstr_in(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
fn cstr_out(s: String) -> *mut c_char {
    CString::new(s).unwrap_or_default().into_raw()
}

/// Start the engine actor.
#[no_mangle]
pub extern "C" fn dn_init() {
    init();
}

/// Handle a request. Input JSON: `{"method": "...", "args": {...}}`. Returns an
/// owned JSON string (free it with dn_free_string).
///
/// # Safety
/// `input` must be NULL or a valid NUL-terminated UTF-8 pointer.
#[no_mangle]
pub unsafe extern "C" fn dn_request(input: *const c_char) -> *mut c_char {
    let raw = cstr_in(input);
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let method = parsed["method"].as_str().unwrap_or("");
    let args = parsed.get("args").cloned().unwrap_or(Value::Null);
    cstr_out(request(method, args))
}

/// Free a string returned by this library.
///
/// # Safety
/// `p` must be NULL or a pointer previously returned by this library, not freed.
#[no_mangle]
pub unsafe extern "C" fn dn_free_string(p: *mut c_char) {
    if !p.is_null() {
        let _ = CString::from_raw(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 7.0.1 bug: with min_version raised and auto_update on, the banner told
    // customers to copy a download link while the update installed itself.
    #[test]
    fn required_update_installs_itself_when_it_can() {
        // directive on, silent install possible, nothing failed → automatic
        assert!(update_installs_itself(true, true, false, true, false));
        // background OTA loop alone is enough too
        assert!(update_installs_itself(true, false, true, true, false));
    }

    #[test]
    fn required_update_needs_the_link_otherwise() {
        // not required → never "updating" at all
        assert!(!update_installs_itself(false, true, true, true, false));
        // nothing will fetch it (directive off, OTA turned off)
        assert!(!update_installs_itself(true, false, false, true, false));
        // can't install without the customer (.deb with no remembered admin)
        assert!(!update_installs_itself(true, true, true, false, false));
        // an attempt failed this run → show the link again
        assert!(!update_installs_itself(true, true, true, true, true));
    }

    #[test]
    fn up_to_date_build_is_not_required_to_update() {
        assert!(!version_lt(netcfg::APP_VERSION, netcfg::APP_VERSION));
        assert!(!version_lt("7.0.1", "7.0.0"));
        assert!(version_lt("6.5.15", "7.0.0"));
    }

    #[test]
    fn status_reports_update_auto_false_when_no_update_required() {
        let s = request("status", Value::Null);
        assert!(s.contains("\"update_auto\":false"), "{s}");
    }

    #[test]
    fn status_is_disconnected_initially() {
        let s = request("status", Value::Null);
        assert!(s.contains("\"connected\":false"));
    }

    #[test]
    fn health_ok() {
        assert!(request("health", Value::Null).contains("\"ok\":true"));
    }

    #[test]
    fn conflict_check_shape_and_status_field() {
        // The UI depends on both: an explicit check, and the latest result
        // riding along in every status poll.
        let c: Value = serde_json::from_str(&request("check_conflicts", Value::Null)).unwrap();
        assert!(c["conflicts"].is_array());
        let s: Value = serde_json::from_str(&request("status", Value::Null)).unwrap();
        assert!(s["vpn_conflicts"].is_array());
    }

    #[test]
    fn unknown_method_errors() {
        assert!(request("nope", json!({})).contains("unknown method"));
    }

    #[test]
    fn settings_defaults_when_locked() {
        let s = request("settings", Value::Null);
        assert!(s.contains("\"timeout_minutes\":5"));
        assert!(s.contains("\"auto_reconnect_enabled\":true"));
    }

    #[test]
    fn transient_matches_reset_and_timeout_across_os() {
        // Linux reset — the exact shape our earlier engine log showed.
        assert!(is_transient_conn_error(
            "tunnel error: IO(Os { code: 104, kind: ConnectionReset, message: \"Connection reset by peer\" })"
        ));
        // macOS reset (os error 54) via Display prose.
        assert!(is_transient_conn_error(
            "tunnel error: connection reset by peer (os error 54)"
        ));
        // Windows reset — localised prose, but kind + WSA code are stable. This is
        // the case the old substring match missed entirely.
        assert!(is_transient_conn_error(
            "tunnel error: IO(Os { code: 10054, kind: ConnectionReset, \
             message: \"An existing connection was forcibly closed by the remote host.\" })"
        ));
        // Windows timeout.
        assert!(is_transient_conn_error(
            "tunnel error: Os { code: 10060, kind: TimedOut, message: \"...\" }"
        ));
        // Our own connect-timeout message + a handshake EOF.
        assert!(is_transient_conn_error("tunnel error: connect timed out"));
        assert!(is_transient_conn_error("tunnel error: kind: UnexpectedEof"));
    }

    #[test]
    fn transient_ignores_real_failures() {
        // Bad credentials must NEVER be retried (would waste time / lock accounts).
        assert!(!is_transient_conn_error("invalid credentials"));
        // A route mismatch is a real, non-transient failure.
        assert!(!is_transient_conn_error(
            "traffic not routing: expected 66.226.144.136, got 9.9.9.9"
        ));
        assert!(!is_transient_conn_error(
            "local service error: empty username → no VLESS id"
        ));
    }
    #[test]
    fn friendly_errors_are_plain_and_never_leak_the_server() {
        use EngineError as E;
        let t = |s: &str| E::Tunnel(s.into());
        let cases: Vec<(EngineError, &str)> = vec![
            (E::Auth, "Wrong username or password"),
            (E::RouteMismatch { expected: "66.226.144.136".into(), got: "9.9.9.9".into() },
                "isn't going through the VPN"),
            // russh Debug text as the adapter wraps it, per OS.
            (t(r#"IO(Os { code: 111, kind: ConnectionRefused, message: "Connection refused" })"#),
                "refused the connection"),
            (t(r#"IO(Os { code: 61, kind: ConnectionRefused, message: "Connection refused" })"#),
                "refused the connection"),
            (t(r#"IO(Os { code: 10061, kind: ConnectionRefused, message: "No connection could be made" })"#),
                "refused the connection"),
            (t(r#"IO(Os { code: 101, kind: NetworkUnreachable, message: "Network is unreachable" })"#),
                "No internet connection"),
            (t(r#"IO(Os { code: 65, kind: HostUnreachable, message: "No route to host" })"#),
                "No internet connection"),
            (t(r#"IO(Os { code: 10051, kind: NetworkUnreachable, message: "unreachable" })"#),
                "No internet connection"),
            (t("connect timed out"), "isn't responding"),
            (t("UnknownKey"), "identity couldn't be verified"),
            (t("Disconnect"), "dropped"),
            (t(r#"IO(Kind(ConnectionReset))"#), "dropped"),
            (t("bind 127.0.0.1:10809: Address already in use (os error 98)"), "network port"),
            (t("something novel"), "Couldn't reach the server"),
            (E::Xray("spawn /opt/Dreamnail/xray: No such file or directory (os error 2)".into()),
                "missing or was blocked"),
            (E::Xray("local service did not become ready (SOCKS never opened)".into()),
                "Couldn't start the secure connection"),
            (E::Proxy("cancelled".into()), "cancelled"),
            (E::Proxy("route probe failed: error sending request".into()),
                "couldn't confirm your traffic"),
            (E::Proxy("no supported desktop proxy backend (need GNOME gsettings or KDE kwriteconfig)".into()),
                "WHOLE SYSTEM"),
            (E::Proxy("failed to write WinINET registry".into()), "network settings"),
        ];
        for (err, want) in cases {
            let got = friendly_error(&err);
            assert!(got.contains(want), "{err:?} → {got:?}, wanted {want:?}");
            // Nothing technical or identifying may reach the screen.
            for bad in ["66.226", "127.0.0.1", "os error", "Os {", "/opt", "error:"] {
                assert!(!got.contains(bad), "{err:?} leaked {bad:?} in {got:?}");
            }
        }
    }

    #[test]
    fn session_receipt_summarises_a_real_session_only() {
        // No receipt for a session that never connected (CONNECTED_AT == 0).
        CONNECTED_AT.store(0, Ordering::SeqCst);
        *lock_or_recover(&LAST_SESSION) = None;
        record_session_receipt(0);
        assert!(lock_or_recover(&LAST_SESSION).is_none());

        // A real session: totals add up and drops carry through.
        CONNECTED_AT.store(now_secs().saturating_sub(120), Ordering::SeqCst);
        SESSION_DOWN.store(3_000, Ordering::SeqCst);
        SESSION_UP.store(1_000, Ordering::SeqCst);
        record_session_receipt(2);
        let r = lock_or_recover(&LAST_SESSION).clone().unwrap();
        assert!(r["duration_seconds"].as_u64().unwrap() >= 120);
        assert_eq!(r["down_bytes"], 3_000);
        assert_eq!(r["up_bytes"], 1_000);
        assert_eq!(r["total_bytes"], 4_000);
        assert_eq!(r["drops"], 2);

        // Cleared for the next connect.
        CONNECTED_AT.store(0, Ordering::SeqCst);
        *lock_or_recover(&LAST_SESSION) = None;
    }

    #[test]
    fn report_hint_is_a_closed_set_and_never_leaks() {
        use EngineError as E;
        // Every category/hint must come from these fixed lists — proof that no
        // raw error text (which could hold an IP / path / credential) escapes.
        const CATS: &[&str] = &["auth", "tunnel", "xray", "proxy", "route", "other"];
        const HINTS: &[&str] = &[
            "bad_credentials", "exit_mismatch", "unsupported_os", "host_key_mismatch",
            "refused", "no_internet", "port_in_use", "server_timeout", "dropped",
            "unreachable", "binary_missing_or_blocked", "not_ready", "cancelled",
            "verify_failed", "unsupported_desktop", "apply_failed",
        ];
        let samples = [
            E::Auth,
            E::RouteMismatch { expected: "66.226.144.136".into(), got: "9.9.9.9".into() },
            E::Unsupported("x"),
            E::Tunnel("UnknownKey".into()),
            E::Tunnel(r#"IO(Os { code: 111, kind: ConnectionRefused })"#.into()),
            E::Tunnel(r#"IO(Os { code: 101, kind: NetworkUnreachable })"#.into()),
            E::Tunnel("bind 127.0.0.1:10809: Address already in use".into()),
            E::Tunnel("connect timed out".into()),
            E::Tunnel("Disconnect".into()),
            E::Tunnel("mystery".into()),
            E::Xray("spawn /opt/x: No such file".into()),
            E::Xray("not ready".into()),
            E::Proxy("cancelled".into()),
            E::Proxy("route probe failed".into()),
            E::Proxy("no supported desktop proxy backend".into()),
            E::Proxy("failed to write WinINET registry".into()),
        ];
        for e in samples {
            let (c, h) = report_hint(&e);
            assert!(CATS.contains(&c), "category {c:?} not in the closed set");
            assert!(HINTS.contains(&h), "hint {h:?} not in the closed set");
        }
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::*;

    // "Once a connect has happened, the background updater must NOT restart."
    #[test]
    fn install_only_starts_when_nothing_is_up_or_coming_up() {
        // (state, pending reconnect attempt) → may an install start?
        // 0 = disconnected, 1 = connecting, 2 = connected, 3 = reconnecting.
        assert!(install_may_start(0, 0), "idle");
        assert!(!install_may_start(1, 0), "a connect is in progress");
        assert!(!install_may_start(2, 0), "connected");
        assert!(!install_may_start(3, 0), "reconnecting");
        assert!(!install_may_start(0, 1), "dropped, auto-reconnect pending");
        assert!(!install_may_start(0, 7), "dropped, still retrying");
        assert!(!install_may_start(2, 1));
    }

    // Safety net: if a restart ever does catch a live session, the new build
    // must be able to bring it back; with no session there is nothing to save.
    #[test]
    fn resume_is_saved_only_for_a_live_session_before_a_restart() {
        assert!(resume_before_restart(true, true));
        assert!(!resume_before_restart(true, false), "nothing was connected");
        assert!(!resume_before_restart(false, true), "an ordinary disconnect");
        assert!(!resume_before_restart(false, false));
    }

    #[test]
    fn update_at_launch_truth_table() {
        // on, can install silently, alone, a normal start → update right away
        assert!(update_at_launch(true, true, false, false));
        // silent updates off (auto_update.pref=off)
        assert!(!update_at_launch(false, true, false, false));
        // this install needs the customer (.deb with no remembered admin)
        assert!(!update_at_launch(true, false, false, false));
        // a second engine on the same folder must never update the app
        assert!(!update_at_launch(true, true, true, false));
        // just restarted BY an update: bring the VPN back, don't loop
        assert!(!update_at_launch(true, true, false, true));
    }

    #[test]
    fn status_says_no_install_is_running() {
        let s = request("status", Value::Null);
        assert!(s.contains("\"update_installing\":\"\""), "{s}");
    }

    // 2026-11-27: a second engine process (a test run) found the live session's
    // marker and "recovered" it — stopping the running VPN's stealth helper.
    #[test]
    fn a_live_engine_blocks_a_second_ones_crash_cleanup() {
        let dir = std::env::temp_dir().join(format!("dn-lock-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("engine.lock");
        let (first, blocked) = try_engine_lock(&path);
        assert!(first.is_some() && !blocked, "first engine takes the lock");
        let (second, blocked) = try_engine_lock(&path);
        assert!(second.is_none() && blocked, "second engine sees a live one");
        drop(first); // the first engine exits (or crashes — the OS drops it)
        let (third, blocked) = try_engine_lock(&path);
        assert!(third.is_some() && !blocked, "after a crash, cleanup may run");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unit_tests_never_use_the_real_data_folder() {
        if std::env::var("DREAMNAIL_DATA_DIR").map(|d| !d.is_empty()).unwrap_or(false) {
            return; // explicitly pointed somewhere; nothing to prove
        }
        let d = data_dir();
        assert!(d.starts_with(std::env::temp_dir()), "{}", d.display());
        assert!(!d.ends_with(".dreamnail") && !d.ends_with("Dreamnail"));
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    // The hidden layer locks itself when the customer goes back to the weather
    // screen; a VPN left on there must still come back after an update.
    /// Tests here that depend on (or change) where the data folder is must not
    /// overlap.
    static DATA_DIR_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn resume_login_is_saved_while_the_store_is_locked() {
        let _g = lock_or_recover(&DATA_DIR_LOCK);
        let dd = Tmp::new();
        std::env::set_var("DREAMNAIL_DATA_DIR", dd.path());
        // A real store on disk, closed (the hidden layer is locked).
        let mut made = EncryptedStore::open(store_path(), "launch-pw").unwrap();
        made.set("remember", "false");
        made.save().unwrap();
        drop(made);
        let mut locked: Option<EncryptedStore> = None;
        // Wrong / unknown password: nothing saved, no flag.
        save_resume_even_locked(&mut locked, None, Some(("u".into(), "p".into())));
        save_resume_even_locked(&mut locked, Some("wrong"), Some(("u".into(), "p".into())));
        assert!(!resume_flag_path().exists());
        // The password it was last unlocked with: saved, flag written, still locked.
        save_resume_even_locked(&mut locked, Some("launch-pw"), Some(("portkey-x".into(), "secret".into())));
        assert!(locked.is_none(), "the hidden layer stays locked");
        assert!(resume_flag_path().exists());
        let mut s = EncryptedStore::open(store_path(), "launch-pw").unwrap();
        assert_eq!(take_resume(&mut s, now_secs()), Some(("portkey-x".into(), "secret".into())));
        std::env::remove_var("DREAMNAIL_DATA_DIR");
    }

    struct Tmp(std::path::PathBuf);
    impl Tmp {
        fn new() -> Self {
            use std::sync::atomic::AtomicU32;
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "dn-resume-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store() -> (Tmp, EncryptedStore) {
        let d = Tmp::new();
        let s = EncryptedStore::open(d.path().join("c.enc"), "pw").unwrap();
        (d, s)
    }

    #[test]
    fn resume_login_round_trip_and_wiped() {
        let _g = lock_or_recover(&DATA_DIR_LOCK);
        let (_d, mut s) = store();
        // save_resume writes the flag into data_dir(); point it at a temp dir.
        let dd = Tmp::new();
        std::env::set_var("DREAMNAIL_DATA_DIR", dd.path());
        save_resume(Some(&mut s), Some(("portkey-x".into(), "secret".into())));
        assert!(dd.path().join("resume_connect").exists());
        // The flag holds no secrets.
        let flag = std::fs::read_to_string(dd.path().join("resume_connect")).unwrap();
        assert!(!flag.contains("secret") && !flag.contains("portkey-x"));
        std::env::remove_var("DREAMNAIL_DATA_DIR");
        let now = now_secs();
        assert_eq!(take_resume(&mut s, now), Some(("portkey-x".into(), "secret".into())));
        // Taken once: gone from the store afterwards.
        assert_eq!(take_resume(&mut s, now), None);
        assert!(s.get("resume_pass").is_none());
    }

    #[test]
    fn stale_or_missing_resume_does_nothing() {
        let (_d, mut s) = store();
        s.set("resume_user", "u");
        s.set("resume_pass", "p");
        s.set("resume_at", "1000");
        assert_eq!(take_resume(&mut s, 1000 + RESUME_WINDOW_SECS + 1), None);
        let (_d2, mut empty) = store();
        assert_eq!(take_resume(&mut empty, now_secs()), None);
        save_resume(None, Some(("u".into(), "p".into())));
        save_resume(Some(&mut empty), None);
        assert!(empty.get("resume_user").is_none());
    }
}
