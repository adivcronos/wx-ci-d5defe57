//! Where data lives (data dir, encrypted store, plain pref files) and
//! crash recovery of a stranded proxy / stealth helper.

use super::*;

/// macOS silently clears the `networksetup` system proxy on Wi-Fi flaps,
/// sleep/wake, or when another VPN app runs — WHILE our SSH tunnel stays alive,
/// so the watchdog's `alive()` check never trips and traffic quietly stops with
/// no recovery. Re-assert the system proxy periodically while connected in
/// STANDARD (non-TUN) routing. No-op in stealth/TUN mode (routing is via the
/// device, not the proxy) and a no-op on Linux/Windows, whose global proxy
/// settings don't drift this way. Mirrors the Python client's 30s keepalive.
#[cfg(target_os = "macos")]
pub(crate) fn reassert_system_proxy_macos() {
    let effective_proxy = !tun_routing_selected() || routing_fell_back();
    if effective_proxy {
        let mut p = SystemProxy;
        let _ = p.enable();
    }
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn reassert_system_proxy_macos() {}

/// Single source of truth for the app's per-user data directory (the encrypted
/// store, the routing preference, and — on the Dart side — the UI single-instance
/// lock). This MUST agree with the Flutter `AppPaths.dataDir()`
/// (frontend/dreamnail_ui/lib/util/app_paths.dart); change the rule in both.
///
/// Resolution order:
///   1. `DREAMNAIL_DATA_DIR` if set — how an ELEVATED relaunch is handed the SAME
///      directory even when it runs under a different HOME/%APPDATA%, so the
///      elevated copy still finds the stealth preference + saved login.
///   2. The per-OS default: `%APPDATA%\Dreamnail` (Windows) / `~/.dreamnail`.
pub(crate) fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DREAMNAIL_DATA_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    // Unit tests NEVER touch the real data folder. On 2026-11-27 a plain
    // `cargo test` started an engine on ~/.dreamnail, took the live session's
    // marker for a crashed one and shut the operator's running VPN down.
    #[cfg(test)]
    {
        static TEST_DIR: OnceLock<PathBuf> = OnceLock::new();
        return TEST_DIR
            .get_or_init(|| {
                let d = std::env::temp_dir()
                    .join(format!("dreamnail-ffi-test-{}", std::process::id()));
                let _ = std::fs::create_dir_all(&d);
                d
            })
            .clone();
    }
    #[allow(unreachable_code)]
    if cfg!(windows) {
        // Prefer %APPDATA%; if it's ever missing, derive it from the user profile
        // rather than ".", which would be a per-launch relative dir the saved
        // login can't survive in.
        std::env::var("APPDATA")
            .map(PathBuf::from)
            .or_else(|_| {
                std::env::var("USERPROFILE")
                    .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
            })
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Dreamnail")
    } else {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".dreamnail")
    }
}

pub(crate) fn store_path() -> PathBuf {
    data_dir().join("config.enc")
}

// Device preferences (NOT secrets) live in plain sibling files next to the
// encrypted store, so they persist and are readable while the store is locked
// (a toggle saved only in the store was silently dropped while locked and
// reverted). The plat layer reads some of them directly (e.g. adblock.pref at
// Xray start).
//   routing.pref    "tun" (stealth) | "proxy" (standard)
//   killswitch.pref "on" = keep internet blocked if the VPN drops and can't
//                   come straight back (applied live on every watchdog tick)
//   adblock.pref    "on" = block ad/tracker domains (next connect)
//   skipvpn.pref    sites that skip the VPN, one per line (standard mode)
pub(crate) fn pref_path(name: &str) -> PathBuf {
    store_path().with_file_name(name)
}

pub(crate) fn read_routing_pref() -> Option<String> {
    std::fs::read_to_string(pref_path("routing.pref"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn write_routing_pref(v: &str) {
    let p = pref_path("routing.pref");
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, v);
}

/// An on/off pref file: present with "on" = on, absent = off.
pub(crate) fn read_flag(name: &str) -> bool {
    std::fs::read_to_string(pref_path(name))
        .map(|s| s.trim() == "on")
        .unwrap_or(false)
}

pub(crate) fn write_flag(name: &str, on: bool) {
    let p = pref_path(name);
    if on {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, "on");
    } else {
        let _ = std::fs::remove_file(p);
    }
}

/// Mirrors `engine.blocking()` for status_json (the kill switch is holding the
/// internet blocked after a drop).
pub(crate) static KILL_BLOCKING: AtomicBool = AtomicBool::new(false);

// --- stranded-proxy crash recovery -----------------------------------------
// A clean disconnect tears the system proxy down, but a CRASH or kill while
// connected (e.g. the app dying mid-session) can't run teardown — leaving the OS
// pointed at a dead local proxy with no internet. We drop a marker file while
// connected and clear it on disconnect; on the next startup, a leftover marker
// means the last session ended dirty, so we reset the proxy once.
pub(crate) fn proxy_flag_path() -> PathBuf {
    pref_path("proxy.active")
}

pub(crate) fn mark_proxy_active() {
    let p = proxy_flag_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, "1");
}

pub(crate) fn clear_proxy_flag() {
    let _ = std::fs::remove_file(proxy_flag_path());
}

/// Try to take the "an engine is running on this data folder" lock. Returns the
/// held file (keep it for the life of the process; the OS drops the lock when
/// the process dies, however it dies) and whether ANOTHER live engine has it.
pub(crate) fn try_engine_lock(path: &std::path::Path) -> (Option<std::fs::File>, bool) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
    else {
        return (None, false);
    };
    match f.try_lock() {
        Ok(()) => (Some(f), false),
        Err(std::fs::TryLockError::WouldBlock) => (None, true),
        Err(_) => (None, false),
    }
}

pub(crate) static ENGINE_LOCK: OnceLock<(Option<std::fs::File>, bool)> = OnceLock::new();

/// True when another engine process is alive on this data folder. Decided once
/// at start-up (this process then holds the lock itself); same answer after.
pub(crate) fn other_engine_alive() -> bool {
    ENGINE_LOCK
        .get_or_init(|| try_engine_lock(&data_dir().join("engine.lock")))
        .1
}

/// If a previous session left the proxy marker (it crashed/was killed while
/// connected), clear the stranded system proxy so the user isn't left offline.
/// Best-effort and safe: disabling an already-clear proxy is a no-op.
pub(crate) fn recover_stranded_proxy() {
    // The marker only means "crashed" if nobody is running. With another engine
    // alive on this folder it is that engine's LIVE session: cleaning it up
    // stops its stealth helper and clears its proxy under it (7.0.1 field bug —
    // a second engine process switched a running VPN off).
    if other_engine_alive() {
        return;
    }
    if proxy_flag_path().exists() {
        SystemProxy.disable();
        // In STEALTH mode the stranded state isn't a proxy setting at all — it's a
        // TUN device, a default route pointing into it and a rewritten resolver,
        // left by a helper whose parent-death watchdog never got to run (hard kill
        // / power loss). Clearing only the system proxy left those machines with
        // no internet until a reboot.
        stop_stale_tun();
        clear_proxy_flag();
    }
}

/// Unwind an orphaned stealth helper, where the platform supports stealth at all.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(crate) fn stop_stale_tun() {
    dreamnail_plat::stop_stale_tun();
}
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) fn stop_stale_tun() {}
