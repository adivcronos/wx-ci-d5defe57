//! Shared, lock-free engine status (read by `status` without the actor), plus
//! the small helpers every other part uses.

use super::*;

// --- shared, lock-free status (readable without the actor) -----------------
pub(crate) static STATE: AtomicU8 = AtomicU8::new(0); // 0=Disc 1=Connecting 2=Connected 3=Reconnecting
pub(crate) static CONNECTED_AT: AtomicU64 = AtomicU64::new(0); // epoch secs, 0 = not connected
pub(crate) static PING_MS: AtomicU32 = AtomicU32::new(0); // last RTT to the server, 0 = unknown
                                               // Live throughput, sampled from the tunnel's byte counters on each watchdog tick.
pub(crate) static DOWN_BPS: AtomicU64 = AtomicU64::new(0);
pub(crate) static UP_BPS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SESSION_DOWN: AtomicU64 = AtomicU64::new(0);
pub(crate) static SESSION_UP: AtomicU64 = AtomicU64::new(0);
// Watchdog recoveries counted at the start of the current session, so the receipt
// can report drops for THIS session rather than the engine's whole lifetime.
pub(crate) static SESSION_RECOVERIES_BASE: AtomicU64 = AtomicU64::new(0);
// --- persistent auto-reconnect (survives wake / Wi-Fi switch / server blips) -
// The in-engine watchdog recovers a drop in one shot; when THAT gives up (most
// often because the network isn't back yet after a wake), these drive a capped
// backoff retry so the link comes back on its own instead of staying down until
// the user reconnects. AUTO_RETRY_AT is the epoch-secs of the next attempt (0 =
// not retrying); BACKOFF is the current wait; ATTEMPT is surfaced in `status`.
pub(crate) static AUTO_RETRY_AT: AtomicU64 = AtomicU64::new(0);
pub(crate) static AUTO_RETRY_BACKOFF: AtomicU64 = AtomicU64::new(0);
pub(crate) static RECONNECT_ATTEMPT: AtomicU32 = AtomicU32::new(0);
pub(crate) const AUTO_RETRY_FIRST_SECS: u64 = 2;
pub(crate) const AUTO_RETRY_MAX_SECS: u64 = 30;
// --- data cap (operator-set limit + resettable usage this cycle) ------------
// The customer enters their plan's data cap (what the operator set in x-ui) in
// Settings; the client tracks its own measured traffic against it and shows a
// sticky-note + a warning when it's hit. LIMIT 0 = no cap. USED_COMMITTED is the
// bytes from FINISHED sessions this cycle (loaded from the store on unlock); live
// usage adds the current session's bytes on top. Both are total (down + up).
pub(crate) static DATA_LIMIT_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static USED_COMMITTED: AtomicU64 = AtomicU64::new(0);
pub(crate) const BYTES_PER_GB: f64 = 1_073_741_824.0;
// Account status + when the plan was last synced from the server (epoch secs, 0 =
// never). Shown on the "My Plan" panel.
pub(crate) static ACCOUNT_ENABLED: AtomicBool = AtomicBool::new(true);
pub(crate) static PLAN_SYNCED_AT: AtomicU64 = AtomicU64::new(0);
/// A plan fetched in the background after connect, waiting to be persisted to
/// the encrypted store (only the actor thread holds the store, so the fetch
/// thread updates the live atomics itself and parks the plan here).
pub(crate) static PENDING_PLAN: Mutex<Option<entitlements::Entitlements>> = Mutex::new(None);
// A one-line summary of the LAST connection, shown after disconnect and cleared on
// the next connect. None until a session has ended.
pub(crate) static LAST_SESSION: Mutex<Option<Value>> = Mutex::new(None);
pub(crate) static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);
// Plan expiry (ISO yyyy-mm-dd, "" = none) — synced from the server on connect or
// set manually. Held here so `status` can serve it live (drives the expiry
// banner without the UI re-reading settings). Loaded from the store on unlock.
pub(crate) static PLAN_EXPIRY: Mutex<String> = Mutex::new(String::new());
// Remote-control (set from /api/me directives). REVOKED: the operator cancelled
// this install — the actor wipes local data + uninstalls on its next tick.
// The update slots drive an "update required" prompt in the UI.
pub(crate) static REVOKED: AtomicBool = AtomicBool::new(false);
// ROLLBACK_REQUESTED: the operator asked this install to revert to the previous
// build. The actor actions it once (guarded by an on-disk marker so it doesn't
// loop every poll); clearing the directive clears the marker, re-arming it.
pub(crate) static ROLLBACK_REQUESTED: AtomicBool = AtomicBool::new(false);
pub(crate) static ROLLBACK_NOTED: AtomicBool = AtomicBool::new(false); // log "can't roll back" once
// AUTO_UPDATE_REQUESTED: the operator asked this install to update itself NOW.
// The actor fetches the latest build WHILE the tunnel is up (so the download
// rides it past an IP-blocking network), then disconnects and installs. Guarded
// by the shared "tried at" record (ota-attempt), so a version is tried at most
// once every OTA_RETRY_SECS.
pub(crate) static AUTO_UPDATE_REQUESTED: AtomicBool = AtomicBool::new(false);
pub(crate) static AUTO_UPDATE_NOTED: AtomicBool = AtomicBool::new(false); // log "nothing newer" once
pub(crate) static UPDATE_REQUIRED: AtomicBool = AtomicBool::new(false);
// Set when this run's self-update attempt failed (download/verify failed, the
// installer couldn't start, or there's no newer build to install). While it's
// clear and the update can install by itself, the required-update banner says
// "updating automatically" instead of telling the customer to use a link.
pub(crate) static AUTO_UPDATE_FAILED: AtomicBool = AtomicBool::new(false);
pub(crate) static UPDATE_URL: Mutex<String> = Mutex::new(String::new());
pub(crate) static UPDATE_MSG: Mutex<String> = Mutex::new(String::new());
// Guards the periodic plan/directive check-in so only one loop runs at a time
// (re-arming across auto-reconnects is a no-op while it's alive).
pub(crate) static CHECKIN_RUNNING: AtomicBool = AtomicBool::new(false);

/// Lock a mutex WITHOUT the usual `.unwrap()`.
///
/// The release profile is `panic = "abort"`, so one poisoned mutex would take the
/// whole app — the weather disguise included — down with it. Poisoning only means
/// some other thread panicked while holding the lock; the data behind it here is a
/// log ring and an Option, both of which are perfectly usable afterwards. So we
/// take the inner value and carry on, which is what "can't-crash by construction"
/// (V4_PLAN principle 2) actually requires.
pub(crate) fn lock_or_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Snapshot the just-ended session as a receipt ({duration, bytes, drops}), if a
/// session was actually up. `drops` is this session's watchdog recoveries.
/// Called from both the manual disconnect and the watchdog's "connection lost".
pub(crate) fn record_session_receipt(drops: u64) {
    let started = CONNECTED_AT.load(Ordering::SeqCst);
    if started == 0 {
        return; // never fully connected — nothing worth showing
    }
    let duration = now_secs().saturating_sub(started);
    let down = SESSION_DOWN.load(Ordering::SeqCst);
    let up = SESSION_UP.load(Ordering::SeqCst);
    *lock_or_recover(&LAST_SESSION) = Some(json!({
        "duration_seconds": duration,
        "down_bytes": down,
        "up_bytes": up,
        "total_bytes": down.saturating_add(up),
        "drops": drops,
        "ended_at": now_secs(),
    }));
}

/// A session just came up (manual connect or auto-reconnect): start its clock,
/// baseline its drop count, clear the previous receipt, mark it live for crash
/// recovery, re-derive our own tunnel interfaces and seed the signal indicator
/// (off-thread) so it isn't "No signal" until the next watchdog tick.
pub(crate) fn session_started(recoveries: u64) {
    CONNECTED_AT.store(now_secs(), Ordering::SeqCst);
    SESSION_RECOVERIES_BASE.store(recoveries, Ordering::SeqCst);
    *lock_or_recover(&LAST_SESSION) = None;
    mark_proxy_active();
    refresh_own_ifaces();
    std::thread::spawn(|| PING_MS.store(measure_ping(), Ordering::SeqCst));
}

pub(crate) fn set_error(e: Option<String>) {
    *lock_or_recover(&LAST_ERROR) = e;
}
pub(crate) fn get_error() -> Option<String> {
    lock_or_recover(&LAST_ERROR).clone()
}
pub(crate) fn set_state(s: State) {
    STATE.store(
        match s {
            State::Disconnected => 0,
            State::Connecting => 1,
            State::Connected => 2,
            State::Reconnecting => 3,
        },
        Ordering::SeqCst,
    );
}
pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// --- auto-reconnect backoff scheduling --------------------------------------
pub(crate) fn auto_retry_armed() -> bool {
    AUTO_RETRY_AT.load(Ordering::SeqCst) != 0
}
/// Schedule the FIRST retry after an unexpected drop the one-shot recovery
/// couldn't fix.
pub(crate) fn arm_auto_retry() {
    AUTO_RETRY_BACKOFF.store(AUTO_RETRY_FIRST_SECS, Ordering::SeqCst);
    AUTO_RETRY_AT.store(now_secs() + AUTO_RETRY_FIRST_SECS, Ordering::SeqCst);
    RECONNECT_ATTEMPT.store(1, Ordering::SeqCst);
}
/// Schedule the NEXT retry after one failed — double the wait, capped, so an
/// hours-long outage is retried gently (one TCP attempt every 30s) not hammered.
pub(crate) fn bump_auto_retry() {
    let next = (AUTO_RETRY_BACKOFF.load(Ordering::SeqCst) * 2).min(AUTO_RETRY_MAX_SECS);
    AUTO_RETRY_BACKOFF.store(next, Ordering::SeqCst);
    AUTO_RETRY_AT.store(now_secs() + next, Ordering::SeqCst);
    RECONNECT_ATTEMPT.fetch_add(1, Ordering::SeqCst);
}
/// Stop auto-reconnecting (reconnected, user disconnected, or feature off).
pub(crate) fn clear_auto_retry() {
    AUTO_RETRY_AT.store(0, Ordering::SeqCst);
    AUTO_RETRY_BACKOFF.store(0, Ordering::SeqCst);
    RECONNECT_ATTEMPT.store(0, Ordering::SeqCst);
}

/// Load the data cap + committed usage into the lock-free atomics, so `status`
/// (which has no store access) can serve the sticky-note live. Called once the
/// store is readable, i.e. right after a successful unlock.
pub(crate) fn load_data_cap(store: &EncryptedStore) {
    let limit_gb = store
        .get("data_limit_gb")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0)
        .max(0.0);
    DATA_LIMIT_BYTES.store((limit_gb * BYTES_PER_GB) as u64, Ordering::SeqCst);
    let used = store
        .get("used_bytes")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    USED_COMMITTED.store(used, Ordering::SeqCst);
    set_plan_expiry(store.get("plan_expiry").unwrap_or(""));
    ACCOUNT_ENABLED.store(store.get("account_enabled") != Some("false"), Ordering::SeqCst);
    PLAN_SYNCED_AT.store(
        store.get("plan_synced_at").and_then(|v| v.parse().ok()).unwrap_or(0),
        Ordering::SeqCst,
    );
}

pub(crate) fn set_plan_expiry(s: &str) {
    *lock_or_recover(&PLAN_EXPIRY) = s.to_string();
}
pub(crate) fn get_plan_expiry() -> String {
    lock_or_recover(&PLAN_EXPIRY).clone()
}
