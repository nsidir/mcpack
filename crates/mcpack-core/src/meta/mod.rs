//! Mojang / loader metadata models and rule evaluation.

pub mod java;
pub mod loader;
pub mod mojang;

/// `1.20.4` → `[1, 20, 4]`; `26.2-snapshot-1`, `1.21.11-pre1` → the release they lead to;
/// weekly snapshots (`23w13a`) and odd ids → `None`.
pub fn mc_version_parts(mc: &str) -> Option<Vec<u32>> {
    mc.split(['-', ' ', '_']).next()?.split('.').map(|p| p.parse().ok()).collect()
}

/// Is this Minecraft `version` or newer? Weekly snapshots count as new: the old ones are rare.
pub fn mc_at_least(mc: &str, version: &str) -> bool {
    match (mc_version_parts(mc), mc_version_parts(version)) {
        (Some(a), Some(b)) => a >= b,
        _ => true,
    }
}

/// Resource pack format of a Minecraft release, where known. Packs for another format are switched
/// off by the game unless `options.txt` says that the player wants them anyway.
pub fn resource_pack_format(mc: &str) -> Option<u32> {
    const FORMATS: &[(&str, u32)] = &[
        ("1.6.1", 1),
        ("1.9", 2),
        ("1.11", 3),
        ("1.13", 4),
        ("1.15", 5),
        ("1.16.2", 6),
        ("1.17", 7),
        ("1.18", 8),
        ("1.19", 9),
        ("1.19.3", 12),
        ("1.19.4", 13),
        ("1.20", 15),
        ("1.20.2", 18),
        ("1.20.3", 22),
        ("1.20.5", 32),
        ("1.21", 34),
        ("1.21.2", 42),
        ("1.21.4", 46),
        ("1.21.5", 55),
        ("1.21.6", 63),
        ("1.21.7", 64),
        ("1.21.9", 69),
        ("1.21.11", 75),
    ];
    let v = mc_version_parts(mc).filter(|_| !mc.contains('-'))?;
    // Newer than this list: unknown.
    if v > vec![1, 21, 11] {
        return None;
    }
    FORMATS.iter().rev().find(|(from, _)| mc_version_parts(from).is_some_and(|f| v >= f)).map(|(_, n)| *n)
}

/// Platform facts used for library/argument rule evaluation.
#[derive(Debug, Clone)]
pub struct Platform {
    /// Mojang OS name: `windows`, `osx`, `linux`.
    pub os: &'static str,
    /// `x86_64`, `x86`, `aarch64`...
    pub arch: &'static str,
}

impl Platform {
    pub fn current() -> Self {
        let os = match std::env::consts::OS {
            "windows" => "windows",
            "macos" => "osx",
            _ => "linux",
        };
        Self { os, arch: std::env::consts::ARCH }
    }

    pub fn is_64bit(&self) -> bool {
        matches!(self.arch, "x86_64" | "aarch64")
    }

    /// Names of this system in Mojang's list of Java runtimes, the best first. Windows and macOS on ARM
    /// also run programs for x64, and there is no old Java for them otherwise.
    pub fn java_runtime_keys(&self) -> &'static [&'static str] {
        match (self.os, self.arch) {
            ("windows", "x86") => &["windows-x86"],
            ("windows", "aarch64") => &["windows-arm64", "windows-x64"],
            ("windows", _) => &["windows-x64"],
            ("osx", "aarch64") => &["mac-os-arm64", "mac-os"],
            ("osx", _) => &["mac-os"],
            ("linux", "x86") => &["linux-i386"],
            ("linux", "x86_64") => &["linux"],
            _ => &[],
        }
    }

    pub fn classpath_separator(&self) -> &'static str {
        if self.os == "windows" {
            ";"
        } else {
            ":"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minecraft_versions() {
        assert!(mc_at_least("1.13", "1.13"));
        assert!(mc_at_least("1.20.1", "1.13"));
        assert!(!mc_at_least("1.12.2", "1.13"));
        assert!(!mc_at_least("1.7.10", "1.13"));
        assert!(mc_at_least("26.1", "1.21.11"));
        assert!(mc_at_least("26.2-snapshot-1", "26.1"));
        assert!(mc_at_least("23w13a", "1.13"));
        assert_eq!(mc_version_parts("1.21.11-pre1"), Some(vec![1, 21, 11]));
        assert_eq!(mc_version_parts("23w13a"), None);
    }

    #[test]
    fn pack_formats() {
        for (mc, want) in [("1.5.2", None), ("1.8.9", Some(1)), ("1.12.2", Some(3)), ("1.16.1", Some(5)), ("1.16.5", Some(6)), ("1.20.1", Some(15)), ("1.21.1", Some(34)), ("26.1", None), ("23w13a", None)] {
            assert_eq!(resource_pack_format(mc), want, "{mc}");
        }
    }
}
