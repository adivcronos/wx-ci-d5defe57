//! "What computer is this?" for the operator's device list: a short hardware
//! model ("MacBook Air (Apple M4)", "LENOVO ThinkPad X1 Carbon") and OS
//! ("macOS 15.1", "Windows 11 Pro 24H2", "Ubuntu 24.04.1 LTS"). Sent in the
//! signed-in /api/me check-in; the server pairs it with the device's live
//! connection address. No serial numbers, hostnames or user names — model and
//! OS only. Computed once per run (the macOS probe takes ~0.5s) and cached.

use std::process::Command;
use std::sync::OnceLock;

/// (model, os) — either may be empty if the OS won't say.
pub fn device_info() -> (String, String) {
    static CACHE: OnceLock<(String, String)> = OnceLock::new();
    CACHE
        .get_or_init(|| (clip(&probe_model()), clip(&probe_os())))
        .clone()
}

fn clip(s: &str) -> String {
    let t: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    t.chars().take(64).collect()
}

#[allow(dead_code)] // only some per-OS probes use it
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let mut c = Command::new(cmd);
    c.args(args);
    crate::hide_console(&mut c);
    let out = c.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Pure: pick `key: value` out of `system_profiler`/`reg`-style text.
#[allow(dead_code)]
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let l = l.trim();
        l.strip_prefix(key)
            .map(|r| r.trim_start_matches([':', ' ']).trim())
            .filter(|v| !v.is_empty())
    })
}

/// Pure: a vendor + product pair, dropping placeholder junk OEMs ship.
#[allow(dead_code)]
fn join_vendor_product(vendor: &str, product: &str) -> String {
    let bad = |s: &str| {
        let l = s.trim().to_ascii_lowercase();
        l.is_empty()
            || l.contains("to be filled")
            || l.contains("system product name")
            || l.contains("system manufacturer")
            || l == "default string"
            || l == "none"
    };
    let (v, p) = (vendor.trim(), product.trim());
    match (bad(v), bad(p)) {
        (false, false) if p.to_ascii_lowercase().starts_with(&v.to_ascii_lowercase()) => p.to_string(),
        (false, false) => format!("{v} {p}"),
        (true, false) => p.to_string(),
        (false, true) => v.to_string(),
        _ => String::new(),
    }
}

#[cfg(target_os = "linux")]
fn probe_model() -> String {
    let rd = |f: &str| std::fs::read_to_string(format!("/sys/class/dmi/id/{f}")).unwrap_or_default();
    let vendor = rd("sys_vendor");
    let mut product = rd("product_name");
    // Lenovo puts the marketing name ("ThinkPad X1 Carbon Gen 11") in
    // product_version and a part number in product_name.
    if vendor.trim().eq_ignore_ascii_case("lenovo") {
        let v = rd("product_version");
        if !v.trim().is_empty() {
            product = v;
        }
    }
    join_vendor_product(&vendor, &product)
}

#[cfg(target_os = "linux")]
fn probe_os() -> String {
    let t = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    t.lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_else(|| "Linux".into())
}

#[cfg(target_os = "macos")]
fn probe_model() -> String {
    if let Some(t) = run("/usr/sbin/system_profiler", &["SPHardwareDataType"]) {
        let name = field(&t, "Model Name:").unwrap_or("");
        let chip = field(&t, "Chip:").or_else(|| field(&t, "Processor Name:")).unwrap_or("");
        match (name.is_empty(), chip.is_empty()) {
            (false, false) => return format!("{name} ({chip})"),
            (false, true) => return name.to_string(),
            _ => {}
        }
    }
    run("/usr/sbin/sysctl", &["-n", "hw.model"]).unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn probe_os() -> String {
    run("/usr/bin/sw_vers", &["-productVersion"])
        .map(|v| format!("macOS {v}"))
        .unwrap_or_else(|| "macOS".into())
}

#[cfg(windows)]
fn reg_value(key: &str, name: &str) -> String {
    // `reg query` prints "    Name    REG_SZ    Value".
    run("reg", &["query", key, "/v", name])
        .and_then(|t| {
            t.lines().find_map(|l| {
                let mut parts = l.trim().splitn(3, "    ");
                (parts.next()? == name).then_some(())?;
                let _ty = parts.next()?;
                Some(parts.next()?.trim().to_string())
            })
        })
        .unwrap_or_default()
}

#[cfg(windows)]
fn probe_model() -> String {
    let bios = r"HKLM\HARDWARE\DESCRIPTION\System\BIOS";
    join_vendor_product(&reg_value(bios, "SystemManufacturer"), &reg_value(bios, "SystemProductName"))
}

#[cfg(windows)]
fn probe_os() -> String {
    let cv = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut name = reg_value(cv, "ProductName");
    // Windows 11 still reports "Windows 10" in ProductName; the build number
    // tells them apart (22000+ = 11).
    let build: u32 = reg_value(cv, "CurrentBuildNumber").parse().unwrap_or(0);
    if build >= 22000 {
        name = name.replacen("Windows 10", "Windows 11", 1);
    }
    let disp = reg_value(cv, "DisplayVersion");
    if name.is_empty() {
        "Windows".into()
    } else if disp.is_empty() {
        name
    } else {
        format!("{name} {disp}")
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn probe_model() -> String {
    String::new()
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn probe_os() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_product_joining() {
        assert_eq!(join_vendor_product("Dell Inc.", "XPS 13 9340"), "Dell Inc. XPS 13 9340");
        assert_eq!(join_vendor_product("LENOVO", "ThinkPad X1 Carbon Gen 11"), "LENOVO ThinkPad X1 Carbon Gen 11");
        assert_eq!(join_vendor_product("ASUS", "ASUS TUF Gaming A15"), "ASUS TUF Gaming A15");
        assert_eq!(join_vendor_product("To Be Filled By O.E.M.", "B550M"), "B550M");
        assert_eq!(join_vendor_product("System manufacturer", "System Product Name"), "");
    }

    #[test]
    fn profiler_fields() {
        let t = "Hardware:\n\n    Hardware Overview:\n\n      Model Name: MacBook Air\n      Chip: Apple M4\n";
        assert_eq!(field(t, "Model Name:"), Some("MacBook Air"));
        assert_eq!(field(t, "Chip:"), Some("Apple M4"));
        assert_eq!(field(t, "Serial Number"), None);
    }

    #[test]
    fn this_machine_reports_something_short() {
        let (m, o) = device_info();
        assert!(m.len() <= 64 && o.len() <= 64);
        assert!(!o.is_empty());
    }
}
