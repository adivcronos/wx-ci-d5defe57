//! Connect errors: transient-or-not, report category, plain-English message.

use super::*;

/// Whether a connect error looks like a TRANSIENT network hiccup worth retrying
/// (the server resetting the SSH session right after a previous one closed, a
/// brief handshake EOF/timeout, a dropped pipe) rather than a real failure like
/// bad credentials or a route mismatch (which must NOT be retried).
///
/// We key on signals that are locale- AND OS-INDEPENDENT:
///   1. Rust's own `io::ErrorKind` names (from the `{:?}` Debug the tunnel embeds:
///      `kind: ConnectionReset`, `TimedOut`, `BrokenPipe`, …). Rust maps every
///      platform's native error to the SAME kind, so this is the reliable
///      cross-OS signal — Windows included.
///   2. The unambiguous Windows WSA numeric codes, as a backup.
///   3. English prose, as a last-resort fallback (Linux/macOS Display text).
///
/// Why not the message text: Windows phrases these failures completely
/// differently ("An existing connection was forcibly closed by the remote host")
/// and localises them, so the old substring match ("reset", "timed out", …) never
/// fired on Windows — the retry was silently Linux/macOS-only.
pub(crate) fn is_transient_conn_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    const KINDS: &[&str] = &[
        "connectionreset",
        "connectionaborted",
        "timedout",
        "brokenpipe",
        "unexpectedeof",
    ];
    if KINDS.iter().any(|k| m.contains(k)) {
        return true;
    }
    // WSAECONNRESET / WSAECONNABORTED / WSAETIMEDOUT / WSAESHUTDOWN — 5-digit,
    // so no risk of matching a substring of an unrelated code.
    const WSA: &[&str] = &["10054", "10053", "10060", "10058"];
    if WSA.iter().any(|c| m.contains(c)) {
        return true;
    }
    m.contains("reset")
        || m.contains("timed out")
        || m.contains("timeout")
        || m.contains("broken pipe")
        || m.contains("eof")
}

/// Classify a connect failure into a fixed (category, hint) pair — used for
/// anonymous telemetry AND (via [`friendly_error`]) the on-screen message. BOTH halves are compile-time constants chosen from closed sets —
/// never raw error text — so a report can carry no address, path, or credential.
/// The hint mirrors the branches of `friendly_error` so the operator's report
/// lines up with what the user was told.
pub(crate) fn report_hint(e: &EngineError) -> (&'static str, &'static str) {
    let raw = e.to_string().to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| raw.contains(n));
    match e {
        EngineError::Auth => ("auth", "bad_credentials"),
        EngineError::RouteMismatch { .. } => ("route", "exit_mismatch"),
        EngineError::Unsupported(_) => ("other", "unsupported_os"),
        EngineError::Tunnel(_) => (
            "tunnel",
            if has(&["unknownkey", "wrongserversig", "pinned host key"]) {
                "host_key_mismatch"
            } else if has(&["refused", "code: 61,", "10061"]) {
                "refused"
            } else if has(&[
                "networkunreachable", "hostunreachable", "network is unreachable",
                "no route to host", "code: 101,", "code: 113,", "code: 51,",
                "code: 65,", "10051", "10065", "addrnotavailable",
            ]) {
                "no_internet"
            } else if has(&["bind ", "addrinuse", "address already in use", "10048"]) {
                "port_in_use"
            } else if has(&["timed out", "timeout", "elapsed", "10060"]) {
                "server_timeout"
            } else if has(&["disconnect", "hup", "reset", "aborted", "eof", "broken pipe"]) {
                "dropped"
            } else {
                "unreachable"
            },
        ),
        EngineError::Xray(_) => (
            "xray",
            if has(&["spawn", "missing file", "not found", "permission denied", "os error 13"]) {
                "binary_missing_or_blocked"
            } else {
                "not_ready"
            },
        ),
        EngineError::Proxy(_) => (
            "proxy",
            if raw.ends_with("cancelled") {
                "cancelled"
            } else if has(&["route probe", "no ip in route", "http client"]) {
                "verify_failed"
            } else if has(&["no supported desktop proxy", "system proxy unsupported"]) {
                "unsupported_desktop"
            } else {
                "apply_failed"
            },
        ),
    }
}

/// Turn an engine error into one plain-English sentence for the UI.
///
/// The raw text is for the activity log only: it's jargon ("tunnel error:
/// IO(Os { code: 111 … })"), differs per OS, and some variants embed the server
/// IP — which must never appear on screen. Every string here is a constant, so
/// nothing from the raw error (addresses, paths) can leak through. Built on
/// [`report_hint`], so what the customer is told and what the operator's report
/// says can never disagree.
pub(crate) fn friendly_error(e: &EngineError) -> &'static str {
    match report_hint(e).1 {
        "bad_credentials" => "Wrong username or password.",
        "exit_mismatch" => "Connected, but traffic isn't going through the VPN. Please try again.",
        "unsupported_os" => "This isn't supported on this computer yet.",
        // The pinned SSH host key didn't match: possible interception.
        "host_key_mismatch" => {
            "The server's identity couldn't be verified, so the connection was \
             stopped for your safety. Please contact support."
        }
        "refused" => "The server refused the connection. It may be down — try again in a minute.",
        "no_internet" => "No internet connection. Check your Wi-Fi or network cable.",
        "port_in_use" => {
            "Another app is using a network port Dreamnail needs. Close other VPN \
             apps or restart your computer, then try again."
        }
        "server_timeout" => {
            "The server isn't responding. Check your internet connection and try again."
        }
        "dropped" => "The connection to the server dropped. Please try again.",
        "unreachable" => {
            "Couldn't reach the server. Check your internet connection and try again."
        }
        "binary_missing_or_blocked" => {
            "Part of Dreamnail is missing or was blocked. Reinstall the app, and \
             check your antivirus hasn't quarantined it."
        }
        "not_ready" => "Couldn't start the secure connection on this computer. Please try again.",
        "cancelled" => "Connection cancelled.",
        "verify_failed" => {
            "Connected to the server, but couldn't confirm your traffic is protected. \
             Please try again."
        }
        "unsupported_desktop" => {
            "Web-only routing isn't supported on this desktop. Switch routing to \
             WHOLE SYSTEM in settings."
        }
        _ => {
            "Couldn't change this computer's network settings. Try again, or switch \
             routing in settings."
        }
    }
}
