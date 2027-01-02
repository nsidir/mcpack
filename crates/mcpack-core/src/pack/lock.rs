//! `pack.lock`: fully resolved, reproducible content list.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::schema::{ModKind, ModSpec, Source};
use crate::error::{IoContext, Result};
use crate::meta::loader::LoaderKind;
use crate::util;

pub const LOCK_FILE: &str = "pack.lock";

/// 2: `filename` is the author's own file name. Version 1 replaced every unusual character by `_`.
pub const LOCK_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LockFile {
    pub lock_version: u32,
    /// Fingerprint of the resolution inputs (mc, loader, all mod specs) at lock time.
    pub inputs: String,
    pub minecraft: String,
    pub loader: LoaderKind,
    /// Concrete loader version ("" for vanilla).
    pub loader_version: String,
    #[serde(default, rename = "entry")]
    pub entries: Vec<LockEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LockEntry {
    /// `source:project_id` (url/file: `url:<filename>` / `file:<path>`). A pack can ask for a project
    /// more than once; further versions of it end with `#<version id>`.
    pub key: String,
    pub source: Source,
    pub kind: ModKind,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub name: String,
    #[serde(default)]
    pub version_id: String,
    #[serde(default)]
    pub version_number: String,
    pub filename: String,
    /// Folder inside the instance, when it is not the one for this kind of content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Download URL; `None` when manual download is required (CurseForge opt-out) or local file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Local source path (source = file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Web page for manual downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
    /// Keys of required dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps: Vec<String>,
    /// Keys of projects declared incompatible.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incompatible: Vec<String>,
    /// Fingerprints of the top-level specs that requested this entry directly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requested_by: Vec<String>,
}

impl LockEntry {
    /// Folder of the file inside the instance.
    pub fn target_dir(&self) -> &str {
        self.dir.as_deref().unwrap_or(self.kind.dir())
    }

    pub fn matches_ident(&self, ident: &str) -> bool {
        let ident = ident.trim();
        let (src, id) = match ident.split_once(':') {
            Some((s, i)) if Source::parse(s).is_some() => (Source::parse(s), i),
            _ => (None, ident),
        };
        if let Some(s) = src {
            if s != self.source {
                return false;
            }
        }
        self.project_id.eq_ignore_ascii_case(id)
            || self.slug.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(id))
            || self.filename.eq_ignore_ascii_case(id)
            || self.path.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(id))
            || self.key.eq_ignore_ascii_case(ident)
    }
}

impl LockFile {
    /// `ident` and all other names of the projects it can mean. Imported packs list mods by number; people
    /// use the name from the address of their page.
    pub fn names_of(&self, ident: &str) -> Vec<String> {
        let mut names = vec![ident.trim().to_string()];
        for e in self.entries.iter().filter(|e| e.matches_ident(ident)) {
            let of_source = |name: &String| format!("{}:{name}", e.source.as_str());
            names.push(of_source(&e.project_id));
            names.extend(e.slug.iter().map(of_source));
            if e.source == Source::Url {
                // pack.toml can have nothing but the address.
                names.extend(e.url.iter().map(of_source));
            }
        }
        names
    }

    /// What asked for the entry with exactly this key. A pack can have two files of one project, and then
    /// the names of the project mean both.
    pub fn asked_for(&self, key: &str) -> Option<impl Fn(&ModSpec) -> bool + '_> {
        let e = self.entries.iter().find(|e| e.key == key.trim()).filter(|e| !e.requested_by.is_empty())?;
        Some(|spec: &ModSpec| e.requested_by.contains(&spec.resolution_fingerprint()))
    }

    /// Names of the entries that need `ident`.
    pub fn needed_by(&self, ident: &str) -> Vec<String> {
        let keys: Vec<&String> = self.entries.iter().filter(|e| e.matches_ident(ident)).map(|e| &e.key).collect();
        self.entries.iter().filter(|e| e.deps.iter().any(|d| keys.contains(&d))).map(|e| e.name.clone()).collect()
    }

    pub fn load(pack_dir: &Path) -> Result<Option<LockFile>> {
        let p = pack_dir.join(LOCK_FILE);
        if !p.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&p).ctx(&p)?;
        let mut lock: LockFile = toml::from_str(&text)?;
        lock.upgrade();
        // Packs are shared, lock included. Names and hashes become paths, so they have to be just that.
        for e in &mut lock.entries {
            e.filename = util::safe_filename(&e.filename);
            e.sha1 = e.sha1.take().filter(|s| util::is_sha1(s));
        }
        Ok(Some(lock))
    }

    /// Bring a lock written by an older mcpack up to date, without asking any server.
    fn upgrade(&mut self) {
        if self.lock_version >= LOCK_VERSION {
            return;
        }
        // The URL still ends with the real name.
        let mut renamed: HashMap<String, String> = HashMap::new();
        for e in &mut self.entries {
            let Some(last) = e.url.as_deref().map(util::url_last_segment) else { continue };
            let name = util::percent_decode(last);
            // `source = "url"` entries took the segment as it was, and can have a name from pack.toml instead.
            let changed = util::safe_component(if e.source == Source::Url { last } else { &name });
            let real = util::safe_filename(&name);
            if changed != e.filename || real == e.filename {
                continue;
            }
            if e.source == Source::Url {
                let key = format!("url:{real}");
                renamed.insert(std::mem::replace(&mut e.key, key.clone()), key);
                e.project_id = real.clone();
                e.name = real.clone();
            }
            e.filename = real;
        }
        if !renamed.is_empty() {
            for k in self.entries.iter_mut().flat_map(|e| e.deps.iter_mut().chain(&mut e.incompatible)) {
                if let Some(new) = renamed.get(k) {
                    *k = new.clone();
                }
            }
        }
        self.lock_version = LOCK_VERSION;
    }

    pub fn save(&self, pack_dir: &Path) -> Result<()> {
        let mut text = String::from("# Generated by mcpack. Do not edit by hand; run `resolve` instead.\n");
        text.push_str(&toml::to_string_pretty(self)?);
        util::write_atomic(&pack_dir.join(LOCK_FILE), text.as_bytes())
    }

    pub fn get(&self, key: &str) -> Option<&LockEntry> {
        self.entries.iter().find(|e| e.key == key)
    }

    pub fn by_key(&self) -> HashMap<&str, &LockEntry> {
        self.entries.iter().map(|e| (e.key.as_str(), e)).collect()
    }

    /// Entries needed for the given top-level spec fingerprints (transitive closure over deps).
    pub fn closure(&self, top_fps: &[String]) -> Vec<&LockEntry> {
        let map = self.by_key();
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        let top: Vec<&LockEntry> = self.entries.iter().filter(|e| e.requested_by.iter().any(|f| top_fps.contains(f))).collect();
        let asked_for: HashSet<(Source, &str)> = top.iter().map(|e| (e.source, e.project_id.as_str())).collect();
        let mut stack: Vec<&str> = top.iter().map(|e| e.key.as_str()).collect();
        while let Some(k) = stack.pop() {
            if !keys.insert(k) {
                continue;
            }
            for d in map.get(k).into_iter().flat_map(|e| &e.deps) {
                // This profile asks for a version of its own: that one is for its dependents, too.
                let own = map.get(d.as_str()).is_some_and(|e| asked_for.contains(&(e.source, e.project_id.as_str())));
                if !own {
                    stack.push(d);
                }
            }
        }
        self.entries.iter().filter(|e| keys.contains(e.key.as_str())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(source: Source, filename: &str, url: Option<&str>) -> LockEntry {
        LockEntry {
            key: if source == Source::Url { format!("url:{filename}") } else { format!("{}:{filename}", source.as_str()) },
            source,
            project_id: filename.into(),
            name: filename.into(),
            filename: filename.into(),
            url: url.map(str::to_string),
            manual: url.is_none(),
            ..Default::default()
        }
    }

    /// Names as mcpack 0.7.0 wrote them to the lock of a real pack (50 Days Later), and their URLs.
    #[test]
    fn old_locks_get_the_real_file_names_back() {
        const CDN: &str = "https://edge.forgecdn.net/files/1/2/";
        let cases = [
            ("_mixinbooter-11.17.jar", "%21mixinbooter-11.17.jar", "!mixinbooter-11.17.jar"),
            ("_FermiumBooter-1.6.3.jar", "%60FermiumBooter-1.6.3.jar", "`FermiumBooter-1.6.3.jar"),
            ("JRFTL_1.12.2_-1.1.jar", "JRFTL%5B1.12.2%5D-1.1.jar", "JRFTL[1.12.2]-1.1.jar"),
            ("Flan_s_Mod-1.12.2.jar", "Flan%27s%20Mod-1.12.2.jar", "Flan's Mod-1.12.2.jar"),
            ("InventoryTweaks-1.64+dev.151.jar", "InventoryTweaks-1.64+dev.151.jar", "InventoryTweaks-1.64+dev.151.jar"),
            // Somebody else's name for the file: nothing to recover, so nothing changes.
            ("_renamed_.jar", "original.jar", "_renamed_.jar"),
        ];
        let mut lock = LockFile { lock_version: 1, ..Default::default() };
        lock.entries = cases.iter().map(|(old, url, _)| entry(Source::Curseforge, old, Some(&format!("{CDN}{url}")))).collect();
        lock.entries.push(entry(Source::Curseforge, "_manual_.jar", None));
        lock.upgrade();
        let names: Vec<&str> = lock.entries.iter().map(|e| e.filename.as_str()).collect();
        let want: Vec<&str> = cases.iter().map(|c| c.2).chain(["_manual_.jar"]).collect();
        assert_eq!(names, want);
        assert_eq!(lock.lock_version, LOCK_VERSION);
    }

    #[test]
    fn old_url_entries_keep_their_links() {
        let mut lock = LockFile { lock_version: 1, ..Default::default() };
        let mut user = entry(Source::Modrinth, "user.jar", Some("https://x.y/user.jar"));
        user.deps = vec!["url:a_20b.jar".into()];
        lock.entries = vec![
            entry(Source::Url, "a_20b.jar", Some("https://x.y/a%20b.jar")),
            // Named in pack.toml: not ours to change.
            entry(Source::Url, "a_b.jar", Some("https://x.y/a%20b.jar")),
            user,
        ];
        lock.upgrade();
        assert_eq!((lock.entries[0].key.as_str(), lock.entries[0].filename.as_str()), ("url:a b.jar", "a b.jar"));
        assert_eq!(lock.entries[1].filename, "a_b.jar");
        assert_eq!(lock.entries[2].deps, ["url:a b.jar"]);
        // A current lock is taken as it is.
        let mut new = LockFile { lock_version: LOCK_VERSION, entries: vec![entry(Source::Curseforge, "_x.jar", Some("https://x.y/%21x.jar"))], ..Default::default() };
        new.upgrade();
        assert_eq!(new.entries[0].filename, "_x.jar");
    }
}
