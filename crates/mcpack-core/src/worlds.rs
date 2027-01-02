//! What is in the worlds of an instance, and what would vanish from one if it were opened now.
//!
//! Minecraft drops every block, item and entity that no installed mod knows, without a word and for
//! good. So a world is compared with the mods before the game gets to see it: by the list of mods
//! that Forge keeps in `level.dat`, and by looking through the chunks themselves.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::check::{self, ModMeta};
use crate::error::{Error, Result};
use crate::history::History;
use crate::meta::loader::LoaderKind;
use crate::nbt::{self, Tag};
use crate::pack::lock::LockFile;
use crate::pack::Pack;
use crate::{paths, util, Launcher};

/// Names that do not come from a mod.
const OWN: &[&str] = &["minecraft", "forge", "neoforge", "fml", "mcp", "fabric", "fabricloader", "quilt_loader", "c", "common", "brigadier", "realms"];

/// Since 1.16, an entry of a chunk's block array is never split between two numbers.
const PADDED: i64 = 2529;

#[derive(Debug, Clone, Serialize, Default)]
pub struct WorldInfo {
    /// Its folder in `saves/`.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_played: Option<u64>,
    /// The version it was last played in, if the world says so (since 1.9).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minecraft: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_version: Option<i64>,
    /// survival | creative | adventure | spectator
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_mode: Option<&'static str>,
    pub hardcore: bool,
    pub cheats: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Mods it was last played with, if the loader writes them down (Forge and NeoForge do).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mods: Option<usize>,
    /// Those of them that are not installed any more.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_mods: Vec<SavedMod>,
    /// same | older | newer: the version it was last played in, compared with this pack.
    pub version: &'static str,
    /// Why opening it now changes it for good, if it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct SavedMod {
    pub id: String,
    pub version: String,
    /// The world may have something of it.
    #[serde(skip)]
    pub content: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Counted {
    pub id: String,
    pub count: u64,
}

/// What a world has from one mod that is not there.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Loss {
    /// `create` in `create:shaft`.
    pub namespace: String,
    /// The mod, as far as it is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub blocks: Vec<Counted>,
    pub items: Vec<Counted>,
    pub entities: Vec<Counted>,
    pub dimensions: Vec<String>,
    pub total_blocks: u64,
    pub total_items: u64,
    pub total_entities: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct WorldReport {
    pub world: WorldInfo,
    /// safe | upgrade | loses | newer
    pub verdict: &'static str,
    pub message: String,
    pub losses: Vec<Loss>,
    /// Blocks of installed mods that those do not seem to have any more (they were renamed or removed).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub doubtful: Vec<Counted>,
    /// Mods with content in this world.
    pub used: Vec<String>,
    pub chunks: usize,
    /// Chunks that could not be read: damaged, or the game is writing them.
    pub unreadable: usize,
    pub ms: u64,
}

/// A world that is not the same any more once the game has opened it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AtRisk {
    pub id: String,
    pub name: String,
    pub risk: String,
    /// It goes into the history as it is now. Too big a one does not.
    pub kept: bool,
}

impl AtRisk {
    pub fn warning(&self) -> String {
        let done = match self.kept {
            true => "It is put into the history first (history_restore with worlds=true brings it back)",
            false => "Make a copy before you open it (history_save with worlds)",
        };
        format!("the world “{}” {}. {done}", self.name, self.risk)
    }
}

/// What the player was told about already, by profile and world. Asking again at every launch would only
/// teach to click it away.
pub(crate) struct Told {
    file: PathBuf,
    all: BTreeMap<String, String>,
}

impl Told {
    fn file(dir: &Path) -> PathBuf {
        dir.join(".mcpack/worlds-told.json")
    }

    pub fn forget(dir: &Path) {
        let _ = util::remove_if_exists(&Self::file(dir));
    }

    pub fn read(dir: &Path) -> Self {
        let file = Self::file(dir);
        let all = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { file, all }
    }

    pub fn news(&self, profile: &str, risks: &[AtRisk]) -> Vec<AtRisk> {
        risks.iter().filter(|r| self.all.get(&format!("{profile}/{}", r.id)) != Some(&r.risk)).cloned().collect()
    }

    pub fn tell(mut self, profile: &str, risks: &[AtRisk]) {
        let before = self.all.clone();
        let of = format!("{profile}/");
        self.all.retain(|k, _| !k.starts_with(&of));
        self.all.extend(risks.iter().map(|r| (format!("{of}{}", r.id), r.risk.clone())));
        if self.all != before {
            let _ = serde_json::to_vec_pretty(&self.all).map(|b| util::write_atomic(&self.file, &b));
        }
    }
}

// ------------------------------------------------------------------ what the mods have

/// The names a mod file puts its content under.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct JarContent {
    size: u64,
    time: u64,
    ids: Vec<String>,
    spaces: Vec<String>,
    /// The one of them with the most files.
    main: Option<String>,
    /// `create:shaft`, by the files that tell how blocks look. Every block needs one since 1.13.
    blocks: Vec<String>,
}

/// What the mods of an instance know.
#[derive(Debug, Default)]
pub struct Installed {
    /// By file name.
    jars: BTreeMap<String, JarContent>,
    /// Ids of mods that were taken out to see what would happen.
    out: BTreeSet<String>,
}

const CACHE: &str = ".mcpack/content.json";

/// Larger worlds are not copied without being asked.
const MAX_BACKUP: u64 = 2 << 30;

impl Installed {
    /// Look into the mod files. What was found is kept, because old Forge mods take seconds.
    pub fn read(instance: &Path, loader: LoaderKind, minecraft: &str) -> Self {
        let old = check::is_old_forge(loader, minecraft);
        let cache = instance.join(CACHE);
        let known: BTreeMap<String, JarContent> = std::fs::read(&cache).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let files = check::mod_files(instance, loader, minecraft);
        let read = util::in_parallel(&files, |p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            let m = std::fs::metadata(p).ok()?;
            let time = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos() as u64;
            if let Some(k) = known.get(&name).filter(|k| k.size == m.len() && k.time == time) {
                return Some((name, k.clone(), false));
            }
            let mut c = JarContent { size: m.len(), time, ..look_into(p).unwrap_or_default() };
            if let Some(meta) = check::mod_meta(p, &name, loader, old) {
                fn ids(m: &ModMeta, out: &mut Vec<String>) {
                    out.extend([&m.id].into_iter().chain(&m.provides).chain(&m.also).filter(|i| !i.is_empty()).map(|i| i.to_lowercase()));
                    m.nested.iter().for_each(|n| ids(n, out));
                }
                ids(&meta, &mut c.ids);
            }
            c.ids.sort();
            c.ids.dedup();
            Some((name, c, true))
        });
        let fresh = read.iter().flatten().any(|(_, _, new)| *new);
        let jars: BTreeMap<String, JarContent> = read.into_iter().flatten().map(|(n, c, _)| (n, c)).collect();
        if fresh || jars.len() != known.len() {
            let _ = serde_json::to_vec(&jars).map_err(Error::from).and_then(|b| util::write_atomic(&cache, &b));
        }
        Self { jars, out: BTreeSet::new() }
    }

    fn without(mut self, files: &[String]) -> Self {
        let (out, jars): (BTreeMap<_, _>, _) = self.jars.into_iter().partition(|(name, _)| files.contains(name));
        self.out.extend(out.into_values().flat_map(|j| j.ids));
        self.jars = jars;
        self
    }

    /// Is this name taken care of by a mod that is there? Files under it are not enough: many mods bring some
    /// for another one, which do nothing without it. A mod with another id that has most of its own there is, like a
    /// successor of the one that is gone.
    fn owns(&self, ns: &str) -> bool {
        self.jars.values().any(|j| j.main.as_deref() == Some(ns) || j.ids.iter().any(|i| i == ns))
    }

    fn spaces(&self) -> HashSet<&str> {
        self.jars.values().flat_map(|j| j.ids.iter().chain(&j.spaces)).map(String::as_str).chain(OWN.iter().copied()).collect()
    }

    /// Namespaces whose blocks are known one by one, and those blocks.
    fn blocks(&self) -> (HashSet<&str>, HashSet<&str>) {
        let all: HashSet<&str> = self.jars.values().flat_map(|j| &j.blocks).map(String::as_str).collect();
        (all.iter().filter_map(|b| b.split_once(':')).map(|(ns, _)| ns).collect(), all)
    }

    fn has_mod(&self, id: &str) -> bool {
        let id = id.to_lowercase();
        OWN.contains(&id.as_str()) || check::BUILTIN.contains(&id.as_str()) || self.jars.values().any(|j| j.ids.contains(&id))
    }
}

/// Does this mod put blocks or items into a world? Most mods that are only about looks or speed do not.
fn adds_content(jar: &Path) -> bool {
    let Some(zip) = std::fs::File::open(jar).ok().and_then(|f| zip::ZipArchive::new(std::io::BufReader::new(f)).ok()) else { return true };
    let found = zip.file_names().any(|n| {
        let p: Vec<&str> = n.split('/').collect();
        matches!(p.as_slice(), ["assets", ns, "blockstates" | "items", _, ..] | ["assets", ns, "models", "item", _, ..] if *ns != "minecraft") || (n.ends_with(".jar") && n.contains("jars/"))
    });
    found
}

fn look_into(jar: &Path) -> Option<JarContent> {
    let zip = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(jar).ok()?)).ok()?;
    let (mut spaces, mut blocks) = (BTreeMap::new(), BTreeSet::new());
    for name in zip.file_names().filter(|n| !n.ends_with('/')) {
        let mut p = name.split('/');
        if let (Some("assets" | "data"), Some(ns), Some(next)) = (p.next(), p.next(), p.next()) {
            let ns = ns.to_lowercase();
            if let ("blockstates", Some(file), None) = (next, p.next().and_then(|f| f.strip_suffix(".json")), p.next()) {
                blocks.insert(format!("{ns}:{file}"));
            }
            *spaces.entry(ns).or_insert(0) += 1;
        }
    }
    let main = spaces.iter().filter(|(ns, _)| !OWN.contains(&ns.as_str())).max_by_key(|(_, n)| **n).map(|(ns, _)| ns.clone());
    Some(JarContent { main, spaces: spaces.into_keys().collect(), blocks: blocks.into_iter().collect(), ..Default::default() })
}

// ------------------------------------------------------------------ level.dat

/// Forge before 1.13 writes numbers into the chunks; which block each means is in `level.dat`.
#[derive(Default)]
struct Numbers {
    blocks: HashMap<u16, String>,
    items: HashMap<u16, String>,
}

struct Level {
    info: WorldInfo,
    mods: Option<Vec<SavedMod>>,
    numbers: Numbers,
    dimensions: Vec<String>,
}

fn read_level(dir: &Path) -> Result<Level> {
    let dat = dir.join("level.dat");
    let bytes = nbt::read_dat(&dat)?;
    let root = nbt::parse(&bytes).ok_or_else(|| Error::Invalid(format!("{} is damaged", dat.display())))?;
    let data = root.get("Data").unwrap_or(&root);
    let int = |path: &str| data.at(path).and_then(Tag::int);
    let id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let icon = dir.join("icon.png");
    let info = WorldInfo {
        name: data.get("LevelName").and_then(Tag::text).map(|t| t.into_owned()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| id.clone()),
        id,
        last_played: int("LastPlayed").and_then(|t| u64::try_from(t).ok()),
        minecraft: data.at("Version/Name").and_then(Tag::text).map(|t| t.into_owned()),
        data_version: int("DataVersion"),
        game_mode: int("GameType").and_then(|m| ["survival", "creative", "adventure", "spectator"].get(m as usize).copied()),
        hardcore: int("hardcore").or_else(|| int("difficulty_settings/hardcore")) == Some(1),
        cheats: int("allowCommands") == Some(1),
        seed: int("RandomSeed").or_else(|| int("WorldGenSettings/seed")),
        icon: icon.is_file().then(|| icon.display().to_string()),
        ..Default::default()
    };
    let fml = root.get("fml").or_else(|| root.get("FML"));
    let list = fml.and_then(|f| f.get("LoadingModList").or_else(|| f.get("ModList")));
    let word = |t: &Tag, k: &str| t.get(k).and_then(Tag::text).map(|s| s.into_owned()).unwrap_or_default();
    let mods = list.map(|l| l.items().iter().map(|m| SavedMod { id: word(m, "ModId"), version: word(m, "ModVersion"), content: true }).filter(|m| !m.id.is_empty()).collect());
    let mut numbers = Numbers::default();
    let number = |e: &Tag| Some((word(e, "K"), u16::try_from(e.get("V")?.int()?).ok()?));
    for (key, into) in [("minecraft:blocks", &mut numbers.blocks), ("minecraft:items", &mut numbers.items)] {
        let ids = fml.and_then(|f| f.at("Registries")?.get(key)?.get("ids"));
        into.extend(ids.into_iter().flat_map(|l| l.items()).filter_map(number).map(|(k, v)| (v, k)));
    }
    // 1.7: one list for both, told apart by the first character.
    for (k, v) in fml.and_then(|f| f.get("ItemData")).into_iter().flat_map(|l| l.items()).filter_map(number) {
        match k.chars().next() {
            Some('\u{1}') => drop(numbers.blocks.insert(v, k[1..].into())),
            Some('\u{2}') => drop(numbers.items.insert(v, k[1..].into())),
            _ => {}
        }
    }
    let dimensions = data.at("WorldGenSettings/dimensions").map(|d| d.entries().iter().map(|(k, _)| nbt::text(k).into_owned()).collect()).unwrap_or_default();
    Ok(Level { info, mods, numbers, dimensions })
}

// ------------------------------------------------------------------ chunks

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Block,
    Item,
    Entity,
}

#[derive(Default)]
struct Found {
    counts: HashMap<(Kind, String), u64>,
    spaces: HashSet<String>,
    chunks: usize,
    unreadable: usize,
}

impl Found {
    fn add(&mut self, other: Found) {
        other.counts.into_iter().for_each(|(k, n)| *self.counts.entry(k).or_default() += n);
        self.spaces.extend(other.spaces);
        self.chunks += other.chunks;
        self.unreadable += other.unreadable;
    }
}

/// Before 1.11, entities were called `ModId.Name`.
fn namespace(id: &str) -> String {
    id.split_once(':').or_else(|| id.split_once('.')).map_or("minecraft", |(ns, _)| ns).to_lowercase()
}

struct Looker<'a> {
    numbers: &'a Numbers,
    /// Is this one to be counted?
    wanted: &'a (dyn Fn(Kind, &str, &str) -> bool + Sync),
}

impl Looker<'_> {
    fn note(&self, out: &mut Found, kind: Kind, id: &str, n: u64) {
        let ns = namespace(id);
        if (self.wanted)(kind, &ns, id) {
            *out.counts.entry((kind, id.to_string())).or_default() += n;
        }
        if !out.spaces.contains(&ns) {
            out.spaces.insert(ns);
        }
    }

    fn chunk(&self, root: &Tag, out: &mut Found) {
        let level = root.get("Level").unwrap_or(root);
        let version = root.get("DataVersion").and_then(Tag::int).unwrap_or(0);
        for s in level.get("sections").or_else(|| level.get("Sections")).into_iter().flat_map(|l| l.items()) {
            let states = s.get("block_states").unwrap_or(s);
            if let Some(palette) = states.get("palette").or_else(|| states.get("Palette")) {
                let data = states.get("data").or_else(|| states.get("BlockStates"));
                self.palette(palette.items(), data, version >= PADDED, out);
            } else if let (Some(Tag::Bytes(blocks)), false) = (s.get("Blocks"), self.numbers.blocks.is_empty()) {
                self.numbered(blocks, s.get("Add"), out);
            }
        }
        for key in ["block_entities", "TileEntities"] {
            level.get(key).into_iter().flat_map(|l| l.items()).for_each(|t| self.items(t, out));
        }
        for e in level.get("Entities").into_iter().flat_map(|l| l.items()) {
            self.entity(e, out);
        }
    }

    fn palette(&self, palette: &[Tag], data: Option<&Tag>, padded: bool, out: &mut Found) {
        let names: Vec<_> = palette.iter().map(|p| p.get("Name").and_then(Tag::text).unwrap_or_default()).collect();
        let wanted: Vec<bool> = names.iter().map(|n| (self.wanted)(Kind::Block, &namespace(n), n)).collect();
        for n in &names {
            let ns = namespace(n);
            if !out.spaces.contains(&ns) {
                out.spaces.insert(ns);
            }
        }
        if !wanted.contains(&true) {
            return;
        }
        let mut counts = vec![0u64; names.len()];
        match data {
            Some(Tag::Longs(raw)) if names.len() > 1 => {
                let longs: Vec<u64> = raw.chunks_exact(8).map(|b| u64::from_be_bytes(b.try_into().expect("eight bytes"))).collect();
                let bits = (usize::BITS - (names.len() - 1).leading_zeros()).max(4) as usize;
                let mask = (1u64 << bits) - 1;
                for i in 0..4096 {
                    let v = if padded {
                        let per = 64 / bits;
                        longs.get(i / per).map(|l| l >> (i % per * bits) & mask)
                    } else {
                        let (at, shift) = (i * bits / 64, i * bits % 64);
                        let low = longs.get(at).map(|l| l >> shift);
                        let high = if shift + bits > 64 { longs.get(at + 1).map_or(0, |l| l << (64 - shift)) } else { 0 };
                        low.map(|l| (l | high) & mask)
                    };
                    if let Some(c) = v.and_then(|v| counts.get_mut(v as usize)) {
                        *c += 1;
                    }
                }
            }
            // One kind of block fills the whole section.
            _ => counts[0] = 4096,
        }
        for (i, n) in names.iter().enumerate().filter(|(i, _)| wanted[*i] && counts[*i] > 0) {
            *out.counts.entry((Kind::Block, n.to_string())).or_default() += counts[i];
        }
    }

    fn numbered(&self, blocks: &[u8], add: Option<&Tag>, out: &mut Found) {
        let add = match add {
            Some(Tag::Bytes(a)) => a,
            _ => &[][..],
        };
        let mut counts = vec![0u32; 4096];
        for (i, b) in blocks.iter().enumerate() {
            let high = add.get(i / 2).map_or(0, |a| (a >> (i % 2 * 4) & 0xF) as usize);
            counts[high << 8 | *b as usize] += 1;
        }
        for (id, n) in counts.iter().enumerate().filter(|(_, n)| **n > 0) {
            if let Some(name) = self.numbers.blocks.get(&(id as u16)) {
                self.note(out, Kind::Block, name, *n as u64);
            }
        }
    }

    fn entity(&self, e: &Tag, out: &mut Found) {
        if let Some(id) = e.get("id").and_then(Tag::text) {
            self.note(out, Kind::Entity, &id, 1);
        }
        for rider in e.get("Passengers").into_iter().flat_map(|l| l.items()) {
            self.entity(rider, out);
        }
        self.items(e, out);
    }

    /// Item stacks, however deep inside of chests, bags and machines they are.
    fn items(&self, t: &Tag, out: &mut Found) {
        match t {
            Tag::Compound(c) => {
                if let Some(n) = t.get("Count").or_else(|| t.get("count")).and_then(Tag::int) {
                    match t.get("id") {
                        Some(Tag::Str(id)) => self.note(out, Kind::Item, &nbt::text(id), n.max(1) as u64),
                        Some(Tag::Short(id)) => {
                            if let Some(name) = self.numbers.items.get(&(*id as u16)) {
                                self.note(out, Kind::Item, name, n.max(1) as u64);
                            }
                        }
                        _ => {}
                    }
                }
                c.iter().filter(|(k, _)| *k != b"Passengers").for_each(|(_, v)| self.items(v, out));
            }
            Tag::List(v) if matches!(v.first(), Some(Tag::Compound(_) | Tag::List(_))) => v.iter().for_each(|x| self.items(x, out)),
            _ => {}
        }
    }
}

/// The dimension of a region file, by the folders above it.
fn dimension(rel: &str) -> String {
    let mut parts: Vec<&str> = rel.split('/').collect();
    parts.truncate(parts.len().saturating_sub(2));
    match parts.iter().position(|p| *p == "dimensions") {
        Some(i) if parts.len() > i + 2 => format!("{}:{}", parts[i + 1], parts[i + 2..].join("/")),
        _ => match parts.last() {
            None => "minecraft:overworld".into(),
            Some(&"DIM-1") => "minecraft:the_nether".into(),
            Some(&"DIM1") => "minecraft:the_end".into(),
            Some(d) => d.to_string(),
        },
    }
}

// ------------------------------------------------------------------ versions

/// The number that a version of Minecraft writes into its worlds.
pub(crate) fn data_version(versions: &Path, mc: &str) -> Option<i64> {
    let jar = versions.join(mc).join(format!("{mc}.jar"));
    let from_jar = || {
        let mut zip = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(jar).ok()?)).ok()?;
        let version: serde_json::Value = serde_json::from_reader(zip.by_name("version.json").ok()?).ok()?;
        version["world_version"].as_i64()
    };
    // Jars tell it since 1.14; earlier versions do not change any more.
    const OLD: &[(&str, i64)] = &[
        ("1.9", 169), ("1.9.1", 175), ("1.9.2", 176), ("1.9.3", 183), ("1.9.4", 184), ("1.10", 510), ("1.10.1", 511), ("1.10.2", 512),
        ("1.11", 819), ("1.11.1", 921), ("1.11.2", 922), ("1.12", 1139), ("1.12.1", 1241), ("1.12.2", 1343),
        ("1.13", 1519), ("1.13.1", 1628), ("1.13.2", 1631),
    ];
    OLD.iter().find(|(v, _)| *v == mc).map(|(_, n)| *n).or_else(from_jar)
}

fn compare(info: &WorldInfo, pack: Option<i64>, mc: &str) -> &'static str {
    match (info.data_version, pack) {
        (Some(w), Some(p)) if w > p => "newer",
        (Some(w), Some(p)) if w < p => "older",
        (Some(_), Some(_)) => "same",
        // Before 1.9, worlds do not tell their version.
        (None, _) if crate::meta::mc_at_least(mc, "1.9") => "older",
        (Some(_), None) if !crate::meta::mc_at_least(mc, "1.9") => "newer",
        _ => "same",
    }
}

// ------------------------------------------------------------------ the check

/// Everything that is the same for all worlds of an instance.
pub struct Context {
    pub instance: PathBuf,
    pub minecraft: String,
    pub loader: LoaderKind,
    pub data_version: Option<i64>,
    pub installed: Installed,
}

fn folder_size(dir: &Path) -> u64 {
    let files = util::walk_files(dir).unwrap_or_default();
    files.iter().filter_map(|f| std::fs::metadata(dir.join(f)).ok()).map(|m| m.len()).sum()
}

fn lost_mods(level: &Level, installed: &Installed) -> Vec<SavedMod> {
    let mut lost: Vec<SavedMod> = level.mods.iter().flatten().filter(|m| !installed.has_mod(&m.id)).cloned().collect();
    lost.sort();
    lost.dedup();
    lost
}

fn describe(cx: &Context, level: &mut Level, size: bool) {
    level.info.mods = level.mods.as_ref().map(Vec::len);
    level.info.missing_mods = lost_mods(level, &cx.installed);
    // Up to 1.12 the world lists the names of all blocks and items there were when it was saved.
    let names = || level.numbers.blocks.values().chain(level.numbers.items.values());
    if names().next().is_some() {
        let spaces: HashSet<String> = names().filter_map(|n| n.split_once(':')).map(|(ns, _)| ns.to_lowercase()).collect();
        level.info.missing_mods.iter_mut().for_each(|m| m.content = spaces.contains(&m.id.to_lowercase()));
    }
    level.info.version = compare(&level.info, cx.data_version, &cx.minecraft);
    if size {
        level.info.size = folder_size(&cx.instance.join("saves").join(&level.info.id));
    }
}

/// All worlds, the one played last first.
pub fn list(cx: &Context) -> Vec<WorldInfo> {
    let ids = crate::instance::list_worlds(&cx.instance);
    let mut all = util::in_parallel(&ids, |id| {
        let dir = cx.instance.join("saves").join(id);
        match read_level(&dir) {
            Ok(mut l) => {
                describe(cx, &mut l, true);
                l.info
            }
            Err(e) => WorldInfo { id: id.clone(), name: id.clone(), version: "same", error: Some(e.to_string()), ..Default::default() },
        }
    });
    all.sort_by_key(|w| std::cmp::Reverse(w.last_played));
    all
}

/// Look through a world. `simulated`: some mods were only taken out of `cx.installed` to see what would happen.
pub fn inspect(cx: &Context, id: &str, simulated: bool, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<WorldReport> {
    let started = Instant::now();
    let dir = cx.instance.join("saves").join(id);
    let mut level = read_level(&dir)?;
    describe(cx, &mut level, true);
    let lost = &level.info.missing_mods;
    let spaces = cx.installed.spaces();
    // Forge says which mods there were. When all of them still are, a name nobody knows means nothing:
    // some mods put things under names of their own.
    let trust = simulated || level.mods.is_none() || !lost.is_empty();
    let lost: HashSet<String> = lost.iter().map(|m| m.id.to_lowercase()).chain(cx.installed.out.iter().cloned()).filter(|id| !cx.installed.owns(id)).collect();
    let gone = |ns: &str| trust && (!spaces.contains(ns) || lost.contains(ns));
    let (known, blocks) = cx.installed.blocks();
    let modern = level.info.data_version.is_some_and(|v| v >= 1519);
    let doubtful = |kind: Kind, ns: &str, id: &str| modern && kind == Kind::Block && ns != "minecraft" && known.contains(ns) && !blocks.contains(id);
    let wanted = |kind: Kind, ns: &str, id: &str| gone(ns) || doubtful(kind, ns, id);
    let looker = Looker { numbers: &level.numbers, wanted: &wanted };

    let files = util::walk_files(&dir)?;
    let in_folder = |f: &str, names: &[&str]| f.rsplit('/').nth(1).is_some_and(|d| names.contains(&d));
    let regions: Vec<&String> = files.iter().filter(|f| f.ends_with(".mca") && in_folder(f, &["region", "entities"])).collect();
    let players: Vec<&String> = files.iter().filter(|f| f.ends_with(".dat") && (in_folder(f, &["playerdata"]) || f.starts_with("players/data/"))).collect();
    let done = AtomicUsize::new(0);
    let mut found = Found::default();
    for part in util::in_parallel(&regions, |f| {
        let mut out = Found::default();
        match nbt::each_chunk(&dir.join(f), |c| looker.chunk(c, &mut out)) {
            Ok((all, bad)) if f.rsplit('/').nth(1) == Some("region") => (out.chunks, out.unreadable) = (all, bad),
            Ok((_, bad)) => out.unreadable = bad,
            Err(_) => out.unreadable = 1,
        }
        progress(done.fetch_add(1, Ordering::Relaxed) + 1, regions.len());
        out
    }) {
        found.add(part);
    }
    for f in players.iter().map(|f| f.as_str()).chain(["level.dat"]) {
        if let Ok(b) = nbt::read_dat(&dir.join(f)) {
            nbt::parse(&b).iter().for_each(|t| looker.items(t, &mut found));
        }
    }

    let mut losses: BTreeMap<String, Loss> = BTreeMap::new();
    let mut unsure = Vec::new();
    for ((kind, id), count) in std::mem::take(&mut found.counts) {
        let ns = namespace(&id);
        if !gone(&ns) {
            unsure.push(Counted { id, count });
            continue;
        }
        let l = losses.entry(ns).or_default();
        let (list, total) = match kind {
            Kind::Block => (&mut l.blocks, &mut l.total_blocks),
            Kind::Item => (&mut l.items, &mut l.total_items),
            Kind::Entity => (&mut l.entities, &mut l.total_entities),
        };
        *total += count;
        list.push(Counted { id, count });
    }
    let visited: BTreeSet<String> = regions.iter().map(|f| dimension(f)).filter(|d| d.contains(':')).chain(level.dimensions.iter().cloned()).collect();
    for d in visited.into_iter().filter(|d| gone(&namespace(d))) {
        losses.entry(namespace(&d)).or_default().dimensions.push(d);
    }
    let most = |v: &mut Vec<Counted>| v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.id.cmp(&b.id)));
    let mut losses: Vec<Loss> = losses
        .into_iter()
        .map(|(ns, mut l)| {
            [&mut l.blocks, &mut l.items, &mut l.entities].into_iter().for_each(most);
            let was = level.mods.iter().flatten().find(|m| m.id.eq_ignore_ascii_case(&ns));
            Loss { name: was.map(|m| m.id.clone()), version: was.map(|m| m.version.clone()).filter(|v| !v.is_empty()), namespace: ns, ..l }
        })
        .collect();
    losses.sort_by_key(|l| std::cmp::Reverse((l.dimensions.len(), l.total_blocks, l.total_entities + l.total_items)));
    most(&mut unsure);
    let mut used: Vec<String> = found.spaces.into_iter().filter(|s| s != "minecraft" && !s.is_empty()).collect();
    used.sort();
    let (verdict, message) = verdict(&level.info, &cx.minecraft, &losses);
    Ok(WorldReport {
        world: level.info,
        verdict,
        message,
        losses,
        doubtful: unsure,
        used,
        chunks: found.chunks,
        unreadable: found.unreadable,
        ms: started.elapsed().as_millis() as u64,
    })
}

fn verdict(w: &WorldInfo, mc: &str, losses: &[Loss]) -> (&'static str, String) {
    let was = w.minecraft.as_deref().unwrap_or("another version of Minecraft");
    if w.version == "newer" {
        return ("newer", format!("“{}” was last played in {was}. Minecraft {mc} cannot read it: opening it would damage the world or fail", w.name));
    }
    if !losses.is_empty() {
        let sum = |f: fn(&Loss) -> u64| losses.iter().map(f).sum::<u64>();
        let mut parts = Vec::new();
        for (n, one, many) in [
            (sum(|l| l.total_blocks), "block", "blocks"),
            (sum(|l| l.total_items), "item", "items"),
            (sum(|l| l.total_entities), "creature or object", "creatures and objects"),
            (sum(|l| l.dimensions.len() as u64), "dimension", "dimensions"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        }
        let of: Vec<&str> = losses.iter().take(4).map(|l| l.name.as_deref().unwrap_or(&l.namespace)).collect();
        let more = if losses.len() > 4 { format!(" and {} more mods", losses.len() - 4) } else { String::new() };
        return ("loses", format!("“{}” would lose {} of {}{more} for good if it were opened now", w.name, parts.join(", "), of.join(", ")));
    }
    if w.version == "older" {
        return ("upgrade", format!("“{}” is from {was}. Minecraft {mc} converts it when it is opened, and it cannot go back after that", w.name));
    }
    ("safe", format!("everything in “{}” is known to the installed mods", w.name))
}

// ------------------------------------------------------------------ on the launcher

impl Launcher {
    /// The mods are those of the instance as it is now; the next sync may still change them.
    pub(crate) fn world_context(&self, dir: &Path, profile: &str) -> Result<Context> {
        let pack = Pack::load(dir)?;
        let eff = pack.effective(profile)?;
        let instance = paths::instance_dir(dir, profile);
        let loader = pack.file.pack.loader.kind;
        Ok(Context {
            data_version: data_version(&self.ctx.paths.versions(), &eff.minecraft),
            installed: Installed::read(&instance, loader, &eff.minecraft),
            minecraft: eff.minecraft,
            loader,
            instance,
        })
    }

    /// The worlds of a profile.
    pub async fn worlds(&self, dir: &Path, profile: &str) -> Result<Vec<WorldInfo>> {
        let (this, dir, profile) = (self.clone(), Self::norm(dir), profile.to_string());
        blocking(move || {
            let cx = this.world_context(&dir, &profile)?;
            let mut all = list(&cx);
            risks(&cx, &dir, &profile, &mut all);
            Ok(all)
        })
        .await
    }

    /// Before the game starts: the worlds that would be changed for good if they were opened now.
    pub(crate) async fn worlds_at_risk(&self, dir: &Path, profile: &str) -> Vec<AtRisk> {
        if crate::instance::list_worlds(&paths::instance_dir(dir, profile)).is_empty() {
            return vec![];
        }
        let mut all = match self.worlds(dir, profile).await {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!("cannot look at the worlds: {e}");
                return vec![];
            }
        };
        all.sort_by_key(|w| std::cmp::Reverse(w.last_played));
        let mut size = if self.ctx.cfg().history_limit > 0 { 0 } else { MAX_BACKUP + 1 };
        let mut of = |w: WorldInfo| {
            let kept = size + w.size <= MAX_BACKUP;
            size += if kept { w.size } else { 0 };
            Some(AtRisk { risk: w.risk?, id: w.id, name: w.name, kept })
        };
        all.into_iter().filter(|w| w.risk.is_some()).filter_map(&mut of).collect()
    }

    /// What one world (or each of them) would lose if it were opened now, or after taking out the mods in `without`.
    pub async fn world_check(&self, dir: &Path, profile: &str, world: Option<&str>, without: &[String]) -> Result<Vec<WorldReport>> {
        let dir = Self::norm(dir);
        let mut files = Vec::new();
        if !without.is_empty() {
            let lock = LockFile::load(&dir)?.unwrap_or_default();
            for id in without {
                let keys: Vec<&String> = lock.entries.iter().filter(|e| e.matches_ident(id)).map(|e| &e.key).collect();
                if keys.is_empty() {
                    return Err(Error::NotFound(format!("'{id}' in this pack")));
                }
                files.extend(lock.entries.iter().filter(|e| keys.contains(&&e.key)).map(|e| e.filename.clone()));
            }
        }
        let (this, profile, world) = (self.clone(), profile.to_string(), world.map(str::to_string));
        blocking(move || {
            let mut cx = this.world_context(&dir, &profile)?;
            let all = crate::instance::list_worlds(&cx.instance);
            let ids = match &world {
                Some(w) if all.contains(w) => vec![w.clone()],
                Some(w) => return Err(Error::NotFound(format!("world '{w}' in this profile (it has: {})", if all.is_empty() { "none".into() } else { all.join(", ") }))),
                None => all,
            };
            cx.installed = cx.installed.without(&files);
            let pack = dir.display().to_string();
            ids.iter()
                .map(|id| {
                    inspect(&cx, id, !files.is_empty(), &|done, total| {
                        this.ctx.events.progress_profile(Some(&pack), Some(&profile), None, "worlds", Some(done as f64 / total.max(1) as f64), format!("{id}: {done}/{total}"));
                    })
                })
                .collect()
        })
        .await
    }
}

/// Say which worlds are not the same any more once they are opened.
fn risks(cx: &Context, dir: &Path, profile: &str, all: &mut [WorldInfo]) {
    // Fabric does not write its mods into worlds, but the history knows what the last game had.
    let h = History::open(dir);
    let last = h.list().into_iter().find(|s| s.played.as_ref().is_some_and(|p| p.profile == profile));
    let at = format!("run/{profile}/mods/");
    let mut gone: Vec<(String, bool)> = Vec::new();
    for (path, f) in last.as_ref().and_then(|s| h.tree(s).ok()).into_iter().flatten() {
        let Some(name) = path.strip_prefix(&at).filter(|n| n.ends_with(".jar") && !cx.installed.jars.contains_key(*n)) else { continue };
        let jar = h.object(&f.sha1);
        let Some(meta) = check::mod_meta(&jar, name, cx.loader, check::is_old_forge(cx.loader, &cx.minecraft)) else { continue };
        if !meta.id.is_empty() && !cx.installed.has_mod(&meta.id) {
            gone.push((meta.id, adds_content(&jar)));
        }
    }
    let harmless = |id: &str| gone.iter().any(|(i, content)| i.eq_ignore_ascii_case(id) && !content);
    for w in all.iter_mut().filter(|w| w.error.is_none()) {
        let mut names: Vec<&str> = w.missing_mods.iter().filter(|m| m.content && !harmless(&m.id)).map(|m| m.id.as_str()).collect();
        // Worlds without a list of mods, as far as they were played with that state.
        let played = last.as_ref().and_then(|s| s.played.as_ref()).is_some_and(|p| w.last_played.is_some_and(|t| t >= p.at_ms));
        if w.mods.is_none() && played {
            names.extend(gone.iter().filter(|(_, content)| *content).map(|(id, _)| id.as_str()));
        }
        let was = w.minecraft.as_deref().unwrap_or("another version");
        w.risk = match (w.version, names.as_slice()) {
            ("newer", _) => Some(format!("is from Minecraft {was}, which is newer than {}: opening it can destroy it", cx.minecraft)),
            (_, [_, ..]) => {
                let more = if names.len() > 4 { format!(" and {} more", names.len() - 4) } else { String::new() };
                Some(format!("was played with mods that are not installed any more ({}{more}): what they added to it vanishes when it is opened", names.iter().take(4).copied().collect::<Vec<_>>().join(", ")))
            }
            ("older", _) => Some(format!("is from Minecraft {was} and is converted to {} when it is opened: it cannot go back after that", cx.minecraft)),
            _ => None,
        };
    }
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::testing::{region, s, Out};
    use std::io::Write;

    fn jar(dir: &Path, name: &str, files: &[(&str, &str)]) {
        let p = dir.join("mods").join(name);
        util::ensure_parent(&p).unwrap();
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (n, t) in files {
            z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(t.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    fn cx(dir: &Path, loader: LoaderKind, mc: &str, data_version: i64) -> Context {
        Context { instance: dir.into(), minecraft: mc.into(), loader, data_version: Some(data_version), installed: Installed::read(dir, loader, mc) }
    }

    fn put(dir: &Path, rel: &str, bytes: Vec<u8>) {
        util::write_atomic(&dir.join("saves/w").join(rel), &bytes).unwrap();
    }

    fn level(version: i32, more: Vec<(&'static str, Out)>) -> Vec<u8> {
        let data = Out::Map(vec![("LevelName", s("My World")), ("DataVersion", Out::Int(version)), ("LastPlayed", Out::Long(5)), ("GameType", Out::Int(1))]);
        Out::Map(std::iter::once(("Data", data)).chain(more).collect()).gz()
    }

    fn stack(id: &str, n: i32) -> Out {
        Out::Map(vec![("id", s(id)), ("count", Out::Int(n))])
    }

    /// 4096 entries of 4 bits each: `n` times 1, the rest 0.
    fn packed(n: usize) -> Out {
        Out::Longs((0..256).map(|l| (0..16).fold(0i64, |v, i| if l * 16 + i < n { v | 1 << (i * 4) } else { v })).collect())
    }

    #[test]
    fn a_risk_is_told_once() {
        let t = tempfile::tempdir().unwrap();
        let risk = |id: &str, risk: &str| AtRisk { id: id.into(), name: id.into(), risk: risk.into(), kept: true };
        let two = [risk("a", "loses create"), risk("b", "is newer")];
        assert_eq!(Told::read(t.path()).news("default", &two).len(), 2);
        Told::read(t.path()).tell("default", &two);
        assert!(Told::read(t.path()).news("default", &two).is_empty());
        // Something else about the same world, and the same in another profile.
        assert_eq!(Told::read(t.path()).news("default", &[risk("a", "loses create, botania"), two[1].clone()]).len(), 1);
        assert_eq!(Told::read(t.path()).news("test", &two).len(), 2);
        // It was all right again in between.
        Told::read(t.path()).tell("default", &[]);
        assert_eq!(Told::read(t.path()).news("default", &two).len(), 2);
    }

    #[test]
    fn a_world_of_today_without_one_of_its_mods() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        jar(d, "a.jar", &[("fabric.mod.json", r#"{"id":"alpha","version":"1"}"#), ("assets/alpha/blockstates/stone.json", "{}")]);
        let shelf = |id: &str| Out::Map(vec![("Name", s(id))]);
        let chunk = Out::Map(vec![
            ("DataVersion", Out::Int(3955)),
            (
                "sections",
                Out::List(vec![
                    Out::Map(vec![("block_states", Out::Map(vec![("palette", Out::List(vec![shelf("minecraft:air"), shelf("create:shaft")])), ("data", packed(37))]))]),
                    Out::Map(vec![("block_states", Out::Map(vec![("palette", Out::List(vec![shelf("alpha:old_stone")]))]))]),
                ]),
            ),
            (
                "block_entities",
                Out::List(vec![Out::Map(vec![("id", s("minecraft:chest")), ("Items", Out::List(vec![stack("create:wrench", 2), stack("minecraft:dirt", 64)]))])]),
            ),
        ]);
        put(d, "region/r.0.0.mca", region(&[chunk]));
        put(d, "entities/r.0.0.mca", region(&[Out::Map(vec![("Entities", Out::List(vec![Out::Map(vec![("id", s("create:contraption"))])]))])]));
        put(d, "dimensions/aether/the_sky/region/r.0.0.mca", region(&[]));
        put(d, "level.dat", level(3955, vec![]));
        let cx = cx(d, LoaderKind::Fabric, "1.21.1", 3955);
        let r = inspect(&cx, "w", false, &|_, _| ()).unwrap();
        assert_eq!((r.verdict, r.chunks, r.unreadable), ("loses", 1, 0), "{}", r.message);
        assert_eq!(r.losses.iter().map(|l| l.namespace.as_str()).collect::<Vec<_>>(), ["aether", "create"]);
        let c = &r.losses[1];
        assert_eq!((c.total_blocks, c.total_items, c.total_entities), (37, 2, 1));
        assert_eq!(c.blocks, [Counted { id: "create:shaft".into(), count: 37 }]);
        assert_eq!(r.losses[0].dimensions, ["aether:the_sky"]);
        assert_eq!(r.doubtful, [Counted { id: "alpha:old_stone".into(), count: 4096 }]);
        assert!(r.message.contains("37 blocks, 2 items, 1 creature or object, 1 dimension of aether, create"), "{}", r.message);

        // With the mods there, nothing is wrong any more.
        jar(d, "b.jar", &[("fabric.mod.json", r#"{"id":"create","version":"6","provides":["aether"]}"#)]);
        let cx = super::tests::cx(d, LoaderKind::Fabric, "1.21.1", 3955);
        assert_eq!(inspect(&cx, "w", false, &|_, _| ()).unwrap().verdict, "safe");
        // Until one thinks about taking the mod out.
        let cx = Context { installed: cx.installed.without(&["b.jar".into()]), ..cx };
        assert_eq!(inspect(&cx, "w", true, &|_, _| ()).unwrap().verdict, "loses");
        // What another mod brings for it does not replace it.
        jar(d, "c.jar", &[("fabric.mod.json", r#"{"id":"compat","version":"1"}"#), ("assets/compat/a.json", ""), ("assets/compat/b.json", ""), ("assets/create/blockstates/shaft.json", "{}")]);
        let cx = super::tests::cx(d, LoaderKind::Fabric, "1.21.1", 3955);
        let cx = Context { installed: cx.installed.without(&["b.jar".into()]), ..cx };
        let r = inspect(&cx, "w", true, &|_, _| ()).unwrap();
        assert_eq!(r.losses.iter().find(|l| l.namespace == "create").unwrap().total_blocks, 37);
    }

    #[test]
    fn a_world_of_old_forge() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        jar(d, "a.jar", &[("mcmod.info", r#"[{"modid":"Alpha","version":"1"}]"#)]);
        let entry = |k: &str, v: i32| Out::Map(vec![("K", s(k)), ("V", Out::Int(v))]);
        let was = |id: &str, v: &str| Out::Map(vec![("ModId", s(id)), ("ModVersion", s(v))]);
        let ids = |v: Vec<Out>| Out::Map(vec![("ids", Out::List(v))]);
        let fml = |mods: Vec<Out>| {
            let registries = Out::Map(vec![
                ("minecraft:blocks", ids(vec![entry("minecraft:stone", 1), entry("beta:ore", 300), entry("oddname:thing", 301)])),
                ("minecraft:items", ids(vec![entry("beta:gem", 5000)])),
            ]);
            vec![("FML", Out::Map(vec![("ModList", Out::List(mods)), ("Registries", registries)]))]
        };
        // 300 = 1 << 8 | 44
        let (mut blocks, mut add) = (vec![1u8; 4096], vec![0u8; 2048]);
        for i in 0..5 {
            blocks[i] = 44;
            add[i / 2] |= 1 << (i % 2 * 4);
        }
        (blocks[9], add[4]) = (45, add[4] | 0x10);
        let chest = Out::Map(vec![("id", s("Chest")), ("Items", Out::List(vec![Out::Map(vec![("id", Out::Short(5000)), ("Count", Out::Byte(3))])]))]);
        let section = Out::Map(vec![("Blocks", Out::Bytes(blocks)), ("Add", Out::Bytes(add))]);
        let chunk = Out::Map(vec![("Level", Out::Map(vec![("Sections", Out::List(vec![section])), ("TileEntities", Out::List(vec![chest]))]))]);
        put(d, "region/r.0.0.mca", region(&[chunk]));
        put(d, "level.dat", level(1343, fml(vec![was("alpha", "1"), was("FML", "8"), was("beta", "2.5")])));
        let cx = cx(d, LoaderKind::Forge, "1.12.2", 1343);
        let w = &list(&cx)[0];
        assert_eq!((w.missing_mods.as_slice(), w.mods, w.version), (&[SavedMod { id: "beta".into(), version: "2.5".into(), content: true }][..], Some(3), "same"));
        let r = inspect(&cx, "w", false, &|_, _| ()).unwrap();
        let beta = r.losses.iter().find(|l| l.namespace == "beta").unwrap();
        assert_eq!((beta.total_blocks, beta.total_items, beta.version.as_deref()), (5, 3, Some("2.5")));
        // Files that another mod brings for it change nothing; a successor with all of them does.
        jar(d, "a.jar", &[("mcmod.info", r#"[{"modid":"Alpha","version":"1"}]"#), ("assets/alpha/a.json", ""), ("assets/alpha/b.json", ""), ("assets/beta/blockstates/ore.json", "{}")]);
        let losses = || inspect(&super::tests::cx(d, LoaderKind::Forge, "1.12.2", 1343), "w", false, &|_, _| ()).unwrap().losses.into_iter().map(|l| l.namespace).collect::<Vec<_>>();
        assert_eq!(losses(), ["beta", "oddname"]);
        jar(d, "b.jar", &[("mcmod.info", r#"[{"modid":"BetaReborn","version":"3"}]"#), ("assets/beta/blockstates/ore.json", "{}"), ("assets/beta/lang/en_us.lang", "")]);
        assert_eq!(losses(), ["oddname"]);
        std::fs::remove_file(d.join("mods/b.jar")).unwrap();
        // All mods are there: then names of their own are nothing to worry about.
        put(d, "level.dat", level(1343, fml(vec![was("alpha", "1")])));
        assert_eq!(inspect(&cx, "w", false, &|_, _| ()).unwrap().verdict, "safe");
    }

    #[test]
    fn worlds_of_other_versions() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "level.dat", level(3955, vec![]));
        let verdict = |mc: &str, v: i64| inspect(&cx(d.path(), LoaderKind::Vanilla, mc, v), "w", false, &|_, _| ()).unwrap().verdict;
        assert_eq!((verdict("1.20.1", 3465), verdict("1.21.1", 3955), verdict("1.21.4", 4189)), ("newer", "safe", "upgrade"));
        std::fs::write(d.path().join("saves/w/level.dat"), b"nonsense").unwrap();
        assert!(list(&cx(d.path(), LoaderKind::Vanilla, "1.21.1", 3955))[0].error.is_some());
        assert_eq!(dimension("DIM-1/region/r.0.0.mca"), "minecraft:the_nether");
        assert_eq!(dimension("region/r.0.0.mca"), "minecraft:overworld");
        assert_eq!(dimension("dimensions/a/b/c/region/r.0.0.mca"), "a:b/c");
    }

    /// What the last game had is known from the history, and only mods with content of their own count.
    #[test]
    fn worlds_that_are_about_to_change() {
        let d = tempfile::tempdir().unwrap();
        let (pack, inst) = (d.path().to_path_buf(), d.path().join("run/default"));
        util::write_atomic(&pack.join("pack.toml"), b"[pack]\nname = \"t\"\nminecraft = \"1.21.1\"\nloader = { kind = \"fabric\" }\n").unwrap();
        let meta = |id: &str| format!(r#"{{"id":"{id}","version":"1"}}"#);
        jar(&inst, "shapes.jar", &[("fabric.mod.json", &meta("shapes")), ("assets/shapes/blockstates/cube.json", "{}")]);
        jar(&inst, "fast.jar", &[("fabric.mod.json", &meta("fast")), ("assets/fast/lang/en_us.json", "{}")]);
        put(&inst, "level.dat", level(3955, vec![]));
        let h = History::open(&pack);
        let s = h.commit("launch", true, &[]).unwrap();
        let played = |at_ms: u64| crate::history::Played { at_ms, profile: "default".into(), session: "s".into(), outcome: "ok".into() };
        h.played(&s.id, played(3)).unwrap();
        let risk = |mc: &str, v: i64| {
            let cx = cx(&inst, LoaderKind::Fabric, mc, v);
            let mut all = list(&cx);
            risks(&cx, &pack, "default", &mut all);
            all[0].risk.clone().unwrap_or_default()
        };
        assert_eq!(risk("1.21.1", 3955), "");
        std::fs::remove_file(inst.join("mods/fast.jar")).unwrap();
        assert_eq!(risk("1.21.1", 3955), "");
        std::fs::remove_file(inst.join("mods/shapes.jar")).unwrap();
        assert!(risk("1.21.1", 3955).contains("(shapes)"), "{}", risk("1.21.1", 3955));
        assert!(risk("1.20.1", 3465).contains("can destroy it") && risk("1.21.1", 3955).contains("vanishes"));
        // The world is older than the last game with that state: it may have nothing of the mod, and nobody knows.
        h.played(&s.id, played(9)).unwrap();
        assert_eq!(risk("1.21.1", 3955), "");
        assert!(risk("1.21.4", 4189).contains("cannot go back"));
    }
}
