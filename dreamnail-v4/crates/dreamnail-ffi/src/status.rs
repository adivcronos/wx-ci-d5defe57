//! Fast-path answers served without the actor: status, proxy status,
//! leak test, ping.

use super::*;

// --- request dispatch (fast-path for status/proxy_status/health) -----------
pub(crate) fn status_json() -> Value {
    let st = STATE.load(Ordering::SeqCst);
    let connected = st == 2;
    let uptime = if connected {
        now_secs().saturating_sub(CONNECTED_AT.load(Ordering::SeqCst))
    } else {
        0
    };
    let ping = PING_MS.load(Ordering::SeqCst);
    // Between backoff attempts the engine sits in Disconnected, but from the
    // user's view we're still "Reconnecting…" — so a pending auto-retry counts as
    // connecting and carries its attempt number.
    let retry_attempt = RECONNECT_ATTEMPT.load(Ordering::SeqCst);
    let retrying = retry_attempt > 0;
    let update_progress = {
        let (done, total) = dreamnail_plat::updater::download_progress();
        if total > 0 { Some((done as f64 / total as f64).min(1.0)) } else { None::<f64> }
    };
    json!({
        "connected": connected,
        "connecting": st == 1 || st == 3 || retrying,
        // A silent update is installed and the new build relaunches in ~3s.
        "restart_for_update": OTA_RESTART.load(Ordering::SeqCst),
        // A silent install is running right now ("" = no): the UI shows a calm
        // "updating to vX — reopening in a moment" line, and a Connect pressed
        // meanwhile is refused without an error banner.
        // Plain-English reason the last automatic update didn't go through.
        "update_problem": lock_or_recover(&UPDATE_PROBLEM).clone(),
        // Download in progress: version + fraction done (null = size unknown).
        "update_downloading": lock_or_recover(&OTA_DOWNLOADING).clone(),
        "update_progress": update_progress,
        "update_installing": if OTA_INSTALLING.load(Ordering::SeqCst) {
            lock_or_recover(&OTA_INSTALLING_VERSION).clone()
        } else {
            String::new()
        },
        // Kill switch is holding the internet blocked after a drop.
        "kill_switch_blocking": !connected && KILL_BLOCKING.load(Ordering::SeqCst),
        // Remote-access reverse link is live (this device is reachable from the
        // owner's server). Only meaningful on a provisioned machine.
        "remote_access_live": dreamnail_plat::remote_access::is_live(),
        "uptime_seconds": uptime,
        "download_bps": if connected { DOWN_BPS.load(Ordering::SeqCst) } else { 0 },
        "upload_bps": if connected { UP_BPS.load(Ordering::SeqCst) } else { 0 },
        "session_down_bytes": if connected { SESSION_DOWN.load(Ordering::SeqCst) } else { 0 },
        "session_up_bytes": if connected { SESSION_UP.load(Ordering::SeqCst) } else { 0 },
        // Data cap (0 = no cap) + usage this cycle = committed past sessions plus
        // the live session's bytes. Drives the sticky-note on the VPN screen.
        "data_limit_bytes": DATA_LIMIT_BYTES.load(Ordering::SeqCst),
        "data_used_bytes": USED_COMMITTED.load(Ordering::SeqCst)
            + if connected {
                SESSION_DOWN.load(Ordering::SeqCst) + SESSION_UP.load(Ordering::SeqCst)
            } else {
                0
            },
        // Plan expiry (ISO yyyy-mm-dd, "" = none), synced from the server or set
        // manually — drives the renewal banner live.
        "plan_expiry": get_plan_expiry(),
        // For the "My Plan" panel: account status + when the plan was last
        // synced from the server (epoch secs, 0 = never synced on this device).
        "account_enabled": ACCOUNT_ENABLED.load(Ordering::SeqCst),
        "plan_synced_at": PLAN_SYNCED_AT.load(Ordering::SeqCst),
        // Remote-control: the client is older than the operator's required
        // minimum version → the UI shows an "update required" prompt with a
        // download link + optional message. (revoke needs no UI: the app wipes
        // itself and exits on the actor's next tick.)
        "update_required": UPDATE_REQUIRED.load(Ordering::SeqCst),
        // The required update installs itself (operator auto-update directive,
        // or the background OTA loop) — the UI says "updating automatically"
        // and shows NO download link. False once an attempt failed.
        // (Only worked out while an update is required: the status poll runs
        // every second and silent_possible() looks at files on disk.)
        "update_auto": UPDATE_REQUIRED.load(Ordering::SeqCst)
            && update_installs_itself(
                true,
                AUTO_UPDATE_REQUESTED.load(Ordering::SeqCst),
                ota_enabled() && std::env::var_os("DREAMNAIL_NO_OTA").is_none(),
                dreamnail_plat::ota::silent_possible(),
                AUTO_UPDATE_FAILED.load(Ordering::SeqCst),
            ),
        "update_url": lock_or_recover(&UPDATE_URL).clone(),
        "update_message": lock_or_recover(&UPDATE_MSG).clone(),
        // Real RTT to the server while connected (drives the signal/quality
        // indicator); null until the first probe lands or when disconnected.
        "ping_ms": if connected && ping > 0 { Some(ping) } else { None::<u32> },
        "last_error": get_error(),
        // Receipt for the last connection, shown after disconnect; null while
        // connected or before any session has ended.
        "last_session": if connected {
            Value::Null
        } else {
            lock_or_recover(&LAST_SESSION).clone().unwrap_or(Value::Null)
        },
        "reconnect_attempt": if retrying { Some(retry_attempt) } else { None::<u32> },
        // Other VPNs / system proxies that may conflict (latest check).
        "vpn_conflicts": findings_json(&lock_or_recover(&CONFLICTS)),
    })
}

/// TCP round-trip to the server as a latency signal — on the port the tunnel
/// actually uses (22, or 443 when the backup door is in use because this
/// network blocks 22). Returns 0 on failure/timeout. Cheap and root-free.
pub(crate) fn measure_ping() -> u32 {
    use std::net::{TcpStream, ToSocketAddrs};
    let addr = format!("{}:{}", netcfg::EXPECTED_EXIT_IP, dreamnail_plat::tunnel_port());
    let sa = match addr.to_socket_addrs().ok().and_then(|mut it| it.next()) {
        Some(sa) => sa,
        None => return 0,
    };
    let start = std::time::Instant::now();
    match TcpStream::connect_timeout(&sa, Duration::from_secs(3)) {
        Ok(_) => start.elapsed().as_millis().min(u32::MAX as u128).max(1) as u32,
        Err(_) => 0,
    }
}

pub(crate) fn proxy_status_json() -> Value {
    let connected = STATE.load(Ordering::SeqCst) == 2;
    // stealth requested, but fell back to the system proxy (no admin/root)?
    let fell_back = tun_routing_selected() && routing_fell_back();
    let routing_mode = if tun_routing_selected() && !fell_back {
        "tun"
    } else {
        "proxy"
    };
    json!({
        "proxy_set": connected,
        "proxy_applied": connected,
        "proxy_method": routing_mode,
        "verified_ip": if connected { Some(netcfg::EXPECTED_EXIT_IP) } else { None },
        "expected_ip": netcfg::EXPECTED_EXIT_IP,
        "verified": connected,
        // stealth surfacing for the UI:
        "routing_mode": routing_mode,
        "stealth_fell_back": fell_back,
        // Fell back because only the Cloudflare door works here (not an admin issue).
        "stealth_ws_door": fell_back && dreamnail_plat::ws_door_active(),
    })
}

pub(crate) fn leak_test_json() -> Value {
    let connected = STATE.load(Ordering::SeqCst) == 2;
    let tun = connected && tun_routing_selected() && !routing_fell_back();
    // Standard mode: our proxy is in effect unless the conflict detector sees a
    // DIFFERENT system proxy configured (it never reports our own endpoint).
    let foreign_proxy = lock_or_recover(&CONFLICTS)
        .iter()
        .any(|f| f.kind.as_str() == "proxy");
    let checks = diag::run_all(diag::Session {
        connected,
        tun,
        proxy_applied: connected && !tun && !foreign_proxy,
    });
    log_line("> leak test run");
    json!({
        "connected": connected,
        "tun": tun,
        "checks": checks
            .iter()
            .map(|c| json!({
                "key": c.key,
                "title": c.title,
                "level": c.level.as_str(),
                "detail": c.detail,
            }))
            .collect::<Vec<_>>(),
    })
}
