//! The single engine thread: request channel, start-up recovery, and the
//! 3 s watchdog loop (reconnect, throughput, auto-retry, auto-connect).

use super::*;

// --- actor -----------------------------------------------------------------
pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) args: Value,
    pub(crate) reply: SyncSender<String>,
}
pub(crate) static ENGINE: OnceLock<Mutex<Option<SyncSender<Request>>>> = OnceLock::new();

/// The channel to the engine thread, or `None` if that thread could not be
/// started. Failing to spawn is survivable — the disguise still runs and every
/// request answers with a clean error — so it must not be an `.expect()` that
/// aborts the process.
pub(crate) fn actor() -> Option<SyncSender<Request>> {
    let slot = ENGINE.get_or_init(|| {
        let (tx, rx) = sync_channel::<Request>(8);
        match std::thread::Builder::new()
            .name("dreamnail-engine".into())
            .spawn(move || engine_loop(rx))
        {
            Ok(_) => Mutex::new(Some(tx)),
            Err(_) => Mutex::new(None),
        }
    });
    lock_or_recover(slot).clone()
}

/// Strip `com.apple.quarantine` from our own `.app` bundle so the bundled xray
/// and tun-helper aren't Gatekeeper-blocked when spawned. No-op off macOS.
#[cfg(target_os = "macos")]
pub(crate) fn clear_own_quarantine() {
    if let Ok(exe) = std::env::current_exe() {
        // exe = <App>.app/Contents/MacOS/<bin>; the bundle root is 3 levels up.
        if let Some(bundle) = exe.ancestors().nth(3) {
            let _ = std::process::Command::new("/usr/bin/xattr")
                .args(["-dr", "com.apple.quarantine"])
                .arg(bundle)
                .status();
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn clear_own_quarantine() {}

pub(crate) fn engine_loop(rx: Receiver<Request>) {
    let tunnel = match RusshTunnel::new(TunnelConfig::default()) {
        Ok(t) => t,
        Err(_) => {
            for req in rx.iter() {
                let _ = req
                    .reply
                    .send(json!({"error": "engine unavailable"}).to_string());
            }
            return;
        }
    };
    let engine = Engine::new(
        Box::new(tunnel),
        Box::new(XrayProcess::default()),
        // ModalProxy picks stealth (TUN) or standard (system proxy) per the
        // stored setting, falling back to standard if stealth can't start.
        Box::new(ModalProxy::default()),
        Box::new(HttpRouter),
        netcfg::EXPECTED_EXIT_IP,
    );
    let mut backend = Backend {
        engine,
        store: None,
        creds: None,
        unlock_pw: None,
    };

    // macOS Gatekeeper: a bundle unzipped from a downloaded .dmg carries
    // com.apple.quarantine on EVERY binary inside it. Right-click→Open clears it
    // only for the app's main executable, not the sibling xray / tun-helper — so
    // those get silently killed when we spawn them (stealth's TUN never comes up).
    // Strip it from our whole bundle, once, at startup. Best-effort + user-level.
    clear_own_quarantine();

    // If the last session crashed/was killed while connected, the OS proxy is
    // stranded — clear it before servicing requests so the user isn't offline.
    recover_stranded_proxy();
    log_line(format!(
        "> engine ready — dreamnail v{}",
        netcfg::APP_VERSION
    ));

    // Counts 3s watchdog ticks so periodic upkeep (the macOS proxy keepalive) can
    // run on a coarser cadence than the tick itself.
    let mut tick: u32 = 0;
    // Last throughput sample: (uploaded, downloaded, when). The counters are
    // monotonic and zeroed at connect, so a saturating delta over the real elapsed
    // time gives the rate without any special-casing around a reset.
    let mut last_bytes = (0u64, 0u64);
    let mut last_at = std::time::Instant::now();
    // Separate tick counter for the untrusted-network watcher (runs whatever the
    // connection state; `tick` above only advances while connected).
    let mut net_tick: u32 = 0;
    loop {
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(req) => {
                let out = backend.handle(&req.method, &req.args);
                KILL_BLOCKING.store(backend.engine.blocking(), Ordering::SeqCst);
                let _ = req.reply.send(out.to_string());
            }
            Err(RecvTimeoutError::Timeout) => {
                // Watchdog: reconnect a dropped link, keep shared status fresh.
                backend.engine.set_kill_switch(read_flag("killswitch.pref"));
                let prev = STATE.load(Ordering::SeqCst);
                let recovered_before = backend.engine.recoveries();
                // Nobody pressed anything: a recovery must never wait at an
                // admin-password box (see set_stealth_no_prompt).
                dreamnail_plat::set_stealth_no_prompt(true);
                let polled = backend.engine.poll();
                dreamnail_plat::set_stealth_no_prompt(false);
                log_timings("reconnect", backend.engine.last_timings(), polled.is_ok());
                if let Err(e) = polled {
                    // The link dropped and the one-shot recovery failed. Say WHY
                    // on screen — before, the UI just flipped to disconnected.
                    log_line(format!("> reconnect failed: {e}"));
                    set_error(Some(format!(
                        "Connection lost and couldn't reconnect. {}",
                        friendly_error(&e)
                    )));
                }
                set_state(backend.engine.state());
                KILL_BLOCKING.store(backend.engine.blocking(), Ordering::SeqCst);
                // Keep the opt-in remote-access reverse link in step with the
                // connection: up while connected (and enabled+provisioned), down
                // otherwise. Idempotent — only acts on a real change.
                dreamnail_plat::remote_access::ensure(
                    backend.engine.state() == State::Connected,
                );
                if backend.engine.recoveries() != recovered_before {
                    // A drop + successful recovery happens inside ONE poll, so the
                    // state never visibly leaves Connected — log it here instead.
                    // Stealth may have been re-launched (new TUN name) or fallen
                    // back to the system proxy, so re-derive our own interfaces.
                    log_line("> link dropped — reconnected");
                    if tun_routing_selected() && routing_fell_back() {
                        log_line("> stealth could not restart — using standard routing");
                    }
                    refresh_own_ifaces();
                    spawn_conflict_check();
                }
                let now = STATE.load(Ordering::SeqCst);
                if now != prev {
                    // Only log watchdog-driven transitions (manual connect/
                    // disconnect are logged in their handlers). 2=Connected,
                    // 3=Reconnecting, 0=Disconnected.
                    match now {
                        3 => log_line("> link dropped — reconnecting"),
                        2 if prev == 3 => log_line("> reconnected"),
                        0 if prev != 0 => log_line("> connection lost"),
                        _ => {}
                    }
                }
                // Link lost for good (watchdog gave up): leave a receipt, exactly
                // like a manual disconnect, before the counters are zeroed.
                if now == 0 && prev != 0 {
                    backend.session_ended();
                    // The one-shot recovery just gave up on an UNEXPECTED drop
                    // (the engine still holds the creds). Arm the backoff loop so
                    // a wake / Wi-Fi switch / server blip comes back on its own,
                    // and suppress the "couldn't reconnect" error while it tries.
                    if backend.auto_reconnect_enabled() && backend.engine.can_retry() {
                        arm_auto_retry();
                        set_error(None);
                        log_line("> connection dropped — reconnecting automatically…");
                    }
                }
                if backend.engine.state() != State::Connected {
                    CONNECTED_AT.store(0, Ordering::SeqCst);
                    PING_MS.store(0, Ordering::SeqCst);
                    DOWN_BPS.store(0, Ordering::SeqCst);
                    UP_BPS.store(0, Ordering::SeqCst);
                    last_bytes = (0, 0);
                    last_at = std::time::Instant::now();
                } else {
                    // Healthy and connected — nothing to auto-reconnect.
                    clear_auto_retry();
                    // Live throughput: what actually crossed the tunnel since the
                    // last tick. These used to be hardcoded zeros, so the speed
                    // graph drew a flat line no matter what was happening.
                    let (up, down) = traffic::totals();
                    let secs = last_at.elapsed().as_secs_f64().max(0.001);
                    UP_BPS.store(
                        (up.saturating_sub(last_bytes.0) as f64 / secs) as u64,
                        Ordering::SeqCst,
                    );
                    DOWN_BPS.store(
                        (down.saturating_sub(last_bytes.1) as f64 / secs) as u64,
                        Ordering::SeqCst,
                    );
                    SESSION_UP.store(up, Ordering::SeqCst);
                    SESSION_DOWN.store(down, Ordering::SeqCst);
                    last_bytes = (up, down);
                    last_at = std::time::Instant::now();
                    tick = tick.wrapping_add(1);
                    // Refresh the ping OFF this thread so a slow probe never
                    // blocks the actor. Every ~15 s, not every tick: each probe
                    // is a fresh TCP connection the server's sshd forks a process
                    // for and drops pre-login — every 3 s per customer was real
                    // load on the server and counted against the school's shared
                    // address in sshd's flood protection (seen 2026-12-02).
                    if tick % 5 == 1 {
                        std::thread::spawn(|| PING_MS.store(measure_ping(), Ordering::SeqCst));
                    }
                    // ~every 30s, re-assert the macOS system proxy in case it
                    // drifted off while the tunnel stayed up (no-op elsewhere).
                    if tick.is_multiple_of(10) {
                        reassert_system_proxy_macos();
                        // Live warning: notice a VPN/proxy that comes up WHILE
                        // we're connected (off-thread; skipped if one's running).
                        spawn_conflict_check();
                    }
                }
                // Persistent auto-reconnect: while a retry is armed, attempt it on
                // the backoff schedule until the link is back or the user takes
                // over. This is what turns a wake / Wi-Fi switch (where the first
                // attempt fails because the network isn't ready yet) into a
                // self-healing reconnection instead of a dead session.
                if auto_retry_armed() {
                    if !backend.auto_reconnect_enabled() || !backend.engine.can_retry() {
                        // Toggled off mid-wait, or the user disconnected — stop.
                        clear_auto_retry();
                    } else if now_secs() >= AUTO_RETRY_AT.load(Ordering::SeqCst) {
                        // Marker first: retry() re-enables the proxy before its
                        // route check (see the connect handler).
                        mark_proxy_active();
                        dreamnail_plat::set_stealth_no_prompt(true);
                        let retried = backend.engine.retry();
                        dreamnail_plat::set_stealth_no_prompt(false);
                        log_timings("retry", backend.engine.last_timings(), matches!(retried, Ok(true)));
                        match retried {
                            Ok(true) => {
                                clear_auto_retry();
                                // Re-run the "session established" bookkeeping the
                                // connect handler does, so totals/signal/receipt
                                // behave exactly like a fresh connect.
                                last_bytes = (0, 0);
                                last_at = std::time::Instant::now();
                                session_started(backend.engine.recoveries());
                                set_state(backend.engine.state());
                                KILL_BLOCKING.store(backend.engine.blocking(), Ordering::SeqCst);
                                log_line("> auto-reconnected");
                                spawn_conflict_check();
                                // Re-arm the check-in in case the drop had fully
                                // stopped it (no-op if it's still running).
                                if let Some((u, p)) = backend.creds.clone() {
                                    spawn_checkin(u, p);
                                }
                            }
                            Ok(false) => clear_auto_retry(),
                            Err(e) => {
                                bump_auto_retry();
                                let n = RECONNECT_ATTEMPT.load(Ordering::SeqCst);
                                let wait = AUTO_RETRY_BACKOFF.load(Ordering::SeqCst);
                                log_line(format!(
                                    "> auto-reconnect attempt {n} failed ({}) — retrying in {wait}s",
                                    friendly_error(&e)
                                ));
                            }
                        }
                    }
                }
                net_tick = net_tick.wrapping_add(1);
                if net_tick.is_multiple_of(AUTONET_EVERY_TICKS) {
                    backend.autonet_tick();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}
