//! The history of a pack: what its mods, settings and (if asked for) worlds were at some moment, and the way
//! back to it.
//!
//! Before every change, and at every launch, the state is written down. Files are kept once, by their
//! content: a mod is a second name (hard link) for the file that is there already and costs nothing, a config is a
//! copy, and the next snapshot only adds what has changed since. Everything is in `<pack>/.mcpack/history`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, IoContext, Result};
use crate::instance::{self, Hashes, Stamp};
use crate::meta::loader::LoaderKind;
use crate::pack::lock::{LockFile, LOCK_FILE};
use crate::pack::schema::ModKind;
use crate::pack::{Pack, PACK_FILE};
use crate::util::{self, TextFile};
use crate::worlds::blocking;
use crate::{paths, Launcher};

pub mod diff;

/// Folders of an instance with settings, of the game, its mods and their scripts.
pub(crate) const FOLDERS: &[&str] = &["config", "defaultconfigs", "kubejs", "scripts", "groovy", "openloader", "configureddefaults", "patchouli_books"];
/// Content that is a file each: mods, and what the player put next to them.
pub(crate) const CONTENT: &[&str] = &["mods", "resourcepacks", "shaderpacks"];
/// The settings of the pack itself that are large are pictures, sounds and structures: nobody edits them in place.
const LARGE: u64 = 1 << 20;
/// Text longer than this is not compared line by line.
const MAX_TEXT: u64 = 2 << 20;
/// Keep this many automatic snapshots unless the settings say otherwise.
pub const DEFAULT_LIMIT: usize = 40;
/// Automatic snapshots with worlds in them.
const WORLD_LIMIT: usize = 5;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileRef {
    pub sha1: String,
    pub size: u64,
    /// mcpack put it there and will again: it comes from pack.lock.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed: bool,
}

/// Path in the pack's folder → file.
pub type Tree = BTreeMap<String, FileRef>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Content {
    pub key: String,
    pub name: String,
    pub version: String,
    pub file: String,
    pub kind: ModKind,
}

/// The last game with exactly this state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Played {
    pub at_ms: u64,
    pub profile: String,
    pub session: String,
    /// started | ok (it came to the menu) | crashed | failed (an error screen instead of the menu)
    pub outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Update {
    pub name: String,
    pub from: String,
    pub to: String,
}

/// What is different from the snapshot before.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Changes {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<Update>,
    /// Settings and other files.
    #[serde(default)]
    pub files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub at_ms: u64,
    /// Why: `before update`, `launch`, or what the player wrote.
    pub reason: String,
    /// Made by the launcher itself. Only these are given up when there are too many.
    pub auto: bool,
    tree: String,
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version: String,
    pub content: Vec<Content>,
    /// Worlds that are part of it: `<profile>/<folder>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worlds: Vec<String>,
    #[serde(default)]
    pub changes: Changes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub played: Option<Played>,
    /// What it took on the disk.
    #[serde(default)]
    pub stored: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileChange {
    pub path: String,
    /// added | removed | changed
    pub status: &'static str,
    /// Settings that are different, when the file is of a kind that has some.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<diff::KeyChange>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<diff::Hunk>,
    /// Changed settings or lines altogether, if more than shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub more: Option<usize>,
    /// Only the order, comments or spaces are different.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub same_settings: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diff {
    pub from: String,
    pub to: String,
    pub added: Vec<Content>,
    pub removed: Vec<Content>,
    pub updated: Vec<Update>,
    pub files: Vec<FileChange>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    /// The state before, in case this was not such a good idea.
    pub undo: String,
    pub written: Vec<String>,
    pub removed: Vec<String>,
    /// The snapshot that the worlds are from, if they were brought back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worlds_from: Option<String>,
    pub warnings: Vec<String>,
}

/// What to bring back.
#[derive(Debug, Clone, Default)]
pub struct What {
    /// Only these files or folders.
    pub only: Vec<String>,
    /// The worlds of the snapshot as well, or of the next one that has any. They are replaced.
    pub worlds: bool,
}

pub struct History {
    dir: PathBuf,
    root: PathBuf,
}

impl History {
    pub fn open(pack_dir: &Path) -> Self {
        Self { dir: pack_dir.to_path_buf(), root: pack_dir.join(".mcpack/history") }
    }

    pub(crate) fn object(&self, sha1: &str) -> PathBuf {
        self.root.join("objects").join(sha1.get(..2).unwrap_or("xx")).join(sha1)
    }

    fn file(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    /// All snapshots, the newest first.
    pub fn list(&self) -> Vec<Snapshot> {
        let files = std::fs::read_dir(&self.root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| {
            p.extension().is_some_and(|x| x == "json") && p.file_stem().is_some_and(|s| s != "index")
        });
        let mut all: Vec<Snapshot> = files.filter_map(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok()).collect();
        all.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.id.cmp(&a.id)));
        all
    }

    /// By id, or `latest`, or `good`: the last one whose game came to the menu and did not crash.
    pub fn get(&self, id: &str) -> Result<Snapshot> {
        let found = match id {
            "latest" => self.list().into_iter().next(),
            "good" => self.list().into_iter().find(Snapshot::worked),
            id => self.list().into_iter().find(|s| s.id == id),
        };
        found.ok_or_else(|| {
            Error::NotFound(match id {
                "good" => "a snapshot whose game is known to have worked".into(),
                _ => format!("snapshot '{id}' of this pack"),
            })
        })
    }

    pub fn tree(&self, s: &Snapshot) -> Result<Tree> {
        let p = self.object(&s.tree);
        Ok(serde_json::from_slice(&std::fs::read(&p).ctx(&p)?)?)
    }

    fn write(&self, s: &Snapshot) -> Result<()> {
        util::write_atomic(&self.file(&s.id), &serde_json::to_vec_pretty(s)?)
    }

    /// Everything that belongs to the state of the pack now. `worlds`: of these profiles and folders, too.
    fn look(&self, worlds: &[String]) -> Result<(Tree, Vec<Content>)> {
        let index = self.root.join("index.json");
        let known: BTreeMap<String, Stamp> = std::fs::read(&index).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let before = known.clone();
        let mut hashes = Hashes::new(&self.dir, known);
        let mut tree = Tree::new();
        let mut add = |tree: &mut Tree, rel: String, managed: Option<&String>| -> Result<()> {
            let p = self.dir.join(&rel);
            // Gone since the folder was read, or not readable: the rest still counts.
            let Ok(m) = std::fs::metadata(&p) else { return Ok(()) };
            let sha1 = match managed {
                Some(sha) => sha.clone(),
                None => match hashes.sha1(&p) {
                    Ok(s) => s,
                    Err(_) => return Ok(()),
                },
            };
            tree.insert(rel, FileRef { sha1, size: m.len(), managed: managed.is_some() });
            Ok(())
        };
        for f in [PACK_FILE, LOCK_FILE] {
            add(&mut tree, f.into(), None)?;
        }
        let below = |root: &str| -> Result<Vec<String>> { Ok(util::walk_files(&self.dir.join(root))?.into_iter().map(|f| format!("{root}/{f}")).collect()) };
        for f in below("overrides")?.into_iter().chain(below("profiles")?) {
            add(&mut tree, f, None)?;
        }
        for profile in self.profiles() {
            let inst = paths::instance_dir(&self.dir, &profile);
            let managed = instance::managed_files(&inst);
            let at = |rel: &str| format!("run/{profile}/{rel}");
            for e in std::fs::read_dir(&inst).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let setting = (name.starts_with("options") && name.ends_with(".txt")) || name.ends_with(".cfg") || ["servers.dat", "hotbar.nbt"].contains(&name.as_str());
                if setting && e.path().is_file() {
                    add(&mut tree, at(&name), None)?;
                }
            }
            for d in FOLDERS {
                for f in below(&at(d))? {
                    add(&mut tree, f, None)?;
                }
            }
            for d in CONTENT {
                for f in util::walk_files(&inst.join(d))? {
                    let rel = format!("{d}/{f}");
                    // Unpacked resource packs are left out, and what mods write next to the jars.
                    let counts = ["jar", "zip", "txt", "litemod", "disabled"].iter().any(|x| f.to_lowercase().ends_with(&format!(".{x}")));
                    if counts && f.matches('/').count() <= 1 {
                        add(&mut tree, at(&rel), managed.get(&rel))?;
                    }
                }
            }
        }
        for w in worlds {
            let Some((profile, folder)) = w.split_once('/') else { continue };
            for f in below(&format!("run/{profile}/saves/{folder}"))?.into_iter().filter(|f| !f.ends_with("/session.lock")) {
                add(&mut tree, f, None)?;
            }
        }
        let now = hashes.into_known();
        if now != before {
            util::write_atomic(&index, &serde_json::to_vec(&now)?)?;
        }

        let mut content: Vec<Content> = LockFile::load(&self.dir)
            .ok()
            .flatten()
            .into_iter()
            .flat_map(|l| l.entries)
            .map(|e| Content { key: e.key, name: e.name, version: e.version_number, file: e.filename, kind: e.kind })
            .collect();
        for (rel, f) in tree.iter().filter(|(_, f)| !f.managed) {
            // Put there by hand.
            let mut p = rel.split('/');
            if let (Some("run"), Some(_), Some("mods"), Some(name)) = (p.next(), p.next(), p.next(), rel.rsplit('/').next()) {
                if name.ends_with(".jar") && !content.iter().any(|c| c.file == name) {
                    content.push(Content { key: format!("file:{name}"), name: name.into(), version: f.sha1[..8].into(), file: name.into(), kind: ModKind::Mod });
                }
            }
        }
        Ok((tree, content))
    }

    fn profiles(&self) -> Vec<String> {
        let dirs = std::fs::read_dir(self.dir.join("run")).into_iter().flatten().flatten().filter(|e| e.path().is_dir());
        let mut v: Vec<String> = dirs.map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with('.')).collect();
        v.sort();
        v
    }

    /// Write down the state of the pack. When it still is what it was, that is the snapshot before.
    pub fn commit(&self, reason: &str, auto: bool, worlds: &[String]) -> Result<Snapshot> {
        let (mut tree, content) = self.look(worlds)?;
        let last = self.list().into_iter().next();
        let last_tree = last.as_ref().and_then(|l| self.tree(l).ok()).unwrap_or_default();
        // Many mods write the date into their settings at every start. That is no other state.
        for (rel, f) in tree.iter_mut().filter(|(_, f)| !f.managed) {
            if let Some(old) = last_tree.get(rel).filter(|old| old.sha1 != f.sha1) {
                let texts = (text_of(&self.object(&old.sha1), old.size), text_of(&self.dir.join(rel), f.size));
                if matches!(&texts, (Some(a), Some(b)) if diff::only_dates(rel, a, b)) {
                    *f = old.clone();
                }
            }
        }
        let bytes = serde_json::to_vec(&tree)?;
        let id_of_tree = util::sha1_bytes(&bytes);
        // Worlds that the last one has as well do not make this one different either.
        let same = |l: &Snapshot| l.tree == id_of_tree || (auto && worlds.is_empty() && last_tree.iter().filter(|(p, _)| !p.contains("/saves/")).eq(tree.iter()));
        if let Some(l) = last.as_ref().filter(|l| same(l)) {
            if auto {
                return Ok(l.clone());
            }
            // The state is there already; now it has a name.
            let named = Snapshot { reason: reason.into(), auto: false, ..l.clone() };
            self.write(&named)?;
            return Ok(named);
        }
        if !self.root.exists() {
            util::ensure_dir(&self.root)?;
            // Whoever keeps the pack in git does not want this in there.
            let ignore = self.dir.join(".mcpack/.gitignore");
            std::fs::write(&ignore, "*\n").ctx(&ignore)?;
        }
        let mut stored = 0;
        for (rel, f) in &tree {
            stored += self.keep(rel, f)?;
        }
        util::write_atomic(&self.object(&id_of_tree), &bytes)?;
        let pack = Pack::load(&self.dir).ok();
        let lock = LockFile::load(&self.dir).ok().flatten().unwrap_or_default();
        let changes = match &last {
            Some(l) => changes(l, &last_tree, &content, &tree),
            None => Changes::default(),
        };
        let at_ms = util::now_millis();
        let snapshot = Snapshot {
            id: util::sha1_bytes(format!("{id_of_tree}{at_ms}").as_bytes())[..10].to_string(),
            at_ms,
            reason: reason.into(),
            auto,
            tree: id_of_tree,
            minecraft: pack.as_ref().map(|p| p.file.pack.minecraft.clone()).unwrap_or_default(),
            loader: pack.map(|p| p.file.pack.loader.kind).unwrap_or_default(),
            loader_version: lock.loader_version,
            content,
            worlds: worlds.to_vec(),
            changes,
            played: None,
            stored,
        };
        self.write(&snapshot)?;
        Ok(snapshot)
    }

    /// Put a file away unless it is there already. Returns the bytes this took.
    fn keep(&self, rel: &str, f: &FileRef) -> Result<u64> {
        let to = self.object(&f.sha1);
        if std::fs::metadata(&to).is_ok_and(|m| m.len() == f.size) {
            return Ok(0);
        }
        let from = self.dir.join(rel);
        let link = f.managed || (f.size > LARGE && !rel.starts_with("run/"));
        util::ensure_parent(&to)?;
        if link && !to.exists() && std::fs::hard_link(&from, &to).is_ok() {
            return Ok(0);
        }
        let tmp = util::temp_sibling(&to, "tmp");
        // The system shares the blocks instead of copying them where the file system can do that.
        let done = std::fs::copy(&from, &tmp).ctx(&from).and_then(|_| util::replace_file(&tmp, &to));
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done.map(|_| f.size)
    }

    /// Note how the game with this snapshot went.
    pub fn played(&self, id: &str, played: Played) -> Result<()> {
        let mut s = self.get(id)?;
        s.played = Some(played);
        self.write(&s)
    }

    /// Forget automatic snapshots beyond `limit`, and the files only they had. Never the last one that worked.
    pub fn prune(&self, limit: usize) -> Result<usize> {
        let all = self.list();
        let good = all.iter().find(|s| s.worked()).map(|s| s.id.clone());
        let auto = || all.iter().filter(|s| s.auto);
        // Worlds are large and hardly have a file in common with what they were a week ago.
        let large = auto().filter(|s| !s.worlds.is_empty()).skip(WORLD_LIMIT);
        let old: BTreeSet<&String> = auto().skip(limit.max(1)).chain(large).map(|s| &s.id).filter(|id| Some(*id) != good.as_ref()).collect();
        let old: Vec<String> = old.into_iter().cloned().collect();
        self.delete(&old)?;
        Ok(old.len())
    }

    pub fn delete(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        for id in ids {
            util::remove_if_exists(&self.file(&self.get(id)?.id))?;
        }
        let mut used: HashSet<String> = HashSet::new();
        for s in self.list() {
            // What cannot be read must not cost the files of the others.
            let Ok(tree) = self.tree(&s) else { return Ok(()) };
            used.extend(tree.into_values().map(|f| f.sha1));
            used.insert(s.tree);
        }
        for rel in util::walk_files(&self.root.join("objects"))? {
            if !used.contains(rel.rsplit('/').next().unwrap_or(&rel)) {
                util::remove_if_exists(&self.root.join("objects").join(&rel))?;
            }
        }
        Ok(())
    }

    fn read(&self, side: &Side, rel: &str) -> Option<String> {
        let f = side.tree.get(rel)?;
        text_of(&if side.now { self.dir.join(rel) } else { self.object(&f.sha1) }, f.size)
    }

    fn side(&self, id: &str) -> Result<Side> {
        if id == "now" {
            let (tree, content) = self.look(&[])?;
            return Ok(Side { id: "now".into(), tree, content, now: true });
        }
        let s = self.get(id)?;
        Ok(Side { tree: self.tree(&s)?, id: s.id, content: s.content, now: false })
    }

    /// Compare two snapshots, or one with `now`. `only`: everything about the files whose path contains this.
    pub fn diff(&self, from: &str, to: &str, only: Option<&str>) -> Result<Diff> {
        let (a, b) = (self.side(from)?, self.side(to)?);
        let c = compare(&a.content, &b.content);
        let mut files = Vec::new();
        let (max_keys, max_lines) = if only.is_some() { (usize::MAX, 5000) } else { (40, 120) };
        let names: BTreeSet<&String> = a.tree.keys().chain(b.tree.keys()).collect();
        for path in names.into_iter().filter(|p| only.is_none_or(|o| p.contains(o)) && !is_listed(p, &a.tree, &b.tree)) {
            let status = match (a.tree.get(path), b.tree.get(path)) {
                (Some(x), Some(y)) if x.sha1 == y.sha1 => continue,
                (Some(_), Some(_)) => "changed",
                (Some(_), None) => "removed",
                _ => "added",
            };
            // A world is no text, and its thousands of files say nothing.
            if path.contains("/saves/") {
                continue;
            }
            let mut change = FileChange { path: path.clone(), status, keys: vec![], hunks: vec![], more: None, same_settings: false };
            if status == "changed" || only.is_some() {
                let (old, new) = (self.read(&a, path), self.read(&b, path));
                if let (Some(old), Some(new)) = (old.or_else(|| (status == "added").then(String::new)), new.or_else(|| (status == "removed").then(String::new))) {
                    if only.is_none() && diff::only_dates(path, &old, &new) {
                        continue;
                    }
                    let keys = diff::keys(path, &old, &new);
                    change.same_settings = keys.as_ref().is_some_and(Vec::is_empty);
                    let mut keys = keys.unwrap_or_default();
                    if path == PACK_FILE && !keys.is_empty() {
                        // Which mods there are is said above, and better.
                        keys.retain(|k| !k.key.contains("mods["));
                        if keys.is_empty() && only.is_none() {
                            continue;
                        }
                    }
                    let mut hunks = if keys.is_empty() || only.is_some() { diff::hunks(&old, &new) } else { vec![] };
                    let lines: usize = hunks.iter().map(|h| h.lines.len()).sum();
                    change.more = [(keys.len() > max_keys, keys.len()), (lines > max_lines, lines)].into_iter().find(|(m, _)| *m).map(|(_, n)| n);
                    keys.truncate(max_keys);
                    let mut left = max_lines;
                    hunks.retain_mut(|h| {
                        h.lines.truncate(left);
                        left -= h.lines.len();
                        !h.lines.is_empty()
                    });
                    (change.keys, change.hunks) = (keys, hunks);
                }
            }
            files.push(change);
        }
        Ok(Diff { from: a.id, to: b.id, added: c.added, removed: c.removed, updated: c.updated, files })
    }

    /// Put a stored file somewhere. Checks that it still is what it was: a mod is only a link to a file others use, too.
    pub(crate) fn place(&self, f: &FileRef, to: &Path) -> Result<()> {
        let from = self.object(&f.sha1);
        let real = util::sha1_file(&from)?;
        if real != f.sha1 {
            return Err(Error::HashMismatch { what: to.display().to_string(), expected: f.sha1.clone(), actual: real });
        }
        match f.managed {
            true => util::link_or_copy(&from, to),
            false => util::replace_with_copy(&from, to),
        }
    }
}

struct Side {
    id: String,
    tree: Tree,
    content: Vec<Content>,
    now: bool,
}

impl Snapshot {
    /// Its game came to the menu, and did not crash later.
    pub fn worked(&self) -> bool {
        self.played.as_ref().is_some_and(|p| p.outcome == "ok")
    }
}

fn text_of(p: &Path, size: u64) -> Option<String> {
    if size > MAX_TEXT {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    // Pictures and the like.
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return None;
    }
    Some(TextFile::decode(bytes).text)
}

/// Mods and packs are compared by what pack.lock says about them, not as files.
fn is_listed(path: &str, a: &Tree, b: &Tree) -> bool {
    let of_content = path.strip_prefix("run/").and_then(|p| p.split('/').nth(1)).is_some_and(|d| CONTENT.contains(&d));
    path == LOCK_FILE || (of_content && ([a, b].iter().any(|t| t.get(path).is_some_and(|f| f.managed)) || path.ends_with(".jar")))
}

struct Compared {
    added: Vec<Content>,
    removed: Vec<Content>,
    updated: Vec<Update>,
}

fn compare(old: &[Content], new: &[Content]) -> Compared {
    let was: HashMap<&str, &Content> = old.iter().map(|c| (c.key.as_str(), c)).collect();
    let is: HashSet<&str> = new.iter().map(|c| c.key.as_str()).collect();
    let mut updated = Vec::new();
    for n in new {
        if let Some(o) = was.get(n.key.as_str()).filter(|o| (&o.version, &o.file) != (&n.version, &n.file)) {
            let named = |c: &Content| if o.version == n.version { c.file.clone() } else { c.version.clone() };
            updated.push(Update { name: n.name.clone(), from: named(o), to: named(n) });
        }
    }
    Compared {
        added: new.iter().filter(|c| !was.contains_key(c.key.as_str())).cloned().collect(),
        removed: old.iter().filter(|c| !is.contains(c.key.as_str())).cloned().collect(),
        updated,
    }
}

fn changes(last: &Snapshot, last_tree: &Tree, content: &[Content], tree: &Tree) -> Changes {
    let c = compare(&last.content, content);
    let names = |v: Vec<Content>| v.into_iter().map(|c| c.name).collect();
    let all: BTreeSet<&String> = last_tree.keys().chain(tree.keys()).collect();
    let files = all.into_iter().filter(|p| last_tree.get(*p) != tree.get(*p) && !is_listed(p, last_tree, tree) && !p.contains("/saves/")).count();
    Changes { added: names(c.added), removed: names(c.removed), updated: c.updated, files }
}

// ------------------------------------------------------------------ on the launcher

impl Launcher {
    /// Keep the state of a pack before something changes it. Never a reason not to go on: a full disk must not
    /// keep the player from removing a mod. Needs the pack's lock.
    pub(crate) async fn remember_state(&self, dir: &Path, reason: &str) -> Option<Snapshot> {
        self.remember_worlds(dir, reason, vec![]).await
    }

    /// With some worlds (`<profile>/<folder>`), because they are about to change for good.
    pub(crate) async fn remember_worlds(&self, dir: &Path, reason: &str, worlds: Vec<String>) -> Option<Snapshot> {
        let limit = self.ctx.cfg().history_limit;
        if limit == 0 || self.is_scratch(dir) {
            return None;
        }
        let (h, reason) = (History::open(dir), reason.to_string());
        let done = blocking(move || {
            let s = h.commit(&reason, true, &worlds)?;
            h.prune(limit)?;
            Ok(s)
        })
        .await;
        done.map_err(|e| tracing::warn!("no snapshot of {}: {e}", dir.display())).ok()
    }

    pub async fn history_list(&self, dir: &Path) -> Result<Vec<Snapshot>> {
        let dir = Self::norm(dir);
        Pack::load(&dir)?;
        blocking(move || Ok(History::open(&dir).list())).await
    }

    /// Keep the state as it is now, under a name. `worlds`: folders in `saves/` of this profile, or `*`.
    pub async fn history_save(&self, dir: &Path, profile: &str, label: &str, worlds: &[String]) -> Result<Snapshot> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        Pack::load(&dir)?.effective(profile)?;
        let all = instance::list_worlds(&paths::instance_dir(&dir, profile));
        let mut chosen: Vec<String> = Vec::new();
        for w in worlds {
            match w.as_str() {
                "*" => chosen = all.clone(),
                w if all.iter().any(|a| a == w) => chosen.push(w.into()),
                w => return Err(Error::NotFound(format!("world '{w}' in this profile"))),
            }
        }
        if !chosen.is_empty() && self.running_session(&dir, profile).is_some() {
            return Err(Error::Invalid("the game is running and writes to its worlds; close it first, or keep the settings only".into()));
        }
        let worlds: Vec<String> = chosen.into_iter().map(|w| format!("{profile}/{w}")).collect();
        let label = if label.trim().is_empty() { "saved by hand".to_string() } else { label.trim().to_string() };
        blocking(move || History::open(&dir).commit(&label, false, &worlds)).await
    }

    pub async fn history_diff(&self, dir: &Path, from: &str, to: &str, file: Option<&str>) -> Result<Diff> {
        let dir = Self::norm(dir);
        Pack::load(&dir)?;
        let _g = self.lock_pack(&dir).await?;
        let (from, to, file) = (from.to_string(), to.to_string(), file.map(str::to_string));
        blocking(move || History::open(&dir).diff(&from, &to, file.as_deref())).await
    }

    pub async fn history_delete(&self, dir: &Path, ids: &[String]) -> Result<()> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let ids = ids.to_vec();
        blocking(move || History::open(&dir).delete(&ids)).await
    }

    /// Go back to a snapshot. The state before is kept first, so this can be undone.
    pub async fn history_restore(&self, dir: &Path, id: &str, what: What) -> Result<RestoreReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        if let Some(s) = self.sessions().into_iter().find(|s| s.running && util::same_path(Path::new(&s.pack_dir), &dir)) {
            return Err(Error::Invalid(format!("the game is running (session {}); close it first", s.id)));
        }
        let h = History::open(&dir);
        let target = h.get(id)?;
        let mut tree = h.tree(&target)?;
        let (mut worlds, mut worlds_from) = (vec![], None);
        if what.worlds {
            // Worlds are kept at the moment before a game would change them for good. Then the pack has its new
            // version already, and somebody who wants the old one back chooses a snapshot from before.
            let all = h.list();
            let at = all.iter().position(|s| s.id == target.id).unwrap_or_default();
            let from = all[..=at].iter().rev().find(|s| !s.worlds.is_empty()).ok_or_else(|| Error::Invalid("there are no worlds in this snapshot or a later one".into()))?;
            if from.id != target.id {
                tree.extend(h.tree(from)?.into_iter().filter(|(p, _)| p.contains("/saves/")));
            }
            (worlds, worlds_from) = (from.worlds.clone(), Some(from.id.clone()));
        }
        let undo = {
            // The worlds as they are now, too, if they are about to be replaced.
            let now: Vec<String> = worlds.iter().filter(|w| w.split_once('/').is_some_and(|(p, f)| paths::instance_dir(&dir, p).join("saves").join(f).is_dir())).cloned().collect();
            let (h, reason) = (History::open(&dir), format!("before going back to “{}”", target.reason));
            blocking(move || h.commit(&reason, true, &now)).await?
        };
        let (now, was_on) = (h.tree(&undo)?, undo.minecraft.clone());
        let prefixes: Vec<&str> = what.only.iter().map(|o| o.trim_end_matches('/')).collect();
        let meant = |rel: &str| match rel.contains("/saves/") {
            true => worlds.iter().any(|w| w.split_once('/').is_some_and(|(p, f)| rel.starts_with(&format!("run/{p}/saves/{f}/")))),
            false => prefixes.is_empty() || prefixes.iter().any(|p| rel == *p || rel.starts_with(&format!("{p}/"))),
        };
        let all: BTreeSet<&String> = now.keys().chain(tree.keys()).filter(|r| meant(r)).collect();
        if !prefixes.is_empty() && all.is_empty() {
            return Err(Error::NotFound(format!("{} in this snapshot", what.only.join(", "))));
        }
        let mut report = RestoreReport { undo: undo.id, written: vec![], removed: vec![], worlds_from, warnings: vec![] };
        let put = |rel: &String, report: &mut RestoreReport| match (now.get(rel), tree.get(rel)) {
            (Some(a), Some(b)) if a.sha1 == b.sha1 => {}
            (_, Some(f)) => match h.place(f, &dir.join(rel)) {
                Ok(()) => report.written.push(rel.clone()),
                Err(e) => report.warnings.push(format!("{rel}: {e}")),
            },
            (_, None) => match util::remove_if_exists(&dir.join(rel)) {
                Ok(()) => report.removed.push(rel.clone()),
                Err(e) => report.warnings.push(format!("{rel}: {e}")),
            },
        };
        // First the pack, and what the sync makes of it; then the settings as they were on top of that.
        let (of_instances, of_pack): (Vec<&String>, Vec<&String>) = all.into_iter().partition(|r| r.starts_with("run/"));
        of_pack.iter().for_each(|r| put(r, &mut report));
        if !of_pack.is_empty() {
            self.bring_back_mods(&h, &tree, &mut report);
            self.sync_all(&dir, &h, &mut report).await;
        }
        let managed = |r: &String| [&now, &tree].iter().any(|t| t.get(r).is_some_and(|f| f.managed));
        of_instances.into_iter().filter(|r| !managed(r)).for_each(|r| put(r, &mut report));
        if prefixes.is_empty() {
            // The next change for good is worth a new question.
            crate::worlds::Told::forget(&dir);
        }
        if prefixes.is_empty() && was_on != target.minecraft {
            // Worlds that were played in the newer version meanwhile, and stayed as they are.
            for p in h.profiles() {
                let risks = Box::pin(self.worlds_at_risk(&dir, &p)).await;
                report.warnings.extend(risks.iter().map(|r| format!("the world “{}” {}", r.name, r.risk)));
            }
        }
        Ok(report)
    }

    /// The shared store may not have old versions any more, and the sites may not either.
    fn bring_back_mods(&self, h: &History, tree: &Tree, report: &mut RestoreReport) {
        for (rel, f) in tree.iter().filter(|(_, f)| f.managed) {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            if self.ctx.paths.find_stored(&f.sha1, name).is_none() {
                if let Err(e) = h.place(f, &self.ctx.paths.stored_file(&f.sha1, name)) {
                    report.warnings.push(format!("{name} has to be downloaded again: {e}"));
                }
            }
        }
    }

    async fn sync_all(&self, dir: &Path, h: &History, report: &mut RestoreReport) {
        let done = async {
            let pack = Pack::load(dir)?;
            let (lock, _) = self.ensure_lock(&pack).await?;
            for p in h.profiles().into_iter().filter(|p| pack.effective(p).is_ok()) {
                let s = instance::sync(&self.ctx, &pack, &lock, &p, None, false).await?;
                report.warnings.extend(s.errors);
                report.warnings.extend(s.missing_manual.iter().map(|m| format!("{} has to be downloaded by hand", m.filename)));
            }
            Ok::<_, Error>(())
        };
        if let Err(e) = done.await {
            report.warnings.push(format!("the mods are put in place at the next launch: {e}"));
        }
    }
}

#[cfg(test)]
mod tests;
