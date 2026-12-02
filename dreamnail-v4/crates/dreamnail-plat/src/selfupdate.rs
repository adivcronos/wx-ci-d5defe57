//! Keeping "remember admin" alive across updates (7.0.3).
//!
//! "Remember admin" pins a ROOT-OWNED copy of the stealth helper (Linux AppImage
//! / AppDir installs, every macOS install) and lets exactly that path start
//! without a password. The app only uses the pinned copy while it is
//! byte-identical to the helper it ships, so a new build's helper has to replace
//! the pinned one — by something that is ALREADY root and trusts nothing from
//! the (unprivileged, possibly hostile) caller.
//!
//! That something is the pinned helper itself, in `--self-update <manifest>
//! <new-helper>` mode ([`root_self_update`]):
//!
//! * the destination is the fixed pinned path — never a caller-chosen one — and
//!   the helper must be running from that path, as root;
//! * both input files are opened without following a symlink, must be regular
//!   files, are size-capped and are read into memory exactly ONCE — what is
//!   verified is what gets written (no check-then-swap window);
//! * the operator's ed25519 signature over the manifest's `helpers` block is
//!   checked against the key baked into this (root-owned) binary, with no
//!   environment escape hatch;
//! * the new file's sha256 must be the signed one for THIS operating system;
//! * the signed version must not be older than this helper (no rolling back to
//!   an older, weaker helper with a replayed manifest);
//! * the write is temp file (created exclusively, in the root-owned folder) →
//!   fsync → rename over the pinned path → fsync the folder. Mode 0755, root.
//!
//! The signed statement lives in `latest.json` beside the OTA manifest:
//!
//! ```json
//! "helpers": {"linux": "<sha256>", "macos": "<sha256>"},
//! "helpers_sig": "<hex ed25519>"
//! ```
//!
//! signed over [`helpers_canonical`] — its own `dn-helper-v1` text, so it can't
//! be confused with the manifest (`dn-man-v1`) or directive (`dn-dir-v1`)
//! signatures, and clients that predate it simply ignore both fields.
//! `tools/ship_v4.py` writes and signs it (`helpers_canonical` there MUST match
//! this one byte for byte).

use std::path::Path;

/// Biggest manifest we will read as root.
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_MANIFEST: u64 = 256 * 1024;
/// Biggest helper we will read as root (today's is ~3.5 MB; universal Mac ~8 MB).
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_HELPER: u64 = 64 * 1024 * 1024;

/// Where the pinned root-owned helper lives. The ONLY place `--self-update`
/// ever writes. (`elevation.rs` pins its passwordless rule to this same path.)
#[cfg(target_os = "macos")]
pub const STABLE_HELPER: &str = "/Library/PrivilegedHelperTools/dreamnail-tunhelper";
#[cfg(not(target_os = "macos"))]
pub const STABLE_HELPER: &str = "/usr/local/lib/dreamnail/dreamnail-tunhelper";

/// This build's key in the manifest's `helpers` block.
#[must_use]
pub fn helper_os_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// The exact bytes the operator signs for the `helpers` block: the marker line,
/// the version, then one `os=sha256` line per entry, sorted by os. MUST stay
/// byte-for-byte in step with `helpers_canonical` in `tools/ship_v4.py`.
#[must_use]
pub fn helpers_canonical(data: &serde_json::Value) -> Vec<u8> {
    let version = data.get("version").and_then(|v| v.as_str()).unwrap_or("");
    let mut lines = vec!["dn-helper-v1".to_string(), format!("version={version}")];
    if let Some(h) = data.get("helpers").and_then(|h| h.as_object()) {
        let mut keys: Vec<&String> = h.keys().collect();
        keys.sort();
        for k in keys {
            lines.push(format!("{k}={}", h[k].as_str().unwrap_or("")));
        }
    }
    lines.join("\n").into_bytes()
}

/// Lowercase hex sha256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// From a manifest, the SIGNED (version, sha256) of the helper for `os_key`.
/// `verify(message, signature)` is the signature check — the baked-in operator
/// key in production ([`crate::netcfg::verify_operator_sig`]).
pub fn signed_helper(
    text: &str,
    os_key: &str,
    verify: &dyn Fn(&[u8], &[u8]) -> bool,
) -> Result<(String, String), String> {
    let data: serde_json::Value =
        serde_json::from_str(text).map_err(|_| "manifest is not JSON".to_string())?;
    let sig = data
        .get("helpers_sig")
        .and_then(|s| s.as_str())
        .and_then(crate::netcfg::hex_decode)
        .ok_or("manifest has no helper signature")?;
    if !verify(&helpers_canonical(&data), &sig) {
        return Err("helper signature is invalid".into());
    }
    let version = data
        .get("version")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .ok_or("manifest has no version")?
        .to_string();
    let sha = data
        .get("helpers")
        .and_then(|h| h.get(os_key))
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("manifest signs no helper for {os_key}"))?;
    Ok((version, sha))
}

/// The whole root-side decision, on bytes already in memory: is `new_helper`
/// the operator-signed helper for this OS, and not older than `current`?
/// Returns the signed version.
pub fn check_new_helper(
    text: &str,
    new_helper: &[u8],
    os_key: &str,
    current: &str,
    verify: &dyn Fn(&[u8], &[u8]) -> bool,
) -> Result<String, String> {
    let (version, want) = signed_helper(text, os_key, verify)?;
    if crate::updater::is_newer(current, &version) {
        return Err(format!("v{version} is older than this helper (v{current}) — refusing"));
    }
    if new_helper.is_empty() {
        return Err("the new helper is empty".into());
    }
    if sha256_hex(new_helper) != want {
        return Err("the new helper does not match the signed hash".into());
    }
    Ok(version)
}

/// Read a file ONCE into memory as root without being tricked: the last path
/// component must not be a symlink, the opened thing must be a regular file,
/// and it must not be larger than `max`. (A FIFO / device can't block or feed
/// us forever: it is opened non-blocking and rejected by the type check.)
#[cfg(unix)]
pub fn read_regular_nofollow(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| format!("cannot open {} ({e})", path.display()))?;
    let meta = f.metadata().map_err(|e| format!("cannot stat the file ({e})"))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max {
        return Err(format!("{} is too large", path.display()));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    // +1 so a file that grew past the cap after the stat is still caught.
    f.take(max + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read the file ({e})"))?;
    if buf.len() as u64 > max {
        return Err(format!("{} is too large", path.display()));
    }
    Ok(buf)
}

/// Atomically put `bytes` at `dst` (mode 0755). `as_root` = the production
/// rules: the folder must be a real directory owned by root that nobody else
/// can write, and the result is chowned root:root. Tests pass `false` to
/// exercise everything else in a temp folder.
#[cfg(unix)]
pub fn install_atomic(dst: &Path, bytes: &[u8], as_root: bool) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let dir = dst.parent().ok_or("destination has no folder")?;
    let name = dst.file_name().ok_or("destination has no file name")?.to_string_lossy();
    let dmeta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("cannot stat {} ({e})", dir.display()))?;
    if !dmeta.is_dir() {
        return Err(format!("{} is not a real folder", dir.display()));
    }
    if dmeta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by others — refusing", dir.display()));
    }
    if as_root && dmeta.uid() != 0 {
        return Err(format!("{} is not owned by root — refusing", dir.display()));
    }
    // Never replace something that isn't a plain file (a planted folder/link).
    if let Ok(m) = std::fs::symlink_metadata(dst) {
        if !m.is_file() {
            return Err(format!("{} is not a regular file — refusing", dst.display()));
        }
    }
    let tmp = dir.join(format!(".{name}.new-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| -> Result<(), String> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true) // O_EXCL: never write through something planted
            .mode(0o755)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .map_err(|e| format!("cannot create the temp file ({e})"))?;
        f.write_all(bytes).map_err(|e| format!("write failed ({e})"))?;
        // Explicit: the creation mode is subject to the umask.
        f.set_permissions(std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod failed ({e})"))?;
        if as_root {
            std::os::unix::fs::fchown(&f, Some(0), Some(0))
                .map_err(|e| format!("chown failed ({e})"))?;
        }
        f.sync_all().map_err(|e| format!("fsync failed ({e})"))?;
        drop(f);
        std::fs::rename(&tmp, dst).map_err(|e| format!("rename failed ({e})"))?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The helper's `--self-update <manifest> <new-helper>` body. Returns the
/// process exit code: 0 = replaced, 2 = can't run here, 3 = REFUSED, 4 = write
/// failed. Nothing is written unless every check passed.
#[cfg(unix)]
pub fn root_self_update(manifest: &Path, new_helper: &Path) -> i32 {
    // SAFETY: geteuid only reads this process's effective uid and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        log::error!("self-update: not running as root");
        return 2;
    }
    // Only the PINNED copy may update itself. (A .deb's packaged helper, or a
    // copy run from anywhere else, has no business writing the pinned path.)
    let stable = Path::new(STABLE_HELPER);
    let me = std::env::current_exe().and_then(std::fs::canonicalize).ok();
    let pinned = std::fs::canonicalize(stable).ok();
    if me.is_none() || me != pinned {
        log::error!("self-update: not running from {STABLE_HELPER}");
        return 2;
    }
    let text = match read_regular_nofollow(manifest, MAX_MANIFEST)
        .and_then(|b| String::from_utf8(b).map_err(|_| "manifest is not text".to_string()))
    {
        Ok(t) => t,
        Err(e) => {
            log::error!("self-update: REFUSED — {e}");
            return 3;
        }
    };
    let bytes = match read_regular_nofollow(new_helper, MAX_HELPER) {
        Ok(b) => b,
        Err(e) => {
            log::error!("self-update: REFUSED — {e}");
            return 3;
        }
    };
    let version = match check_new_helper(
        &text,
        &bytes,
        helper_os_key(),
        crate::netcfg::APP_VERSION,
        &crate::netcfg::verify_operator_sig,
    ) {
        Ok(v) => v,
        Err(e) => {
            log::error!("self-update: REFUSED — {e}");
            return 3;
        }
    };
    match install_atomic(stable, &bytes, true) {
        Ok(()) => {
            log::info!("self-update: pinned helper is now v{version}");
            0
        }
        Err(e) => {
            log::error!("self-update: {e}");
            4
        }
    }
}

/// Windows has no pinned copy (its task runs the installed helper in place).
#[cfg(not(unix))]
pub fn root_self_update(_manifest: &Path, _new_helper: &Path) -> i32 {
    2
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};

    /// A throw-away key made in the test. The real operator key is never used
    /// for test vectors: a committed vector would be a genuine authorisation.
    fn test_key() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).unwrap()
    }

    fn verifier(kp: &Ed25519KeyPair) -> impl Fn(&[u8], &[u8]) -> bool {
        let pk = kp.public_key().as_ref().to_vec();
        move |msg, sig| UnparsedPublicKey::new(&ED25519, &pk).verify(msg, sig).is_ok()
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// A manifest whose `helpers` block signs `helper` for linux at `version`.
    fn manifest(kp: &Ed25519KeyPair, version: &str, helper: &[u8]) -> String {
        let mut data = serde_json::json!({
            "version": version,
            "base_url": "https://example.invalid/",
            "platforms": {},
            "helpers": {"linux": sha256_hex(helper), "macos": sha256_hex(b"mac build")},
        });
        let sig = kp.sign(&helpers_canonical(&data));
        data["helpers_sig"] = serde_json::Value::String(hex(sig.as_ref()));
        data.to_string()
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("dn-selfupd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        d
    }

    const NEW: &[u8] = b"\x7fELF the new helper build";

    #[test]
    fn canonical_text_is_stable() {
        let data = serde_json::json!({
            "version": "7.0.3",
            "helpers": {"macos": "bb", "linux": "aa"},
        });
        assert_eq!(
            String::from_utf8(helpers_canonical(&data)).unwrap(),
            "dn-helper-v1\nversion=7.0.3\nlinux=aa\nmacos=bb"
        );
    }

    // Interop: `helpers_canonical` + signing as written in tools/ship_v4.py
    // (Python `cryptography`), with a THROW-AWAY key whose public half is below.
    // Proves the Python text and the Rust text match byte for byte.
    #[test]
    fn verifies_a_python_signed_helpers_block() {
        let text = include_str!("../testdata/helpers_interop.json");
        let pk = crate::netcfg::hex_decode(include_str!("../testdata/helpers_interop.pub").trim())
            .unwrap();
        let verify =
            move |m: &[u8], s: &[u8]| UnparsedPublicKey::new(&ED25519, &pk).verify(m, s).is_ok();
        let (version, sha) = signed_helper(text, "linux", &verify).unwrap();
        assert_eq!(version, "0.0.1");
        assert_eq!(sha, sha256_hex(b"interop helper bytes"));
        // …and the real operator key does NOT accept it.
        assert!(signed_helper(text, "linux", &crate::netcfg::verify_operator_sig).is_err());
    }

    #[test]
    fn accepts_the_signed_helper() {
        let kp = test_key();
        let m = manifest(&kp, "7.0.3", NEW);
        let v = verifier(&kp);
        assert_eq!(check_new_helper(&m, NEW, "linux", "7.0.2", &v).as_deref(), Ok("7.0.3"));
        // Same version is fine (not a downgrade).
        assert_eq!(check_new_helper(&m, NEW, "linux", "7.0.3", &v).as_deref(), Ok("7.0.3"));
    }

    #[test]
    fn bad_signature_is_refused() {
        let kp = test_key();
        let v = verifier(&kp);
        let m = manifest(&kp, "7.0.3", NEW);
        // Signed by someone else.
        let other = Ed25519KeyPair::from_seed_unchecked(&[9u8; 32]).unwrap();
        let forged = manifest(&other, "7.0.3", NEW);
        assert!(check_new_helper(&forged, NEW, "linux", "7.0.2", &v).is_err());
        // Signature stripped.
        let mut data: serde_json::Value = serde_json::from_str(&m).unwrap();
        data.as_object_mut().unwrap().remove("helpers_sig");
        assert!(check_new_helper(&data.to_string(), NEW, "linux", "7.0.2", &v).is_err());
        // Hash swapped after signing (attacker points it at their own file).
        let evil = b"evil helper";
        let mut data: serde_json::Value = serde_json::from_str(&m).unwrap();
        data["helpers"]["linux"] = serde_json::Value::String(sha256_hex(evil));
        assert!(check_new_helper(&data.to_string(), evil, "linux", "7.0.2", &v).is_err());
        // Version bumped after signing (to get past the downgrade floor).
        let mut data: serde_json::Value = serde_json::from_str(&m).unwrap();
        data["version"] = serde_json::Value::String("9.9.9".into());
        assert!(check_new_helper(&data.to_string(), NEW, "linux", "7.0.2", &v).is_err());
        // The real operator key never accepts a test-key signature.
        assert!(
            check_new_helper(&m, NEW, "linux", "7.0.2", &crate::netcfg::verify_operator_sig)
                .is_err()
        );
    }

    #[test]
    fn manifest_signature_does_not_cover_for_a_missing_helper_signature() {
        // The OTA manifest's own `sig` is a different message: it must never be
        // accepted in place of `helpers_sig`.
        let kp = test_key();
        let v = verifier(&kp);
        let mut data: serde_json::Value =
            serde_json::from_str(&manifest(&kp, "7.0.3", NEW)).unwrap();
        let man_sig = kp.sign(b"dn-man-v1\nversion=7.0.3\nbase_url=https://example.invalid/");
        data["helpers_sig"] = serde_json::Value::String(hex(man_sig.as_ref()));
        assert!(check_new_helper(&data.to_string(), NEW, "linux", "7.0.2", &v).is_err());
    }

    #[test]
    fn downgrade_is_refused() {
        let kp = test_key();
        let v = verifier(&kp);
        let old = manifest(&kp, "7.0.1", NEW); // genuinely signed, but older
        let e = check_new_helper(&old, NEW, "linux", "7.0.3", &v).unwrap_err();
        assert!(e.contains("older"), "{e}");
    }

    #[test]
    fn truncated_or_wrong_file_is_refused() {
        let kp = test_key();
        let v = verifier(&kp);
        let m = manifest(&kp, "7.0.3", NEW);
        assert!(check_new_helper(&m, &NEW[..NEW.len() - 1], "linux", "7.0.2", &v).is_err());
        assert!(check_new_helper(&m, b"", "linux", "7.0.2", &v).is_err());
        // The Mac build's bytes offered to a Linux helper.
        assert!(check_new_helper(&m, b"mac build", "linux", "7.0.2", &v).is_err());
        // An OS the manifest doesn't sign for.
        assert!(check_new_helper(&m, NEW, "windows", "7.0.2", &v).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_non_regular_sources_are_refused() {
        let d = scratch("src");
        let real = d.join("real");
        std::fs::write(&real, NEW).unwrap();
        assert_eq!(read_regular_nofollow(&real, 1024).unwrap(), NEW);
        let link = d.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(read_regular_nofollow(&link, 1024).is_err(), "symlink must be refused");
        assert!(read_regular_nofollow(&d, 1024).is_err(), "a folder must be refused");
        assert!(read_regular_nofollow(Path::new("/dev/zero"), 1024).is_err(), "a device");
        assert!(read_regular_nofollow(&real, 4).is_err(), "over the size cap");
        assert!(read_regular_nofollow(&d.join("missing"), 1024).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn happy_path_replaces_the_pinned_copy_atomically() {
        use std::os::unix::fs::PermissionsExt;
        let kp = test_key();
        let v = verifier(&kp);
        let d = scratch("dst"); // stands in for /usr/local/lib/dreamnail
        let pinned = d.join("dreamnail-tunhelper");
        std::fs::write(&pinned, b"old helper").unwrap();
        let src = d.join("staged-new");
        std::fs::write(&src, NEW).unwrap();
        let mpath = d.join("manifest.json");
        std::fs::write(&mpath, manifest(&kp, "7.0.3", NEW)).unwrap();

        // Exactly what root_self_update does, minus "am I root at the real path".
        let text = String::from_utf8(read_regular_nofollow(&mpath, MAX_MANIFEST).unwrap()).unwrap();
        let bytes = read_regular_nofollow(&src, MAX_HELPER).unwrap();
        check_new_helper(&text, &bytes, "linux", "7.0.2", &v).unwrap();
        // Swapping the source AFTER it was read changes nothing: we install the
        // bytes we verified.
        std::fs::write(&src, b"swapped after the check").unwrap();
        install_atomic(&pinned, &bytes, false).unwrap();

        assert_eq!(std::fs::read(&pinned).unwrap(), NEW);
        let mode = std::fs::metadata(&pinned).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        let left: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".new-"))
            .collect();
        assert!(left.is_empty(), "no temp file left behind: {left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn refused_input_leaves_the_pinned_copy_untouched() {
        let kp = test_key();
        let v = verifier(&kp);
        let d = scratch("keep");
        let pinned = d.join("dreamnail-tunhelper");
        std::fs::write(&pinned, b"old helper").unwrap();
        let m = manifest(&kp, "7.0.3", NEW);
        assert!(check_new_helper(&m, b"tampered", "linux", "7.0.2", &v).is_err());
        assert_eq!(std::fs::read(&pinned).unwrap(), b"old helper");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_destinations_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        // A folder other users can write.
        let d = scratch("open");
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(install_atomic(&d.join("h"), NEW, false).is_err());
        let _ = std::fs::remove_dir_all(&d);
        // The destination is a planted symlink / folder.
        let d = scratch("planted");
        let victim = d.join("victim");
        std::fs::write(&victim, b"do not touch").unwrap();
        let dst = d.join("h");
        std::os::unix::fs::symlink(&victim, &dst).unwrap();
        assert!(install_atomic(&dst, NEW, false).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"do not touch");
        std::fs::remove_file(&dst).unwrap();
        std::fs::create_dir(&dst).unwrap();
        assert!(install_atomic(&dst, NEW, false).is_err());
        // The "folder" is itself a symlink.
        let real = d.join("realdir");
        std::fs::create_dir(&real).unwrap();
        let fake = d.join("fakedir");
        std::os::unix::fs::symlink(&real, &fake).unwrap();
        assert!(install_atomic(&fake.join("h"), NEW, false).is_err());
        // As root rules: a folder not owned by root is refused (we aren't root).
        // SAFETY: geteuid only reads this process's effective uid.
        if unsafe { libc::geteuid() } != 0 {
            assert!(install_atomic(&real.join("h"), NEW, true).is_err());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn self_update_refuses_to_run_unprivileged() {
        // SAFETY: geteuid only reads this process's effective uid.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        assert_eq!(root_self_update(Path::new("/nonexistent/m"), Path::new("/nonexistent/h")), 2);
    }
}
