//! `options.txt` management (key:value lines).

use std::collections::BTreeMap;
use std::path::Path;

use super::configpatch::scalar_string;
use crate::error::Result;
use crate::meta::{mc_at_least, resource_pack_format};
use crate::util::{self, TextFile};

/// Defaults that make automated launches smooth (only applied when the pack doesn't set them).
pub const AUTOMATION_DEFAULTS: &[(&str, &str)] = &[
    ("onboardAccessibility", "false"),
    ("skipMultiplayerWarning", "true"),
    ("tutorialStep", "none"),
    ("pauseOnLostFocus", "false"),
    ("joinedFirstServer", "true"),
];

/// Where mods keep the options a pack author chose. They copy the file when the player has no
/// `options.txt` yet, which mcpack would otherwise prevent by writing one first.
pub const DEFAULT_OPTIONS_FILES: &[&str] = &[
    "config/yosbr/options.txt",
    "config/defaultoptions/options.txt",
    "configureddefaults/options.txt",
    "config/defaultsettings/options.txt",
];

pub fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

pub fn read(path: &Path) -> Vec<(String, String)> {
    TextFile::read(path).map(|t| parse(&t.text)).unwrap_or_default()
}

/// Since 1.13 a resource pack is listed as `file/<name>`, next to built-in ones such as `vanilla`.
/// Before, the list held just the file names.
pub fn plain_pack_names(mc: &str) -> bool {
    !mc_at_least(mc, "1.13")
}

/// Does the game think that this resource pack was made for another version? It switches such packs
/// off unless they are in `incompatibleResourcePacks`. `false` when unsure.
pub fn for_other_version(pack: &Path, mc: &str) -> bool {
    let Some(game) = resource_pack_format(mc) else { return false };
    let text = if pack.is_dir() {
        TextFile::read(&pack.join("pack.mcmeta")).ok()
    } else {
        (|| {
            let mut zip = zip::ZipArchive::new(std::fs::File::open(pack).ok()?).ok()?;
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut zip.by_name("pack.mcmeta").ok()?, &mut bytes).ok()?;
            Some(TextFile::decode(bytes))
        })()
    };
    let Some(json) = text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t.text).ok()) else { return false };
    let Some((min, max)) = formats(&json["pack"]) else { return false };
    !(min..=max).contains(&(game as u64))
}

/// The pack formats a `pack.mcmeta` declares.
fn formats(pack: &serde_json::Value) -> Option<(u64, u64)> {
    // `15`, `[15, 18]` or `{"min_inclusive": 15, "max_inclusive": 18}`; since 1.21.9 `min_format`
    // and `max_format`, each a number or `[major, minor]`.
    let major = |v: &serde_json::Value| v.as_u64().or_else(|| v.get(0)?.as_u64());
    if let (Some(a), Some(b)) = (major(&pack["min_format"]), major(&pack["max_format"])) {
        return Some((a, b));
    }
    let single = pack["pack_format"].as_u64().map(|n| (n, n));
    let s = &pack["supported_formats"];
    // Only looked at since 1.20.2, which is format 18; earlier versions go by `pack_format` alone.
    let range = s
        .as_u64()
        .map(|n| (n, n))
        .or_else(|| Some((s.get(0)?.as_u64()?, s.get(1)?.as_u64()?)))
        .or_else(|| Some((s.get("min_inclusive")?.as_u64()?, s.get("max_inclusive")?.as_u64()?)));
    match (range, single) {
        (Some((a, b)), Some((n, _))) => Some((a.min(n), b.max(n))),
        (r, s) => r.or(s),
    }
}

/// What the pack wants in `options.txt`.
#[derive(Default)]
pub struct Wanted<'a> {
    pub options: &'a [(String, String)],
    /// Write [`AUTOMATION_DEFAULTS`] where nothing else is set.
    pub automation_defaults: bool,
    /// See [`plain_pack_names`].
    pub plain_pack_names: bool,
    /// File names of all resource packs of the pack, used while the file has no list yet.
    pub packs: &'a [String],
    /// Those that were just added. The others the player may have switched off in the game.
    pub new_packs: &'a [String],
    pub removed_packs: &'a [String],
    /// See [`for_other_version`].
    pub other_version: &'a [String],
}

/// Option values of `pack.toml` as the game writes them.
pub fn to_lines(options: &BTreeMap<String, toml::Value>) -> Vec<(String, String)> {
    options.iter().map(|(k, v)| (k.clone(), scalar_string(v))).collect()
}

/// Apply pack options; returns whether the file changed. `base`: what to start from when there is
/// no file yet.
pub fn apply(path: &Path, base: Option<&Path>, w: &Wanted, dry_run: bool) -> Result<bool> {
    let existing = TextFile::read_if_exists(path)?;
    let original = match (&existing, base) {
        (Some(t), _) => t.text.clone(),
        (None, Some(b)) => TextFile::read(b)?.text,
        (None, None) => String::new(),
    };
    let mut lines = parse(&original);
    if w.automation_defaults {
        for (k, v) in AUTOMATION_DEFAULTS {
            if !lines.iter().any(|(lk, _)| lk == k) {
                set(&mut lines, k, v.to_string());
            }
        }
    }
    for (k, v) in w.options {
        set(&mut lines, k, v.clone());
    }
    if !w.options.iter().any(|(k, _)| k == "resourcePacks") {
        enable_packs(&mut lines, w);
    }
    let text: String = lines.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    if existing.as_ref().is_some_and(|t| parse(&t.text) == lines) || (existing.is_none() && text.is_empty()) {
        return Ok(false);
    }
    if !dry_run {
        let bytes = existing.map_or_else(|| text.clone().into_bytes(), |t| t.encode(&text));
        util::write_atomic(path, &bytes)?;
    }
    Ok(true)
}

pub(crate) fn set(lines: &mut Vec<(String, String)>, k: &str, v: String) {
    match lines.iter_mut().find(|(lk, _)| lk == k) {
        Some(l) => l.1 = v,
        None => lines.push((k.to_string(), v)),
    }
}

/// Switch the pack's resource packs on when they are new, and take out removed ones.
fn enable_packs(lines: &mut Vec<(String, String)>, w: &Wanted) {
    let list_of = |lines: &[(String, String)], key: &str| -> Option<Vec<String>> {
        serde_json::from_str(&lines.iter().find(|(k, _)| k == key)?.1).ok()
    };
    let id = |name: &String| if w.plain_pack_names { name.clone() } else { format!("file/{name}") };
    let before = list_of(lines, "resourcePacks");
    let mut list = before.clone().unwrap_or_else(|| if w.plain_pack_names { vec![] } else { vec!["vanilla".into()] });
    if w.plain_pack_names {
        // mcpack up to 0.7.0 wrote the new form for every version, which old ones cannot find.
        list.retain(|p| p != "vanilla");
        for p in &mut list {
            if let Some(name) = p.strip_prefix("file/") {
                *p = name.to_string();
            }
        }
        let mut seen = std::collections::HashSet::new();
        list.retain(|p| seen.insert(p.clone()));
    }
    list.retain(|p| !w.removed_packs.iter().any(|r| *p == id(r)));
    let to_enable = if before.is_some() { w.new_packs } else { w.packs };
    for p in to_enable.iter().map(id) {
        if !list.contains(&p) {
            list.push(p);
        }
    }
    let nothing_to_say = before.is_none() && to_enable.is_empty();
    if !nothing_to_say && before.as_ref() != Some(&list) {
        set(lines, "resourcePacks", serde_json::to_string(&list).unwrap_or_default());
    }

    let other: Vec<String> = to_enable.iter().filter(|p| w.other_version.contains(p)).map(id).collect();
    let known = list_of(lines, "incompatibleResourcePacks");
    let mut accepted = known.clone().unwrap_or_default();
    accepted.retain(|p| !w.removed_packs.iter().any(|r| *p == id(r)));
    accepted.extend(other.into_iter().filter(|p| !known.iter().flatten().any(|k| k == p)));
    if accepted != known.clone().unwrap_or_default() {
        set(lines, "incompatibleResourcePacks", serde_json::to_string(&accepted).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn get(f: &Path, k: &str) -> Option<String> {
        read(f).into_iter().find(|(lk, _)| lk == k).map(|(_, v)| v)
    }

    #[test]
    fn applies_options_and_packs() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("options.txt");
        std::fs::write(&f, "version:3955\nrenderDistance:12\nresourcePacks:[\"vanilla\",\"file/old.zip\"]\n").unwrap();
        let opts = vec![("renderDistance".to_string(), "4".to_string())];
        let w = Wanted { options: &opts, automation_defaults: true, packs: &s(&["new.zip"]), new_packs: &s(&["new.zip"]), removed_packs: &s(&["old.zip"]), ..Default::default() };
        assert!(apply(&f, None, &w, false).unwrap());
        assert_eq!(get(&f, "renderDistance").as_deref(), Some("4"));
        assert_eq!(get(&f, "version").as_deref(), Some("3955"));
        assert_eq!(get(&f, "onboardAccessibility").as_deref(), Some("false"));
        assert_eq!(get(&f, "resourcePacks").as_deref(), Some("[\"vanilla\",\"file/new.zip\"]"));
        let w = Wanted { options: &opts, packs: &s(&["new.zip"]), ..Default::default() };
        assert!(!apply(&f, None, &w, false).unwrap());
        // Switched off in the game: stays off.
        std::fs::write(&f, "renderDistance:4\nresourcePacks:[\"vanilla\"]\n").unwrap();
        assert!(!apply(&f, None, &w, false).unwrap());
    }

    #[test]
    fn before_1_13_packs_are_listed_by_name() {
        assert!(plain_pack_names("1.12.2") && plain_pack_names("1.7.10") && !plain_pack_names("1.13") && !plain_pack_names("26.1"));
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("options.txt");
        let packs = s(&["SRParasites32X.zip"]);
        let w = Wanted { plain_pack_names: true, packs: &packs, new_packs: &packs, ..Default::default() };
        assert!(apply(&f, None, &w, false).unwrap());
        assert_eq!(get(&f, "resourcePacks").as_deref(), Some("[\"SRParasites32X.zip\"]"));
        // What mcpack 0.7.0 left behind is repaired, also when the pack is not new any more.
        std::fs::write(&f, "resourcePacks:[\"vanilla\",\"file/SRParasites32X.zip\"]\n").unwrap();
        let w = Wanted { plain_pack_names: true, packs: &packs, ..Default::default() };
        assert!(apply(&f, None, &w, false).unwrap());
        assert_eq!(get(&f, "resourcePacks").as_deref(), Some("[\"SRParasites32X.zip\"]"));
    }

    #[test]
    fn packs_for_another_version_are_accepted() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("old.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        z.start_file("pack.mcmeta", zip::write::SimpleFileOptions::default()).unwrap();
        // With a byte order mark, as in the pack of 50 Days Later.
        std::io::Write::write_all(&mut z, "\u{feff}{\"pack\": {\"pack_format\": 3, \"description\": \"x\"}}".as_bytes()).unwrap();
        z.finish().unwrap();
        assert!(!for_other_version(&p, "1.12.2"));
        assert!(for_other_version(&p, "1.20.1"));
        assert!(!for_other_version(&p, "26.1"), "unknown versions are left alone");

        let f = d.path().join("options.txt");
        let packs = s(&["old.zip"]);
        let w = Wanted { packs: &packs, new_packs: &packs, other_version: &packs, ..Default::default() };
        apply(&f, None, &w, false).unwrap();
        assert_eq!(get(&f, "incompatibleResourcePacks").as_deref(), Some("[\"file/old.zip\"]"));
        let w = Wanted { removed_packs: &packs, ..Default::default() };
        apply(&f, None, &w, false).unwrap();
        assert_eq!(get(&f, "incompatibleResourcePacks").as_deref(), Some("[]"));
        assert_eq!(get(&f, "resourcePacks").as_deref(), Some("[\"vanilla\"]"));
    }

    #[test]
    fn pack_format_ranges() {
        let f = |t: &str| formats(&serde_json::from_str(t).unwrap());
        assert_eq!(f(r#"{"pack_format": 15}"#), Some((15, 15)));
        assert_eq!(f(r#"{"pack_format": 15, "supported_formats": [15, 34]}"#), Some((15, 34)));
        assert_eq!(f(r#"{"pack_format": 15, "supported_formats": {"min_inclusive": 9, "max_inclusive": 22}}"#), Some((9, 22)));
        assert_eq!(f(r#"{"min_format": [69, 0], "max_format": 75}"#), Some((69, 75)));
        assert_eq!(f("{}"), None);
    }

    #[test]
    fn windows_line_ends_are_no_change() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("options.txt");
        std::fs::write(&f, "a:1\r\nb:2\r\n").unwrap();
        let same = vec![("a".to_string(), "1".to_string())];
        assert!(!apply(&f, None, &Wanted { options: &same, ..Default::default() }, false).unwrap());
        let other = vec![("a".to_string(), "3".to_string())];
        assert!(apply(&f, None, &Wanted { options: &other, ..Default::default() }, false).unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"a:3\r\nb:2\r\n");
    }

    #[test]
    fn starts_from_the_authors_defaults() {
        let d = tempfile::tempdir().unwrap();
        let (f, base) = (d.path().join("options.txt"), d.path().join("base.txt"));
        std::fs::write(&base, "guiScale:3\n").unwrap();
        apply(&f, Some(&base), &Wanted { automation_defaults: true, ..Default::default() }, false).unwrap();
        assert_eq!(get(&f, "guiScale").as_deref(), Some("3"));
        assert_eq!(get(&f, "tutorialStep").as_deref(), Some("none"));
        // Later the player's own file counts.
        std::fs::write(&f, "guiScale:2\n").unwrap();
        assert!(!apply(&f, Some(&base), &Wanted::default(), false).unwrap());
        // Nothing to write: no empty file, which would also stop those mods.
        let g = d.path().join("none.txt");
        assert!(!apply(&g, None, &Wanted::default(), false).unwrap() && !g.exists());
    }
}
