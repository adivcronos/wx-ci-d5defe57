//! Auto-connect on untrusted networks: the watcher's cached settings.

use super::*;

// --- auto-connect on untrusted networks --------------------------------------
// The watcher rides the engine's 3s tick but only looks at the network every
// AUTONET_EVERY_TICKS. Its settings + the remembered login are cached here when
// the store is unlocked and deliberately KEPT across a lock: panic/auto-lock must
// hide the UI, but the tray-resident app still has to bring the VPN up by itself
// when the laptop joins a café network. Nothing in here is readable through the
// API — `remembered_login` still answers only while unlocked.
#[derive(Default)]
pub(crate) struct AutoNet {
    pub(crate) enabled: bool,
    /// (id, label) pairs the user marked as safe.
    pub(crate) trusted: Vec<(String, String)>,
    pub(crate) creds: Option<(String, String)>,
    /// The network seen on the last look while DISCONNECTED. Not refreshed while
    /// connected, so a stealth session's hijacked default route can't make the
    /// same network look "new" afterwards.
    pub(crate) last_seen: Option<String>,
    /// The network the user manually disconnected on — don't fight them there.
    pub(crate) suppressed: Option<String>,
    pub(crate) attempts: u32,
    pub(crate) next_try: u64,
    pub(crate) warned_admin: bool,
}
pub(crate) static AUTONET: OnceLock<Mutex<AutoNet>> = OnceLock::new();
pub(crate) const AUTONET_EVERY_TICKS: u32 = 3; // ~9s between looks
pub(crate) const AUTONET_MAX_ATTEMPTS: u32 = 3; // per network join, 30s/60s apart

pub(crate) fn autonet() -> std::sync::MutexGuard<'static, AutoNet> {
    lock_or_recover(AUTONET.get_or_init(Default::default))
}

pub(crate) fn load_trusted(store: &EncryptedStore) -> Vec<(String, String)> {
    store
        .get("trusted_networks")
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned())
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    Some((
                        n["id"].as_str()?.to_string(),
                        n["label"].as_str().unwrap_or("").to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn trusted_json(t: &[(String, String)]) -> Value {
    json!(t
        .iter()
        .map(|(id, label)| json!({"id": id, "label": label}))
        .collect::<Vec<_>>())
}

/// Mirror the store into the watcher's cache (on unlock, settings change and
/// connect — whenever the remembered login or the trusted list may change).
pub(crate) fn prime_autonet(store: &EncryptedStore) {
    let creds = (store.get("remember") == Some("true"))
        .then(|| {
            (
                store.get("username").unwrap_or("").to_string(),
                store.get("password").unwrap_or("").to_string(),
            )
        })
        .filter(|(u, p)| !u.is_empty() && !p.is_empty());
    let mut a = autonet();
    a.enabled = store.get("untrusted_autoconnect") == Some("true");
    a.trusted = load_trusted(store);
    a.creds = creds;
}

/// Plain marker that the watcher is on. It holds no secret — it only tells the
/// UI at launch to prime the cache (unlock + immediately re-lock), so the
/// watcher works from a cold start with the app sitting in the tray.
pub(crate) fn netwatch_marker() -> PathBuf {
    data_dir().join("netwatch.pref")
}

/// The boss-key trigger file the desktop shortcut touches (see plat::shortcut).
pub(crate) fn boss_trigger() -> PathBuf {
    data_dir().join(shortcut::TRIGGER_FILE)
}
