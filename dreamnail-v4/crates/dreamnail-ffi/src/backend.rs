//! The backend that lives on the actor thread: engine + encrypted store,
//! and the handler for every UI command.

use super::*;

// --- the backend that lives on the actor thread ----------------------------
pub(crate) struct Backend {
    pub(crate) engine: Engine,
    pub(crate) store: Option<EncryptedStore>,
    /// The login we last connected with, held in memory only (never persisted
    /// here — "remember" handles persistence). Lets the "Report a problem" button
    /// authenticate a report even after the password field is cleared.
    pub(crate) creds: Option<(String, String)>,
    /// The password that last unlocked the store, memory only. The hidden layer
    /// locks itself whenever the customer goes back to the weather screen, and
    /// a VPN left running there is exactly the session an update must be able
    /// to bring back — which means writing the resume login into the store
    /// while it's locked. (No new secret: it's the launch password every build
    /// carries.)
    pub(crate) unlock_pw: Option<String>,
}

impl Backend {
    /// The persistent-auto-reconnect preference (default ON). Read live each tick
    /// so toggling it in Settings takes effect without a reconnect.
    pub(crate) fn auto_reconnect_enabled(&self) -> bool {
        self.store
            .as_ref()
            .and_then(|s| s.get("auto_reconnect_enabled"))
            .map(|v| v != "false")
            .unwrap_or(true)
    }

    /// Fold a finished session's bytes into the persistent totals: the all-time
    /// usage (Settings readout) AND the resettable cap counter (sticky-note).
    /// Best-effort — skipped if the store is absent/locked, keeping the atomic in
    /// step with what actually got saved.
    pub(crate) fn commit_session_usage(&mut self, down: u64, up: u64) {
        let total = down.saturating_add(up);
        if total == 0 {
            return;
        }
        if let Some(s) = self.store.as_mut() {
            let cur_d = s
                .get("lifetime_down_bytes")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let cur_u = s
                .get("lifetime_up_bytes")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let used = s
                .get("used_bytes")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let new_used = used.saturating_add(total);
            s.set("lifetime_down_bytes", cur_d.saturating_add(down).to_string());
            s.set("lifetime_up_bytes", cur_u.saturating_add(up).to_string());
            s.set("used_bytes", new_used.to_string());
            let _ = s.save();
            USED_COMMITTED.store(new_used, Ordering::SeqCst);
        }
    }

    /// A session ended (manual disconnect, or the watchdog gave up): leave the
    /// receipt and fold its bytes into the totals, before the counters are zeroed.
    pub(crate) fn session_ended(&mut self) {
        let drops = self
            .engine
            .recoveries()
            .saturating_sub(SESSION_RECOVERIES_BASE.load(Ordering::SeqCst));
        record_session_receipt(drops);
        self.commit_session_usage(
            SESSION_DOWN.load(Ordering::SeqCst),
            SESSION_UP.load(Ordering::SeqCst),
        );
    }

    /// The Install button pressed with the VPN on: the app is about to restart
    /// into the new build, which should bring the VPN back.
    pub(crate) fn save_resume_if_connected(&mut self) {
        if self.engine.state() == State::Connected {
            let creds = self.creds.clone();
            let pw = self.unlock_pw.clone();
            save_resume_even_locked(&mut self.store, pw.as_deref(), creds);
        }
    }

    /// Auto-connect on untrusted networks: one look at the current network.
    /// Connects only from a settled idle state, on a network that is neither
    /// trusted nor the one the user just disconnected on, after it has been seen
    /// on two consecutive looks (so DHCP/DNS have settled), with a small retry
    /// budget per network join.
    pub(crate) fn autonet_tick(&mut self) {
        let (enabled, creds) = {
            let a = autonet();
            (a.enabled, a.creds.clone())
        };
        let Some((user, pass)) = creds.filter(|_| enabled) else {
            return;
        };
        if self.engine.state() != State::Disconnected || auto_retry_armed() {
            return;
        }
        let net = netid::current();
        let mut a = autonet();
        let Some(net) = net else {
            // Offline: forget, so rejoining any network counts as arriving.
            a.last_seen = None;
            return;
        };
        if a.last_seen.as_deref() != Some(net.id.as_str()) {
            // Just arrived (or first look): wait one more look for the network to
            // settle, and start a fresh attempt budget for it.
            if a.suppressed.as_deref() != Some(net.id.as_str()) {
                a.suppressed = None;
            }
            a.last_seen = Some(net.id);
            a.attempts = 0;
            a.next_try = 0;
            return;
        }
        if a.trusted.iter().any(|(id, _)| *id == net.id)
            || a.suppressed.as_deref() == Some(net.id.as_str())
            || a.attempts >= AUTONET_MAX_ATTEMPTS
            || now_secs() < a.next_try
        {
            return;
        }
        // Stealth without "remember admin" would pop an admin-password prompt
        // out of nowhere — skip, and say why once.
        let tun = read_routing_pref().map(|v| v == "tun").unwrap_or(false);
        if tun && !elevation::installed() {
            let first = !a.warned_admin;
            a.warned_admin = true;
            drop(a);
            if first {
                log_line(
                    "> auto-connect skipped: stealth needs \"remember admin\" to connect unattended",
                );
            }
            return;
        }
        a.attempts += 1;
        a.next_try = now_secs() + 30 * u64::from(a.attempts);
        drop(a);
        log_line(format!(
            "> untrusted network \"{}\" — connecting automatically",
            net.label
        ));
        let r = self.handle(
            "connect",
            &json!({"username": user, "password": pass, "remember": true}),
        );
        if r["success"] == true {
            autonet().attempts = 0;
        }
    }

    pub(crate) fn handle(&mut self, method: &str, args: &Value) -> Value {
        // Persist a plan the post-connect background sync fetched since the
        // last command.
        if let Some(ent) = lock_or_recover(&PENDING_PLAN).take() {
            apply_entitlements(self.store.as_mut(), &ent);
        }
        // Operator revoked this install → tear the tunnel down (restores the
        // system proxy), then wipe local data + uninstall. Does not return.
        if REVOKED.load(Ordering::SeqCst) {
            self.engine.disconnect();
            remote_wipe();
        }
        // Operator asked for a rollback → disconnect, then launch the previous
        // build's installer (fires once per directive; may not return).
        if ROLLBACK_REQUESTED.load(Ordering::SeqCst) {
            self.engine.disconnect();
            remote_rollback();
        }
        // Operator asked for an update → fetch the latest build WHILE connected
        // (so the download rides the tunnel past an IP-blocking network), then
        // disconnect and install. Only while fully connected; otherwise wait for
        // the next poll once the tunnel is up. remote_update disconnects itself.
        if AUTO_UPDATE_REQUESTED.load(Ordering::SeqCst)
            && self.engine.state() == State::Connected
        {
            let creds = self.creds.clone();
            let pw = self.unlock_pw.clone();
            let store = &mut self.store;
            remote_update(&mut self.engine, || {
                save_resume_even_locked(store, pw.as_deref(), creds)
            });
        }
        match method {
            "unlock" => {
                let pw = args["password"].as_str().unwrap_or("");
                match EncryptedStore::open(store_path(), pw) {
                    Ok(s) => {
                        // One-time breadcrumb: where the store lives. If "remember"
                        // ever misbehaves we can see the actual path it persists to.
                        log_line(format!("> store: {}", store_path().display()));
                        // Apply the saved telemetry preference now that the store is
                        // readable (defaults to on when unset).
                        report::set_enabled(s.get("error_reports") != Some("false"));
                        // Seed the data-cap atomics so the sticky-note is live
                        // from the first status poll after unlock.
                        load_data_cap(&s);
                        // Prime the untrusted-network watcher (kept across lock).
                        prime_autonet(&s);
                        let mut s = s;
                        // A resume login that was never used (the restart didn't
                        // happen, or the resume call failed) must not stay on disk.
                        if !resume_flag_path().exists() && s.get("resume_pass").is_some() {
                            let _ = take_resume(&mut s, now_secs());
                        }
                        self.unlock_pw = Some(pw.to_string());
                        self.store = Some(s);
                        json!({"success": true, "error": null})
                    }
                    Err(_) => json!({"success": false, "error": "wrong password"}),
                }
            }
            "lock" => {
                self.store = None;
                json!({"success": true})
            }
            // Startup after an update that interrupted a live VPN: reconnect once
            // with the same login, then leave the hidden layer as locked as it
            // was. A no-op (and no unlock) when there's no resume flag.
            "resume_after_update" => {
                let flag = resume_flag_path();
                if !flag.exists() {
                    return json!({"resumed": false});
                }
                let _ = std::fs::remove_file(&flag);
                let was_locked = self.store.is_none();
                if was_locked {
                    let pw = args["password"].as_str().unwrap_or("");
                    match EncryptedStore::open(store_path(), pw) {
                        Ok(s) => {
                            self.unlock_pw = Some(pw.to_string());
                            self.store = Some(s);
                        }
                        Err(_) => return json!({"resumed": false}),
                    }
                }
                let login = self.store.as_mut().and_then(|s| take_resume(s, now_secs()));
                let remember =
                    self.store.as_ref().and_then(|s| s.get("remember")) == Some("true");
                let r = match login {
                    Some((user, pass)) if STATE.load(Ordering::SeqCst) == 0 => {
                        log_line("> reconnecting after the update");
                        // The customer didn't press Connect, so no password box:
                        // stealth comes back only if admin is remembered, else
                        // standard routing with the usual banner.
                        dreamnail_plat::set_stealth_no_prompt(true);
                        let r = self.handle(
                            "connect",
                            &json!({"username": user, "password": pass, "remember": remember}),
                        );
                        dreamnail_plat::set_stealth_no_prompt(false);
                        json!({"resumed": true, "success": r["success"] == true})
                    }
                    _ => json!({"resumed": false}),
                };
                if was_locked {
                    self.store = None;
                }
                r
            }

            // "Report a problem" button: send an authenticated, per-customer
            // report (typed message + a fresh leak-test diagnostics bundle) to
            // the server for the operator to read in the admin console. Needs a
            // login we've connected with at least once this run (held in memory).
            "report_problem" => {
                let message = args["message"].as_str().unwrap_or("").to_string();
                // The login from this run's connect, else the remembered one, else
                // none: the report is still accepted and queued (outbox) to go
                // out on the next successful connect — the customers who most
                // need to report are the ones who can't connect.
                let creds = self.creds.clone().filter(|(u, _)| !u.is_empty()).or_else(|| {
                    self.store.as_ref().and_then(|s| {
                        let u = s.get("username").unwrap_or("").to_string();
                        (!u.is_empty()).then(|| (u, s.get("password").unwrap_or("").to_string()))
                    })
                });
                match creds {
                    Some((user, pass)) => {
                        let connected = self.engine.state() == State::Connected;
                        let tun = tun_routing_selected() && !routing_fell_back();
                        let mut fields = vec![("state".into(), format!("{:?}", self.engine.state()))];
                        fields.extend(log_report_fields(150, 10));
                        report::send_report(
                            &user,
                            &pass,
                            "user",
                            &message,
                            fields,
                            Some(diag::Session {
                                connected,
                                tun,
                                proxy_applied: connected && !tun,
                            }),
                            true, // manual: always send, ignoring the telemetry opt-out
                        );
                        log_line("> problem report sent to support — thank you");
                        json!({"success": true, "error": null, "queued": false})
                    }
                    None => {
                        let mut fields = vec![("state".into(), format!("{:?}", self.engine.state()))];
                        fields.extend(log_report_fields(150, 10));
                        report::send_report(
                            "",
                            "",
                            "user",
                            &message,
                            fields,
                            None,
                            true,
                        );
                        log_line("> problem report saved — it will be sent on your next connect");
                        json!({"success": true, "error": null, "queued": true})
                    }
                }
            }
            "reset_usage" => {
                // Start a fresh data-cap cycle (e.g. at the customer's billing
                // reset). Zeroes the committed counter; the current session, if
                // any, keeps counting toward the new cycle.
                USED_COMMITTED.store(0, Ordering::SeqCst);
                if let Some(s) = self.store.as_mut() {
                    s.set("used_bytes", "0");
                    let _ = s.save();
                }
                log_line("> data usage reset");
                json!({"success": true})
            }
            // Claimed under the same lock as the updater's "is it idle?" check,
            // so a connect and an install can never both go ahead.
            "connect" if !connect_claim() => json!({
                "success": false,
                "error": "Weather is installing an update and will restart in a moment — connect again after it reopens."
            }),
            "connect" => {
                let user = args["username"].as_str().unwrap_or("").to_string();
                let pass = args["password"].as_str().unwrap_or("").to_string();
                let remember = args["remember"].as_bool().unwrap_or(false);
                // Apply the routing mode (stealth/TUN vs standard/proxy) before
                // connecting so ModalProxy picks the right backend. Read the plain
                // preference (works locked); fall back to the store for older data.
                let tun = read_routing_pref()
                    .or_else(|| {
                        self.store
                            .as_ref()
                            .and_then(|s| s.get("routing_mode").map(String::from))
                    })
                    .map(|v| v == "tun")
                    .unwrap_or(false);
                set_tun_routing(tun);
                // Fresh attempt: clear any abort left by a previous cancel, and
                // zero the byte counters so "this session" totals mean what they
                // say.
                cancel::clear_abort();
                // The user is driving — cancel any pending auto-reconnect so it
                // can't race this manual attempt.
                clear_auto_retry();
                traffic::reset();
                DOWN_BPS.store(0, Ordering::SeqCst);
                UP_BPS.store(0, Ordering::SeqCst);
                SESSION_DOWN.store(0, Ordering::SeqCst);
                SESSION_UP.store(0, Ordering::SeqCst);
                set_state(State::Connecting);
                set_error(None);
                log_line(format!(
                    "> connect requested [{}]{}",
                    if tun { "stealth/tun" } else { "standard" },
                    if user.is_empty() {
                        String::new()
                    } else {
                        format!(" user={user}")
                    }
                ));
                // Connecting can hit a transient failure — most often the server
                // resetting the SSH connection right after a previous session
                // closed (ECONNRESET), or a brief handshake EOF/timeout. Those
                // succeed on a quick retry, so retry up to 3 attempts before
                // surfacing the error. Transience is detected cross-OS (see
                // `is_transient_conn_error`) so the retry works on Windows/macOS
                // too, not just Linux.
                // Snapshot tunnel interfaces BEFORE stealth comes up: whatever is
                // new afterwards is our own TUN (it has no fixed name), so the
                // foreign-VPN detector never reports us.
                let pre_tun = if tun {
                    conflict::tunnel_interfaces()
                } else {
                    Vec::new()
                };
                // Drop the crash marker BEFORE bring-up: the system proxy / stealth
                // routing is switched on inside connect(), ahead of the (up to
                // ~16s) route check, so a crash or kill during that window used to
                // leave the OS pointed at a dead proxy with no marker for the next
                // launch to find. A failed connect tears down and clears it below.
                mark_proxy_active();
                let mut attempt = 1u32;
                let res = loop {
                    let r = self.engine.connect(Credentials {
                        username: user.clone(),
                        password: pass.clone(),
                    });
                    log_timings("connect", self.engine.last_timings(), r.is_ok());
                    match r {
                        Ok(()) => break Ok(()),
                        Err(e) => {
                            // The user asked to stop — don't burn another attempt.
                            if cancel::abort_requested() {
                                break Err(e);
                            }
                            let transient = is_transient_conn_error(&e.to_string());
                            attempt += 1;
                            if transient && attempt <= 3 {
                                log_line(format!(
                                    "> transient tunnel error — retrying ({attempt}/3)"
                                ));
                                std::thread::sleep(Duration::from_millis(900));
                                continue;
                            }
                            break Err(e);
                        }
                    }
                };
                match res {
                    Ok(()) => {
                        log_line("> tunnel established");
                        log_line(format!("> exit verified: {}", netcfg::EXPECTED_EXIT_IP));
                        // Cache the working login so the "Report a problem" button
                        // can authenticate a report to the server even after the
                        // password field is cleared (it lives only in memory here).
                        self.creds = Some((user.clone(), pass.clone()));
                        // Deliver any problem reports that couldn't be sent
                        // earlier (offline / blocked network) now that we're up.
                        report::flush_outbox(&user, &pass);
                        *lock_or_recover(&TUN_BASELINE) = pre_tun;
                        session_started(self.engine.recoveries());
                        if let Some(s) = self.store.as_mut() {
                            s.set("username", if remember { user.as_str() } else { "" });
                            // Persist the password too (encrypted at rest, unlocked
                            // by the launch password) so "remember" can pre-fill it
                            // and the auto-connect setting can reconnect on unlock.
                            // Cleared when the box is unticked.
                            s.set("password", if remember { pass.as_str() } else { "" });
                            s.set("remember", if remember { "true" } else { "false" });
                            // Surface a failed save (it was silently dropped, which
                            // on Windows looked like "remember never works" with no
                            // clue why). The login lives only in this store.
                            if let Err(e) = s.save() {
                                log_line(format!("> could not save your login (it won't be remembered): {e}"));
                            }
                            prime_autonet(s);
                        }
                        set_state(self.engine.state());
                        // Sync this customer's plan (data cap + usage + expiry)
                        // from the server now that we have their creds and a live
                        // route. Off the connect path (it's a separate HTTPS round
                        // trip the button used to wait for): the thread seeds the
                        // cap atomics so the UI updates on the next status poll,
                        // and the actor persists it on its next command.
                        // Best-effort: on any failure we keep whatever the
                        // sticky-note/banner already showed.
                        // Periodic check-in: an immediate plan+directive sync,
                        // then a re-sync every interval while connected, so an
                        // operator revoke / push-update / rollback lands without
                        // waiting for the customer to reconnect. Directives are
                        // signed, so periodic polling can't be abused by a MITM.
                        spawn_checkin(user.clone(), pass.clone());
                        // Re-check now that we're up (a VPN that grabbed the route
                        // mid-connect, or our own footprint now excluded).
                        spawn_conflict_check();
                        json!({"success": true, "error": null})
                    }
                    Err(e) => {
                        // connect() tore everything down on failure — nothing is
                        // left to recover at the next launch.
                        clear_proxy_flag();
                        // Raw detail → log (for debugging); plain English → UI.
                        log_line(format!("> connect failed: {e}"));
                        let msg = friendly_error(&e);
                        set_error(Some(msg.to_string()));
                        set_state(self.engine.state());
                        // Telemetry (opt-outable). Skip a user-cancelled attempt —
                        // that isn't a failure worth reporting.
                        let (cat, hint) = report_hint(&e);
                        if !cancel::abort_requested() && hint != "cancelled" {
                            if user.is_empty() {
                                // No login to authenticate with → the anonymous,
                                // IP-less report (fixed category+hint only).
                                report::send_connect_failure(cat, hint);
                            } else {
                                // We have the customer's login → send the richer,
                                // per-customer report the admin console shows. No
                                // leak test (the tunnel is down); just the coarse
                                // category/hint + mode/attempts. Honours opt-out.
                                report::send_report(
                                    &user,
                                    &pass,
                                    "connect_fail",
                                    "",
                                    vec![
                                        ("cat".into(), cat.to_string()),
                                        ("hint".into(), hint.to_string()),
                                        ("mode".into(), (if tun { "stealth" } else { "standard" }).to_string()),
                                        ("attempts".into(), attempt.to_string()),
                                        ("timing".into(), timings_text(self.engine.last_timings())),
                                    ],
                                    None,
                                    false,
                                );
                            }
                        }
                        json!({"success": false, "error": msg})
                    }
                }
            }
            "disconnect" => {
                // Safety net: the app is about to restart for an update and
                // this disconnect is taking a LIVE session down for it — leave
                // the new build what it needs to bring the VPN straight back.
                if resume_before_restart(
                    OTA_RESTART.load(Ordering::SeqCst),
                    self.engine.state() == State::Connected,
                ) {
                    let creds = self.creds.clone();
                    let pw = self.unlock_pw.clone();
                    save_resume_even_locked(&mut self.store, pw.as_deref(), creds);
                }
                self.engine.disconnect();
                // Teardown is done; the flag has served its purpose (it only ever
                // shortens waits), so clear it or the NEXT connect would start out
                // already cancelled.
                cancel::clear_abort();
                // A deliberate disconnect must never auto-reconnect.
                clear_auto_retry();
                log_line("> disconnect — link closed");
                // Session summary (before the counters are zeroed).
                self.session_ended();
                CONNECTED_AT.store(0, Ordering::SeqCst);
                DOWN_BPS.store(0, Ordering::SeqCst);
                UP_BPS.store(0, Ordering::SeqCst);
                clear_proxy_flag(); // clean teardown — no recovery needed next launch
                set_state(self.engine.state());
                // A deliberate disconnect on an untrusted network must not be
                // undone by the watcher seconds later: remember this network
                // until the user moves to another one. Looked up AFTER teardown,
                // so stealth's hijacked default route is already gone.
                if autonet().enabled {
                    let here = netid::current().map(|n| n.id);
                    let mut a = autonet();
                    a.last_seen = here.clone();
                    a.suppressed = here;
                    a.attempts = 0;
                }
                // Our tunnel is gone; refresh so the offline screen shows only
                // genuinely foreign VPNs/proxies.
                lock_or_recover(&OWN_IFACES).clear();
                spawn_conflict_check();
                json!({"success": true})
            }
            "reset_proxy" => {
                if self.engine.state() == State::Connected {
                    json!({"success": false, "error": "disconnect first"})
                } else {
                    SystemProxy.disable();
                    // Stealth leaves a TUN device, a hijacked default route and a
                    // rewritten resolver behind, none of which the proxy reset
                    // touches — so unwind an orphaned helper too.
                    stop_stale_tun();
                    log_line("> system proxy reset");
                    json!({"success": true, "error": null})
                }
            }
            "remembered_login" => {
                let (u, p, r) = self
                    .store
                    .as_ref()
                    .map(|s| {
                        (
                            s.get("username").unwrap_or("").to_string(),
                            s.get("password").unwrap_or("").to_string(),
                            s.get("remember") == Some("true"),
                        )
                    })
                    .unwrap_or_default();
                // Password is only returned in-process to the just-unlocked UI so
                // it can pre-fill the field and auto-connect; it never leaves the
                // machine and is empty unless "remember" is on.
                json!({"username": u, "password": p, "remember": r})
            }
            "settings" => {
                let get = |k: &str| {
                    self.store
                        .as_ref()
                        .and_then(|s| s.get(k).map(str::to_string))
                };
                let timeout = get("timeout_minutes")
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(5);
                let auto = get("auto_reconnect_enabled")
                    .map(|v| v == "true")
                    .unwrap_or(true);
                let theme = get("theme").unwrap_or_else(|| "dark".into());
                // "proxy" (standard, default) or "tun" (stealth, routes all apps).
                // Read the plain pref (persists while locked); fall back to the
                // store for data written by older builds.
                let routing = read_routing_pref()
                    .or_else(|| get("routing_mode"))
                    .unwrap_or_else(|| "proxy".into());
                let error_reports = get("error_reports").map(|v| v != "false").unwrap_or(true);
                // Auto-connect after unlock (opt-in, default off). Only acts when
                // "remember" saved a username+password to connect with.
                let auto_connect = get("auto_connect").map(|v| v == "true").unwrap_or(false);
                // Auto-connect whenever the machine joins a network not marked as
                // safe (opt-in). Same remembered-login requirement as above.
                let untrusted_autoconnect = get("untrusted_autoconnect")
                    .map(|v| v == "true")
                    .unwrap_or(false);
                let trusted = self.store.as_ref().map(load_trusted).unwrap_or_default();
                // Local plan-expiry reminder (ISO yyyy-mm-dd, or "" if unset). The
                // customer sets it from their welcome message; it's a renewal nudge,
                // not a live server value.
                let plan_expiry = get("plan_expiry").unwrap_or_default();
                // The customer's plan data cap in GB (0 = no cap), mirrored from
                // what the operator set. Drives the sticky-note on the VPN screen.
                let data_limit_gb = get("data_limit_gb")
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.0);
                // All-time data usage (sum of every past session), for the usage
                // readout in Settings. 0 until the first session ends.
                let lifetime_down = get("lifetime_down_bytes")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                let lifetime_up = get("lifetime_up_bytes")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                json!({
                    "timeout_minutes": timeout,
                    "auto_reconnect_enabled": auto,
                    "lifetime_down_bytes": lifetime_down,
                    "lifetime_up_bytes": lifetime_up,
                    "auto_connect": auto_connect,
                    "untrusted_autoconnect": untrusted_autoconnect,
                    "trusted_networks": trusted_json(&trusted),
                    "plan_expiry": plan_expiry,
                    "data_limit_gb": data_limit_gb,
                    "theme": theme,
                    "routing_mode": routing,
                    "adblock": read_flag("adblock.pref"),
                    "kill_switch": read_flag("killswitch.pref"),
                    // Remote access to THIS device (operator opt-in). "available"
                    // is only true on a machine provisioned with the key + id
                    // files, so the UI hides the toggle on customer installs.
                    "remote_access": dreamnail_plat::remote_access::enabled(),
                    "remote_access_available": dreamnail_plat::remote_access::available(),
                    // Split tunnelling: sites that skip the VPN (standard mode).
                    "skip_sites": dreamnail_plat::clean_sites(
                        &std::fs::read_to_string(pref_path("skipvpn.pref"))
                            .unwrap_or_default(),
                    ),
                    // Weak-network mode: safe 1280 MTU + max SSH stripes for
                    // flaky / locked-down networks (school Wi-Fi, captive portals).
                    "weaknet": dreamnail_plat::weaknet_mode(),
                    // Reality door: force-443 (skip port 22) + the chosen decoy
                    // site, plus the list of decoys for the UI dropdown.
                    "force_443": dreamnail_plat::force_443(),
                    "reality_decoy": dreamnail_plat::reality_decoy_sni(),
                    "reality_decoys": netcfg::REALITY_DECOYS
                        .iter()
                        .map(|(label, sni)| json!({ "label": label, "sni": sni }))
                        .collect::<Vec<_>>(),
                    "error_reports": error_reports,
                    // "Remember admin" reflects real OS state (is the passwordless
                    // rule installed?), not a stored flag — so it stays honest even
                    // if the rule was removed outside the app. `supported` lets the
                    // UI hide the toggle on an OS without this yet.
                    "remember_admin": elevation::installed(),
                    "remember_admin_supported": elevation::supported(),
                })
            }
            "set_settings" => {
                // Routing mode (stealth) is a device preference, not a secret, so
                // persist it OUTSIDE the encrypted store — it must stick even when
                // the store is locked (otherwise the switch silently reverts).
                if let Some(rm) = args["routing_mode"].as_str() {
                    write_routing_pref(rm);
                    set_tun_routing(rm == "tun");
                    log_line(format!(
                        "> routing mode: {}",
                        if rm == "tun" {
                            "stealth/tun"
                        } else {
                            "standard"
                        }
                    ));
                }
                if let Some(on) = args["adblock"].as_bool() {
                    write_flag("adblock.pref", on);
                    log_line(if on { "> ad blocker: on (next connect)" } else { "> ad blocker: off (next connect)" });
                }
                if let Some(on) = args["force_443"].as_bool() {
                    dreamnail_plat::set_force_443(on);
                    log_line(if on {
                        "> force 443: on (skips port 22; next connect)"
                    } else {
                        "> force 443: off (next connect)"
                    });
                }
                if let Some(list) = args["skip_sites"].as_array() {
                    let raw: Vec<&str> = list.iter().filter_map(|v| v.as_str()).collect();
                    let clean = dreamnail_plat::clean_sites(&raw.join("\n"));
                    let p = pref_path("skipvpn.pref");
                    if clean.is_empty() {
                        let _ = std::fs::remove_file(p);
                    } else {
                        let _ = std::fs::write(p, clean.join("\n"));
                    }
                    log_line(format!("> sites that skip the VPN: {} (next connect)", clean.len()));
                }
                if let Some(on) = args["kill_switch"].as_bool() {
                    write_flag("killswitch.pref", on);
                    self.engine.set_kill_switch(on);
                    KILL_BLOCKING.store(self.engine.blocking(), Ordering::SeqCst);
                    log_line(if on { "> kill switch: on" } else { "> kill switch: off" });
                }
                if let Some(on) = args["remote_access"].as_bool() {
                    dreamnail_plat::remote_access::set_enabled(on);
                    if on {
                        // Make this machine's own key and authorise the operator's
                        // support key locally (key-only login). The server
                        // registration (pin a port) needs the login and happens
                        // on the next check-in, or right now if we have it.
                        dreamnail_plat::remote_access::ensure_keypair();
                        dreamnail_plat::remote_access::install_operator_key();
                    }
                    if let Some((u, pw)) = lock_or_recover(&REPORT_LOGIN).clone() {
                        let _ = dreamnail_plat::remote_access::reconcile_with_server(&u, &pw);
                    }
                    dreamnail_plat::remote_access::ensure(
                        self.engine.state() == State::Connected,
                    );
                    log_line(if on {
                        "> ssh access: on (reachable from your server while connected)"
                    } else {
                        "> ssh access: off"
                    });
                }
                if let Some(on) = args["weaknet"].as_bool() {
                    dreamnail_plat::set_weaknet_mode(on);
                    log_line(if on {
                        "> weak-network mode: on (smaller packets + more connections; next connect)"
                    } else {
                        "> weak-network mode: off (next connect)"
                    });
                }
                if let Some(sni) = args["reality_decoy"].as_str() {
                    dreamnail_plat::set_reality_decoy(sni);
                    log_line(format!("> disguise site: {sni} (next connect)"));
                }
                if let Some(s) = self.store.as_mut() {
                    if let Some(t) = args["timeout_minutes"].as_i64() {
                        s.set("timeout_minutes", t.to_string());
                    }
                    if let Some(a) = args["auto_reconnect_enabled"].as_bool() {
                        s.set("auto_reconnect_enabled", if a { "true" } else { "false" });
                    }
                    if let Some(th) = args["theme"].as_str() {
                        s.set("theme", th);
                    }
                    if let Some(er) = args["error_reports"].as_bool() {
                        s.set("error_reports", if er { "true" } else { "false" });
                        report::set_enabled(er);
                    }
                    if let Some(ac) = args["auto_connect"].as_bool() {
                        s.set("auto_connect", if ac { "true" } else { "false" });
                    }
                    if let Some(on) = args["untrusted_autoconnect"].as_bool() {
                        s.set("untrusted_autoconnect", if on { "true" } else { "false" });
                        if on {
                            let _ = std::fs::write(netwatch_marker(), "1");
                        } else {
                            let _ = std::fs::remove_file(netwatch_marker());
                        }
                        log_line(if on {
                            "> auto-connect on untrusted networks: on"
                        } else {
                            "> auto-connect on untrusted networks: off"
                        });
                    }
                    if let Some(list) = args["trusted_networks"].as_array() {
                        let clean: Vec<(String, String)> = list
                            .iter()
                            .filter_map(|n| {
                                Some((
                                    n["id"].as_str()?.to_string(),
                                    n["label"].as_str().unwrap_or("").to_string(),
                                ))
                            })
                            .collect();
                        s.set("trusted_networks", trusted_json(&clean).to_string());
                    }
                    if let Some(pe) = args["plan_expiry"].as_str() {
                        s.set("plan_expiry", pe);
                        set_plan_expiry(pe);
                    }
                    if let Some(dl) = args["data_limit_gb"].as_f64() {
                        let dl = dl.max(0.0);
                        s.set("data_limit_gb", format!("{dl}"));
                        DATA_LIMIT_BYTES.store((dl * BYTES_PER_GB) as u64, Ordering::SeqCst);
                    }
                    // Mirror into the store too (harmless) for older read paths.
                    if let Some(rm) = args["routing_mode"].as_str() {
                        s.set("routing_mode", rm);
                    }
                    let _ = s.save();
                    prime_autonet(s);
                }
                json!({"success": true})
            }
            // "Remember admin" on/off. Separate from set_settings because it
            // triggers a REAL admin prompt and can be declined — the UI needs the
            // true outcome to leave its toggle where it really ended up, rather
            // than assuming success. Never touches the encrypted store.
            "set_remember_admin" => {
                let enable = args["enabled"].as_bool().unwrap_or(false);
                let res = if enable {
                    elevation::install()
                } else {
                    elevation::uninstall()
                };
                match res {
                    Ok(()) => {
                        log_line(if enable {
                            "> remembered admin: enabled (passwordless stealth)"
                        } else {
                            "> remembered admin: disabled"
                        });
                        // Report the resulting real state so the UI can sync.
                        json!({"success": true, "enabled": elevation::installed()})
                    }
                    Err(e) => {
                        json!({"success": false, "error": e.to_string(), "enabled": elevation::installed()})
                    }
                }
            }
            "logs" => json!({"lines": logs_snapshot()}),
            "set_focus" => json!({"success": true}),
            // The in-app "Update" button (see dreamnail_plat::updater).
            "update_check" => {
                let latest = updater::check_net_update(netcfg::APP_VERSION);
                json!({
                    "available": latest.is_some(), "current": netcfg::APP_VERSION,
                    "source": if latest.is_some() { "ota" } else { "" },
                    "latest": latest.unwrap_or_default(), "url": "",
                })
            }
            // Download + verify, then install silently when this install allows
            // it (ota_install saves the rollback point); else the OS wizard.
            "update_apply" => match updater::fetch_net_update(netcfg::APP_VERSION) {
                Some(b) => {
                    log_line(format!("> downloaded update -> v{}", b.version));
                    // The installer will close this app to replace it: tear the
                    // tunnel down NOW (restores the system proxy / stealth
                    // routing) so a forced close can't leave the network pointed
                    // at a dead proxy — leaving the new build the login to bring
                    // the VPN back.
                    self.save_resume_if_connected();
                    self.engine.disconnect();
                    if ota_install(&b) {
                        return json!({"ok": true, "error": null});
                    }
                    match updater::apply(&b.package) {
                        Ok(()) => json!({"ok": true, "error": null}),
                        Err(e) => {
                            log_line(format!("> update failed: {e}"));
                            json!({"ok": false, "error": e.to_string()})
                        }
                    }
                }
                None => json!({"ok": false, "error": "no update found"}),
            },
            // Roll back to the locally-cached previous OTA build.
            "rollback_status" => {
                let prev = updater::find_net_fallback();
                json!({"available": prev.is_some(), "version": prev.map(|b| b.version)})
            }
            "rollback" => match updater::find_net_fallback() {
                Some(b) => {
                    log_line(format!("> rolling back -> v{}", b.version));
                    match updater::apply(&b.package) {
                        Ok(()) => {
                            // The installer will close this app: tear the tunnel
                            // down now (see update_apply).
                            self.engine.disconnect();
                            json!({"ok": true, "error": null})
                        }
                        Err(e) => json!({"ok": false, "error": e.to_string()}),
                    }
                }
                None => json!({"ok": false, "error": "no previous build to roll back to"}),
            },
            other => json!({"error": format!("unknown method: {other}")}),
        }
    }
}
