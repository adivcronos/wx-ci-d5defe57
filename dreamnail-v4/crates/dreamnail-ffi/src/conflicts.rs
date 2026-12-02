//! Foreign VPN / proxy detection (another VPN or system proxy that can
//! hijack or break our connection).

use super::*;

// --- foreign VPN / proxy detection ------------------------------------------
// The latest findings (served in `status`), our own stealth tunnel's interfaces
// (so it's never reported as "another VPN"), and a guard so the periodic check
// never stacks threads if one is slow.
pub(crate) static CONFLICTS: Mutex<Vec<conflict::Finding>> = Mutex::new(Vec::new());
pub(crate) static OWN_IFACES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Tunnel interfaces that already existed before our connect (foreign ones), so
/// a watchdog reconnect that re-creates our TUN — possibly under a new name, e.g.
/// macOS utunN — can re-derive which interfaces are ours.
pub(crate) static TUN_BASELINE: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub(crate) static CONFLICT_BUSY: AtomicBool = AtomicBool::new(false);


/// Record which tunnel interfaces are OURS: whatever exists now that wasn't
/// there before we connected. Empty when stealth isn't the live routing.
pub(crate) fn refresh_own_ifaces() {
    let own: Vec<String> = if tun_routing_selected() && !routing_fell_back() {
        let base = lock_or_recover(&TUN_BASELINE).clone();
        conflict::tunnel_interfaces()
            .into_iter()
            .filter(|i| !base.contains(i))
            .collect()
    } else {
        Vec::new()
    };
    *lock_or_recover(&OWN_IFACES) = own;
}

pub(crate) fn findings_json(v: &[conflict::Finding]) -> Value {
    Value::Array(
        v.iter()
            .map(|f| json!({"name": f.name, "kind": f.kind.as_str(), "capturing": f.capturing}))
            .collect(),
    )
}

/// Run the detector now (on the CALLING thread — it never touches the engine
/// actor), publish the result, and log what appeared / went away.
pub(crate) fn run_conflict_check() -> Vec<conflict::Finding> {
    let our_tun_active =
        STATE.load(Ordering::SeqCst) == 2 && tun_routing_selected() && !routing_fell_back();
    let own = lock_or_recover(&OWN_IFACES).clone();
    let found = conflict::detect(&own, our_tun_active);
    let mut slot = lock_or_recover(&CONFLICTS);
    for f in found
        .iter()
        .filter(|f| !slot.iter().any(|p| p.name == f.name))
    {
        log_line(format!(
            "> warning: other {} detected — {}{}",
            if f.kind == conflict::Kind::Proxy {
                "proxy"
            } else {
                "VPN"
            },
            f.name,
            if f.capturing {
                " (redirecting traffic)"
            } else {
                ""
            }
        ));
    }
    for p in slot
        .iter()
        .filter(|p| !found.iter().any(|f| f.name == p.name))
    {
        log_line(format!("> cleared: {} no longer detected", p.name));
    }
    *slot = found.clone();
    found
}

/// Fire-and-forget refresh, skipped if one is already running.
pub(crate) fn spawn_conflict_check() {
    if CONFLICT_BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        std::thread::spawn(|| {
            run_conflict_check();
            CONFLICT_BUSY.store(false, Ordering::SeqCst);
        });
    }
}
