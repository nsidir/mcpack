//! How much memory the game gets.

use std::path::Path;

use crate::error::{Error, Result};
use crate::meta::mc_at_least;
use crate::process;

/// What the JVM needs at least to start the oldest versions.
const SMALLEST: u64 = 256;

/// `4G`, `4 GB`, `1.5g`, `4096M`, `4096` (MB), `4` (GB) → MB. `None` if it is no amount of memory.
pub fn parse_mb(text: &str) -> Option<u64> {
    // Quotes come along when a value is copied from a file.
    let t = text.trim().trim_matches(['"', '\'']).trim().to_ascii_uppercase().replace(',', ".");
    let t = t.trim_start_matches("-XMX").trim_start_matches("-XMS");
    let digits = t.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(t.len());
    let n: f64 = t[..digits].parse().ok()?;
    let mb = match t[digits..].trim() {
        "T" | "TB" | "TIB" => n * 1024.0 * 1024.0,
        "G" | "GB" | "GIB" => n * 1024.0,
        "M" | "MB" | "MIB" => n,
        "K" | "KB" | "KIB" => n / 1024.0,
        // Nobody gives a game 8 MB.
        "" if n <= 64.0 => n * 1024.0,
        "" if n >= 16.0 * 1024.0 * 1024.0 => n / 1024.0 / 1024.0,
        "" => n,
        _ => return None,
    };
    (1.0..1e9).contains(&mb).then_some(mb as u64)
}

/// A setting as it was written → MB, or what is wrong with it.
pub fn setting(name: &str, text: &str) -> Result<u64> {
    match parse_mb(text) {
        Some(mb) if mb >= SMALLEST => Ok(mb),
        Some(mb) => Err(Error::Invalid(format!("{name} = \"{text}\" is only {mb} MB; Minecraft needs more, e.g. \"4G\""))),
        None => Err(Error::Invalid(format!("{name} = \"{text}\" is no amount of memory; write for example \"4G\" or \"6144M\""))),
    }
}

/// Heap size in MB when neither the pack nor the player set one.
///
/// The JVM's own choice, a quarter of the computer's memory, is too little for a modpack on most
/// computers: on one with 8 GB, a pack of 75 mods spent a third of its time collecting garbage.
pub fn default_mb(minecraft: &str, mods: usize, ram_mb: Option<u64>) -> u64 {
    let game = match minecraft {
        mc if mc_at_least(mc, "26.1") => 4096,
        mc if mc_at_least(mc, "1.18") => 3072,
        _ => 2048,
    };
    let modded = match mods {
        0 => 0,
        1..=40 => 3072,
        41..=120 => 4096,
        121..=220 => 6144,
        _ => 8192,
    };
    // The system, a browser and what the game uses outside its heap need the rest.
    let most = ram_mb.map_or(4096, |r| r * 55 / 100 / 256 * 256).max(1024);
    u64::max(game, modded).min(most)
}

/// The most a game can get on a computer with this much memory, in MB. With more, the computer would
/// move memory to the disk all the time, and the game with it.
pub fn most_for(ram_mb: u64) -> u64 {
    (ram_mb * 80 / 100 / 256 * 256).max(1024)
}

/// `4 GB`, `1.5 GB`, `768 MB`
pub fn shown(mb: u64) -> String {
    match mb {
        0..=1023 => format!("{mb} MB"),
        _ if mb % 1024 == 0 => format!("{} GB", mb / 1024),
        _ => format!("{:.1} GB", mb as f64 / 1024.0),
    }
}

/// The same for an instance on this computer.
pub fn default_for(minecraft: &str, game_dir: &Path) -> (u64, usize) {
    let mods = count_mods(game_dir);
    (default_mb(minecraft, mods, process::total_memory_mb()), mods)
}

/// Mod jars of an instance, also those Forge looks for in `mods/<Minecraft version>/`.
pub fn count_mods(game_dir: &Path) -> usize {
    let files = crate::util::walk_files(&game_dir.join("mods")).unwrap_or_default();
    files.iter().filter(|f| f.to_ascii_lowercase().ends_with(".jar")).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        for (text, mb) in [
            ("4G", 4096),
            ("4g", 4096),
            ("\"2G\"", 2048),
            (" 6 GB ", 6144),
            ("1.5G", 1536),
            ("1,5G", 1536),
            ("4GiB", 4096),
            ("2048", 2048),
            ("512MB", 512),
            ("1048576k", 1024),
            ("8", 8192),
            ("4294967296", 4096),
            ("-Xmx3G", 3072),
        ] {
            assert_eq!(parse_mb(text), Some(mb), "{text}");
        }
        for text in ["", "G", "a lot", "4X", "-4G", "4G4", "..", "0"] {
            assert_eq!(parse_mb(text), None, "{text}");
        }
    }

    #[test]
    fn settings_say_what_is_wrong() {
        assert_eq!(setting("jvm.memory", "4G").unwrap(), 4096);
        assert!(setting("jvm.memory", "lots").unwrap_err().to_string().contains("jvm.memory = \"lots\""));
        assert!(setting("jvm.memory", "100M").unwrap_err().to_string().contains("only 100 MB"));
    }

    #[test]
    fn defaults_fit_the_pack_and_the_computer() {
        let gb = |n: u64| Some(n * 1024);
        // 50 Days Later: 75 mods.
        assert_eq!(default_mb("1.12.2", 75, gb(16)), 4096);
        assert_eq!(default_mb("1.12.2", 75, gb(8)), 4096);
        assert_eq!(default_mb("1.20.1", 300, gb(32)), 8192);
        assert_eq!(default_mb("1.20.1", 300, gb(8)), 4352);
        assert_eq!(default_mb("1.8.9", 0, gb(16)), 2048);
        assert_eq!(default_mb("26.1", 0, gb(16)), 4096);
        // Little memory, or unknown.
        assert_eq!(default_mb("1.20.1", 300, gb(4)), 2048);
        assert_eq!(default_mb("1.20.1", 300, gb(1)), 1024);
        assert_eq!(default_mb("1.20.1", 300, None), 4096);
    }

    #[test]
    fn limits_and_words() {
        assert_eq!((most_for(8192), most_for(16384), most_for(512)), (6400, 13056, 1024));
        assert_eq!([768, 1024, 1536, 8192].map(shown), ["768 MB", "1 GB", "1.5 GB", "8 GB"]);
    }

    #[test]
    fn mods_are_counted_in_subfolders_too() {
        let d = tempfile::tempdir().unwrap();
        for f in ["mods/a.jar", "mods/1.12.2/b.JAR", "mods/readme.txt", "config/c.jar"] {
            crate::util::write_atomic(&d.path().join(f), b"").unwrap();
        }
        assert_eq!(count_mods(d.path()), 2);
        assert_eq!(count_mods(&d.path().join("none")), 0);
    }
}
