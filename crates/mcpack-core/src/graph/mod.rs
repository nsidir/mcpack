//! How the mods of a pack relate: who needs whom, whose items end up in whose recipes, which code,
//! config or script mentions another mod — and therefore whether a mod is used by anything at all.
//!
//! Works on any instance (packs of this launcher, other launchers' folders, zips of either) and
//! every loader, Forge 1.7/1.12 included. Edges point from the mod that uses to the mod it uses.

pub mod classfile;
pub mod data;
pub mod doubles;
pub mod export;
pub mod issues;
pub mod scan;
pub mod source;
pub mod text;
pub mod usage;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

use serde::Serialize;

use crate::check::{self, ModMeta};
use crate::diagnose::Problem;
use crate::meta::loader::LoaderKind;
use scan::{JarTiming, Unit};
use source::Source;

/// Relation kinds, strongest first: (id, label, what an edge A → B of this kind means).
pub const RELATIONS: &[(&str, &str, &str)] = &[
    ("requires", "Requires", "A does not load without B"),
    ("optional", "Optional dependency", "A declares that it works with B when present"),
    ("incompatible", "Incompatible", "A declares that it conflicts with B"),
    ("materials", "Uses materials of", "recipes, loot or world generation of A name items or tags of B"),
    ("makes", "Makes items of", "recipes of A produce items of B"),
    ("machines", "Recipes for machines of", "A adds recipes of a type that B defines"),
    ("tags", "Adds to tags of", "A adds entries to tags of B, or B's items to shared tags"),
    ("loads_with", "Loads only with", "files of A only load when B is present"),
    ("code", "Compat code for", "classes of A refer to classes, items or the mod id of B"),
    ("config", "Config references", "config files of A name B or its content"),
    ("script", "Script modifies", "a script or data pack names content of B"),
    ("overrides", "Overrides files of", "A ships its own version of a file of B"),
    ("bundles", "Bundles", "B is packed inside A's jar"),
];

/// Evidence kept per edge; the weight still counts everything.
const MAX_EVIDENCE: usize = 200;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Evidence {
    /// dependency | recipe | tag | data | condition | class | mixin | string | config | script | file
    pub what: String,
    pub text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: &'static str,
    /// How many separate places say so.
    pub weight: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<String>,
    /// `incompatible` only: the installed version is outside the range, so nothing is wrong.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fine: bool,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Counts {
    pub items: usize,
    pub recipes: usize,
    pub tags: usize,
    pub configs: usize,
    pub classes: usize,
    pub mixins: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Node {
    pub id: String,
    pub name: String,
    /// mod | bundled | library | script | datapack | minecraft | missing
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub platform: String,
    pub size: u64,
    /// Mods whose jars carry this one (kind `bundled`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<String>,
    pub counts: Counts,
    /// Mods with the same number belong together.
    pub cluster: usize,
    /// Looks like a library or API rather than something with content of its own.
    pub library: bool,
    /// Old Forge core mod.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub coremod: bool,
    pub configs: Vec<String>,
    #[serde(skip)]
    pub(crate) data: data::DataScan,
    #[serde(skip)]
    pub(crate) aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stage {
    pub name: &'static str,
    pub start_ms: f64,
    pub ms: f64,
}

/// How the scan itself went.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Run {
    pub total_ms: f64,
    pub workers: usize,
    pub stages: Vec<Stage>,
    pub jars: Vec<JarTiming>,
    /// Uncompressed bytes in the jars by file type, largest first.
    pub file_mix: Vec<(String, u64)>,
    pub classes: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub mods: usize,
    pub bundled: usize,
    pub scripts: usize,
    pub recipes: usize,
    pub tags: usize,
    pub items: usize,
    pub configs: usize,
    pub relations: usize,
    pub errors: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SourceInfo {
    /// pack | folder | archive
    pub kind: String,
    pub path: String,
    pub name: String,
    pub minecraft: Option<String>,
    pub loader: Option<LoaderKind>,
    /// Mods the archive only lists for download, so they could not be read.
    #[serde(skip_serializing_if = "is_zero")]
    pub not_included: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Graph {
    pub source: SourceInfo,
    pub summary: Summary,
    pub issues: Vec<Problem>,
    pub insights: Vec<Problem>,
    /// What more than one mod brings.
    pub doubles: Vec<doubles::Double>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub run: Run,
    #[serde(skip)]
    pub fingerprint: String,
    /// Package (`com/foo/bar`) → node id, to say whose code a class is.
    #[serde(skip)]
    pub packages: HashMap<String, String>,
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Find a mod by id, alias, file name or display name.
    pub fn find(&self, what: &str) -> Option<&Node> {
        let w = what.trim();
        let plain = squash(w);
        self.node(w)
            .or_else(|| self.nodes.iter().find(|n| n.id.eq_ignore_ascii_case(w) || n.aliases.iter().any(|a| a.eq_ignore_ascii_case(w))))
            .or_else(|| self.nodes.iter().find(|n| n.file.eq_ignore_ascii_case(w) || n.name.eq_ignore_ascii_case(w)))
            .or_else(|| self.nodes.iter().find(|n| squash(&n.id) == plain || squash(&n.name) == plain))
    }

    /// Edges cut down to `n` pieces of evidence each (a full graph can hold tens of thousands).
    pub fn trimmed(&self, n: usize) -> Graph {
        let mut g = self.clone();
        for e in &mut g.edges {
            e.evidence.truncate(n);
        }
        g
    }

    /// A bundled mod counts as part of the one mod that carries it.
    pub fn owner<'a>(&'a self, id: &'a str) -> &'a str {
        let mut id = id;
        for _ in 0..4 {
            match self.node(id) {
                Some(n) if n.kind == "bundled" && n.parents.len() == 1 => id = &n.parents[0],
                _ => break,
            }
        }
        id
    }
}

/// Lower-case letters and digits only, for comparing names written differently.
pub(crate) fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// Namespaces that belong to loaders or conventions, not to a mod.
fn shared_namespace(ns: &str) -> bool {
    matches!(ns, "c" | "forge" | "neoforge" | "fabric" | "common" | "ore" | "oredict" | "fml" | "java" | "quilt" | "minecraftforge" | "fluid" | "item" | "block" | "tag")
}

struct Builder {
    nodes: Vec<Node>,
    /// id, alias or namespace (lower-case) → node.
    ids: HashMap<String, usize>,
    edges: BTreeMap<(usize, usize, usize), Edge>,
}

fn relation(kind: &str) -> usize {
    RELATIONS.iter().position(|r| r.0 == kind).expect("known relation")
}

impl Builder {
    #[allow(clippy::too_many_arguments)]
    fn link(&mut self, from: usize, to: usize, kind: &'static str, weight: u32, what: &str, text: impl Into<String>, file: &str) {
        if from == to {
            return;
        }
        let e = self.edges.entry((from, to, relation(kind))).or_insert_with(|| Edge {
            from: self.nodes[from].id.clone(),
            to: self.nodes[to].id.clone(),
            kind,
            weight: 0,
            versions: None,
            fine: false,
            evidence: vec![],
        });
        e.weight += weight;
        if e.evidence.len() < MAX_EVIDENCE {
            let ev = Evidence { what: what.into(), text: text.into(), file: file.into() };
            if !e.evidence.contains(&ev) {
                e.evidence.push(ev);
            }
        }
    }

    fn id(&self, name: &str) -> Option<usize> {
        self.ids.get(&name.to_ascii_lowercase()).copied()
    }

    /// Does `from` carry `to` inside its jar?
    fn carries(&self, from: usize, to: usize) -> bool {
        self.nodes[to].parents.contains(&self.nodes[from].id)
    }
}

fn is_builtin(id: &str) -> bool {
    check::BUILTIN.iter().any(|b| b.eq_ignore_ascii_case(id)) || matches!(id, "fabric-language-java" | "mixin" | "mixinextras" | "FML" | "mcp" | "forgelin-java")
}

/// `foo-bar-1.2.3+mc1.21.jar` → `foo-bar`.
fn stem(file: &str) -> String {
    let base = file.rsplit('/').next().unwrap_or(file).trim_end_matches(".jar").trim_end_matches(".litemod");
    let mut out = Vec::new();
    for p in base.split(['-', '_', ' ']) {
        let v = p.trim_start_matches(['v', 'V', '[', '(']);
        if !out.is_empty() && v.starts_with(|c: char| c.is_ascii_digit()) {
            break;
        }
        out.push(p);
    }
    out.join("-")
}

fn looks_like_library(id: &str, name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let i = id.to_ascii_lowercase();
    i.ends_with("lib") || i.ends_with("api") || i.ends_with("core") || i.contains("library") || i.starts_with("lib")
        || n.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| matches!(w, "lib" | "library" | "libraries" | "api" | "framework" | "core"))
        || n.ends_with("lib")
        || n.ends_with("api")
}

/// Text config formats worth reading.
fn is_text_config(rel: &str) -> bool {
    matches!(scan::extension(rel).as_str(), "json" | "json5" | "jsonc" | "toml" | "cfg" | "conf" | "txt" | "properties" | "yml" | "yaml" | "snbt" | "ini" | "xml" | "hjson")
}

fn is_script(rel: &str) -> bool {
    (rel.starts_with("kubejs/") || rel.starts_with("scripts/") || rel.starts_with("groovy/"))
        && matches!(scan::extension(rel).as_str(), "js" | "ts" | "zs" | "groovy")
}

/// The data pack a file belongs to and its path inside it (`data/…` or `assets/…`).
fn in_datapack(rel: &str) -> Option<(String, String)> {
    let lower = rel.to_ascii_lowercase();
    let loose = ["kubejs/", "resources/", "config/openloader/", "openloader/", "global_packs/", "datapacks/", "config/paxi/", "saves/"];
    if !loose.iter().any(|p| lower.starts_with(p)) {
        return None;
    }
    let at = ["/data/", "/assets/"].iter().filter_map(|m| lower.find(m)).min();
    let i = match at {
        Some(i) => i,
        // CraftTweaker / Resource Loader style: `resources/<namespace>/…` holds assets directly.
        None if lower.starts_with("resources/") => return Some(("resources".into(), format!("assets/{}", &rel["resources/".len()..]))),
        None => return None,
    };
    Some((rel[..i].to_string(), rel[i + 1..].to_string()))
}

/// Which mod does `config/<file>` belong to?
pub(crate) fn config_owner(rel: &str, keys: &[(String, usize)]) -> Option<usize> {
    let rest = rel.split_once('/').map(|(_, r)| r)?;
    let first = rest.split('/').next()?;
    let mut candidates = vec![first];
    if rest.contains('/') {
        // `config/yosbr/config/foo.toml`, `config/fabric/indigo.properties`
        candidates.push(rest.rsplit('/').next()?);
    }
    for c in candidates {
        let base = c.split_once('.').map(|(b, _)| b).filter(|b| !b.is_empty()).unwrap_or(c);
        let s = squash(base);
        let exact = |s: &str| keys.iter().find(|(k, _)| k == s).map(|(_, i)| *i);
        if let Some(i) = exact(&s) {
            return Some(i);
        }
        for suffix in ["client", "common", "server", "startup", "config", "options", "mixins", "mixin", "settings", "general", "main"] {
            if let Some(i) = s.strip_suffix(suffix).and_then(exact) {
                return Some(i);
            }
        }
        let best = keys.iter().filter(|(k, _)| k.len() >= 4 && s.starts_with(k.as_str())).max_by_key(|(k, _)| k.len());
        if let Some((_, i)) = best {
            return Some(*i);
        }
    }
    None
}

/// Read the source and work out every relation. CPU-heavy: call from a blocking thread.
pub fn build(src: &Source) -> crate::error::Result<Graph> {
    let started = Instant::now();
    let mut run = Run::default();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let stage = |run: &mut Run, name: &'static str, from: Instant| {
        run.stages.push(Stage { name, start_ms: (from - started).as_secs_f64() * 1e3, ms: ms(from) });
    };

    // ---- jars
    let t = Instant::now();
    let loader = src.loader.unwrap_or(LoaderKind::Vanilla);
    let (mut jars, timings, workers) = scan::scan_mods(src, loader);
    run.jars = timings;
    run.workers = workers;
    let mut mix: BTreeMap<String, u64> = BTreeMap::new();
    for (_, r) in &jars {
        for (e, n) in &r.mix {
            *mix.entry(e.clone()).or_default() += n;
        }
    }
    run.file_mix = mix.into_iter().collect();
    run.file_mix.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    stage(&mut run, "Scan mods", t);

    // ---- nodes
    let t = Instant::now();
    let mut b = Builder { nodes: vec![], ids: HashMap::new(), edges: BTreeMap::new() };
    b.nodes.push(Node { id: "minecraft".into(), name: "Minecraft".into(), kind: "minecraft".into(), version: src.minecraft.clone().unwrap_or_default(), ..Default::default() });
    b.ids.insert("minecraft".into(), 0);
    let metas: Vec<ModMeta> = jars.iter().filter_map(|(_, r)| r.meta.clone()).collect();
    let mut unreadable: Vec<(String, String)> = Vec::new();
    let mut plain_jars: Vec<String> = Vec::new();
    let mut units: Vec<Unit> = Vec::new();
    for (file, r) in &mut jars {
        if let Some(e) = r.error.take() {
            unreadable.push((file.clone(), e));
        }
        let base = units.len();
        for mut u in r.units.drain(..) {
            u.parent = u.parent.map(|p| p + base);
            units.push(u);
        }
    }
    drop(jars);
    // A wrapper jar without metadata stands for the one mod it carries.
    let mut depth_of: Vec<u32> = units.iter().map(|u| u.depth).collect();
    for i in 0..units.len() {
        if units[i].depth == 0 && units[i].metas.is_empty() {
            let kids: Vec<usize> = (i + 1..units.len()).filter(|k| units[*k].parent == Some(i) && !units[*k].metas.is_empty()).collect();
            if kids.is_empty() {
                plain_jars.push(units[i].file.clone());
            }
            for k in kids {
                depth_of[k] = 0;
            }
        }
    }
    let mut order: Vec<usize> = (0..units.len()).collect();
    order.sort_by_key(|i| depth_of[*i]);
    let mut node_of: Vec<Option<usize>> = vec![None; units.len()];
    let mut duplicate_ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in order {
        let top = depth_of[i] == 0;
        let u = &mut units[i];
        let outer = u.file.split("!/").next().unwrap_or("").to_string();
        let wrapped_by_nothing = top && u.metas.is_empty();
        if wrapped_by_nothing && u.classes.is_empty() && u.data.paths.is_empty() {
            continue;
        }
        let list = if u.metas.is_empty() {
            vec![ModMeta { id: stem(&u.file), file: u.file.clone(), ..Default::default() }]
        } else {
            u.metas.clone()
        };
        let has_meta = !u.metas.is_empty();
        let parent = u.parent.and_then(|p| node_of[p]).map(|p| b.nodes[p].id.clone());
        for (k, m) in list.into_iter().enumerate() {
            let known = b.id(&m.id);
            if let Some(n) = known {
                // The same mod again: a second jar, or another bundled copy.
                if k == 0 {
                    node_of[i] = Some(n);
                }
                if top && b.nodes[n].kind == "mod" {
                    duplicate_ids.entry(m.id.clone()).or_insert_with(|| vec![b.nodes[n].file.clone()]).push(outer.clone());
                } else if let Some(p) = parent.clone().filter(|p| b.nodes[n].kind == "bundled" && !b.nodes[n].parents.contains(p)) {
                    b.nodes[n].parents.push(p);
                }
                continue;
            }
            let n = b.nodes.len();
            let name = m.name.clone().filter(|x| !x.trim().is_empty() && !x.contains("${")).unwrap_or_else(|| m.id.clone());
            let node = Node {
                id: m.id.clone(),
                library: looks_like_library(&m.id, &name),
                name,
                kind: if !top { "bundled" } else if has_meta { "mod" } else { "library" }.into(),
                version: if m.version.contains("${") { String::new() } else { m.version.clone() },
                file: if top { outer.clone() } else { u.file.clone() },
                platform: m.platform.clone(),
                size: if k == 0 { u.size } else { 0 },
                parents: if top { vec![] } else { parent.clone().into_iter().collect() },
                coremod: k == 0 && u.coremod,
                aliases: if k == 0 { m.provides.iter().chain(&u.also).cloned().collect() } else { m.provides.clone() },
                ..Default::default()
            };
            for a in std::iter::once(&node.id).chain(&node.aliases) {
                b.ids.entry(a.to_ascii_lowercase()).or_insert(n);
            }
            b.nodes.push(node);
            if k == 0 {
                node_of[i] = Some(n);
                let node = &mut b.nodes[n];
                node.counts.classes = u.classes.len();
                node.counts.mixins = u.mixins as usize;
                node.data = std::mem::take(&mut u.data);
            }
        }
    }
    // Namespaces that are not a mod id belong to the only mod that names items in them.
    let mut by_ns: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (i, n) in b.nodes.iter().enumerate() {
        for it in &n.data.items {
            by_ns.entry(data::namespace(it).to_ascii_lowercase()).or_default().insert(i);
        }
    }
    for (ns, owners) in by_ns {
        if owners.len() == 1 && !shared_namespace(&ns) {
            b.ids.entry(ns).or_insert(*owners.iter().next().expect("one owner"));
        }
    }
    run.classes = units.iter().map(|u| u.classes.len()).sum();
    stage(&mut run, "Identify mods", t);

    // ---- declared dependencies
    let t = Instant::now();
    let mut missing_optional: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (i, u) in units.iter().enumerate() {
        for m in &u.metas {
            let Some(from) = b.id(&m.id).or(node_of[i]) else { continue };
            let groups: [(&'static str, &BTreeMap<String, Vec<String>>); 4] =
                [("requires", &m.depends), ("optional", &m.optional), ("incompatible", &m.breaks), ("incompatible", &m.discouraged)];
            for (g, (kind, deps)) in groups.into_iter().enumerate() {
                for (dep, range) in deps {
                    if is_builtin(dep) && dep != "minecraft" {
                        continue;
                    }
                    let versions = range.join(" || ");
                    let to = match b.id(dep) {
                        Some(n) => n,
                        None if kind == "requires" => {
                            let n = b.nodes.len();
                            b.nodes.push(Node { id: dep.clone(), name: dep.clone(), kind: "missing".into(), ..Default::default() });
                            b.ids.insert(dep.to_ascii_lowercase(), n);
                            n
                        }
                        None => {
                            if kind == "optional" {
                                missing_optional.entry(dep.clone()).or_default().insert(b.nodes[from].id.clone());
                            }
                            continue;
                        }
                    };
                    let how = match (kind, g) {
                        ("requires", _) => "requires",
                        ("optional", _) => "works with",
                        (_, 2) => "breaks with",
                        _ => "advises against",
                    };
                    let shown = if versions.is_empty() || versions == "*" { String::new() } else { format!(" {versions}") };
                    let installed = b.nodes[to].version.clone();
                    let fine = kind == "incompatible" && check::version_matches(m.scheme(), &installed, range) == Some(false);
                    let note = if fine { format!(" (installed: {installed}, fine)") } else { String::new() };
                    b.link(from, to, kind, 1, "dependency", format!("{how} {dep}{shown}{note}"), &m.file);
                    if let Some(e) = b.edges.get_mut(&(from, to, relation(kind))) {
                        e.fine = fine;
                        e.versions = Some(versions).filter(|v| !v.is_empty() && v != "*");
                    }
                }
            }
        }
    }
    for i in 0..b.nodes.len() {
        for p in b.nodes[i].parents.clone() {
            if let Some(p) = b.id(&p) {
                let file = b.nodes[i].file.clone();
                b.link(p, i, "bundles", 1, "file", "packed inside its jar", &file);
            }
        }
    }
    stage(&mut run, "Resolve dependencies", t);

    // ---- code
    let t = Instant::now();
    let mut class_owner: HashMap<u64, u32> = HashMap::with_capacity(run.classes);
    let mut copies: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut packages: HashMap<String, String> = HashMap::new();
    let mut by_depth: Vec<usize> = (0..units.len()).collect();
    by_depth.sort_by_key(|i| depth_of[*i]);
    for i in by_depth {
        let Some(n) = node_of[i] else { continue };
        for c in &units[i].classes {
            match class_owner.entry(*c) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(n as u32);
                }
                std::collections::hash_map::Entry::Occupied(o) => {
                    let first = *o.get() as usize;
                    if first != n && depth_of[i] == 0 {
                        *copies.entry((first, n)).or_default() += 1;
                    }
                }
            }
        }
        for p in &units[i].packages {
            packages.entry(p.clone()).or_insert_with(|| b.nodes[n].id.clone());
        }
    }
    let mut coded: HashSet<usize> = HashSet::new();
    for (i, u) in units.iter_mut().enumerate() {
        let Some(from) = node_of[i] else { continue };
        // Several copies of a bundled library say the same thing.
        if !coded.insert(from) {
            continue;
        }
        let own: HashSet<u64> = u.classes.iter().copied().collect();
        let mut refs: Vec<(String, scan::ClassRef)> = std::mem::take(&mut u.refs).into_iter().collect();
        refs.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(&b.0)));
        for (class, r) in refs {
            let key = scan::class_key(&class);
            if own.contains(&key) {
                continue;
            }
            let Some(to) = class_owner.get(&key).map(|n| *n as usize) else { continue };
            if b.carries(from, to) {
                continue;
            }
            let (what, how) = if r.mixin { ("mixin", "mixes into") } else { ("class", "uses") };
            b.link(from, to, "code", 1, what, format!("{} {how} {}", dots(&r.from), dots(&class)), "");
        }
        for (id, class) in &u.asks_for {
            if is_builtin(id) || id == "minecraft" {
                continue;
            }
            match b.id(id) {
                Some(to) if !b.carries(from, to) => b.link(from, to, "code", 1, "string", format!("{} checks whether “{id}” is loaded", dots(class)), ""),
                _ => {}
            }
        }
        for (ns, (count, example, class)) in &u.id_strings {
            if ns == "minecraft" || shared_namespace(ns) {
                continue;
            }
            match b.id(ns) {
                Some(to) if !b.carries(from, to) => b.link(from, to, "code", *count, "string", format!("{} names {example}", dots(class)), ""),
                _ => {}
            }
        }
        u.id_strings.clear();
        u.asks_for.clear();
    }
    stage(&mut run, "Compare code", t);

    // ---- data packs next to the mods
    let t = Instant::now();
    let mut reader = src.reader()?;
    let mut packs: BTreeMap<String, data::DataScan> = BTreeMap::new();
    for f in &src.files {
        if f.size > 16 << 20 {
            continue;
        }
        if let Some((pack, inner)) = in_datapack(&f.rel) {
            let d = packs.entry(pack).or_default();
            d.note(&inner);
            if data::wants(&inner) {
                if let Ok(bytes) = reader.read(&f.rel) {
                    d.add(&inner, &bytes);
                }
            }
        } else if f.rel.ends_with(".zip") && !f.rel.starts_with("mods/") && !f.rel.starts_with("config/fancymenu") {
            let Ok(bytes) = reader.read(&f.rel) else { continue };
            let Ok(mut z) = zip::ZipArchive::new(std::io::Cursor::new(&bytes[..])) else { continue };
            let mut d = data::DataScan::default();
            for i in 0..z.len() {
                let Ok(mut e) = z.by_index(i) else { continue };
                let name = e.name().to_string();
                d.note(&name);
                if data::wants(&name) && e.size() < 16 << 20 {
                    let mut v = Vec::new();
                    if std::io::Read::read_to_end(&mut e, &mut v).is_ok() {
                        d.add(&name, &v);
                    }
                }
            }
            packs.insert(f.rel.clone(), d);
        }
    }
    for (id, d) in packs {
        if d.paths.is_empty() {
            continue;
        }
        let name = id.rsplit('/').next().unwrap_or(&id).trim_end_matches(".zip").to_string();
        b.nodes.push(Node { id: id.clone(), name, kind: "datapack".into(), file: id, data: d, ..Default::default() });
    }
    stage(&mut run, "Scan data packs", t);

    // ---- recipes, tags, loot, load conditions, overridden files
    let t = Instant::now();
    let mut missing_content: BTreeMap<(usize, String), Vec<String>> = BTreeMap::new();
    let mut path_owner: HashMap<String, Vec<usize>> = HashMap::new();
    for from in 0..b.nodes.len() {
        let d = std::mem::take(&mut b.nodes[from].data);
        let pack = b.nodes[from].kind == "datapack";
        let own_ns = b.nodes[from].id.to_ascii_lowercase();
        for r in &d.recipes {
            let short = r.file.splitn(4, '/').nth(3).unwrap_or(&r.file).trim_end_matches(".json").to_string();
            let recipe_ns = r.file.split('/').nth(1).unwrap_or("").to_string();
            let mut mentions = |b: &mut Builder, id: &str, kind: &'static str, text: String| {
                let ns = data::namespace(id).to_ascii_lowercase();
                if shared_namespace(&ns) {
                    return;
                }
                match b.id(&ns) {
                    Some(to) => b.link(from, to, kind, 1, "recipe", text, &r.file),
                    None if !r.conditional && ns != own_ns && ns != recipe_ns && !id.starts_with('#') => {
                        let v = missing_content.entry((from, ns)).or_default();
                        if !v.contains(&r.file) {
                            v.push(r.file.clone());
                        }
                    }
                    None => {}
                }
            };
            for id in &r.inputs {
                mentions(&mut b, id, "materials", format!("{short} uses {id}"));
            }
            for id in &r.outputs {
                mentions(&mut b, id, "makes", format!("{short} makes {id}"));
            }
            if data::is_id(&r.kind) {
                mentions(&mut b, &r.kind, "machines", format!("{short} is a {} recipe", r.kind));
            }
        }
        for (id, file) in &d.other {
            if let Some(to) = b.id(data::namespace(id)).filter(|_| !shared_namespace(data::namespace(id))) {
                b.link(from, to, "materials", 1, "data", id.clone(), file);
            }
        }
        for tag in &d.tags {
            let ns = data::namespace(&tag.id).to_ascii_lowercase();
            if let Some(to) = b.id(&ns).filter(|_| !shared_namespace(&ns)) {
                b.link(from, to, "tags", 1, "tag", format!("adds {} to #{}", count(tag.values.len(), "entry", "entries"), tag.id), &tag.file);
            }
            for v in &tag.values {
                let vns = data::namespace(v).to_ascii_lowercase();
                if vns == ns || vns == "minecraft" || shared_namespace(&vns) {
                    continue;
                }
                if let Some(to) = b.id(&vns) {
                    b.link(from, to, "tags", 1, "tag", format!("puts {v} in #{}", tag.id), &tag.file);
                }
            }
        }
        for (id, files) in &d.conditions {
            if is_builtin(id) {
                continue;
            }
            if let Some(to) = b.id(id) {
                for f in files {
                    b.link(from, to, "loads_with", 1, "condition", format!("only loads with {id}"), f);
                }
            } else {
                missing_optional.entry(id.clone()).or_default().insert(b.nodes[from].id.clone());
            }
        }
        if b.nodes[from].kind != "bundled" {
            for p in &d.paths {
                let mut parts = p.split('/');
                let (root, ns, dir) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                // Files the game merges rather than replaces.
                if dir == "tags" || dir == "lang" || dir == "atlases" || dir == "data_maps" || p.ends_with("/global_loot_modifiers.json") || p.ends_with("/sounds.json") || p.contains("/_") || dir.starts_with('.') {
                    continue;
                }
                if pack && b.id(ns).is_some_and(|to| to != from) && !shared_namespace(ns) {
                    let to = b.id(ns).expect("checked");
                    b.link(from, to, "script", 1, "file", if root == "data" { "changes game data" } else { "changes resources" }, p);
                }
                path_owner.entry(p.clone()).or_default().push(from);
            }
        }
        let c = &mut b.nodes[from].counts;
        c.items = d.items.len();
        c.recipes = d.recipes.len();
        c.tags = d.tags.len();
        b.nodes[from].data = d;
    }
    let mut conflicts: BTreeMap<Vec<usize>, Vec<String>> = BTreeMap::new();
    for (p, owners) in path_owner {
        if owners.len() < 2 {
            continue;
        }
        let ns = p.split('/').nth(1).unwrap_or("");
        match b.id(ns).filter(|o| owners.contains(o)) {
            // A file of B that A replaces.
            Some(victim) => {
                for from in owners.iter().filter(|o| **o != victim) {
                    if b.nodes[*from].kind != "datapack" {
                        b.link(*from, victim, "overrides", 1, "file", "ships its own copy", &p);
                    }
                }
            }
            // Several mods replace the same vanilla (or shared) file: only one wins.
            None => {
                let mut o: Vec<usize> = owners.iter().copied().filter(|o| b.nodes[*o].kind != "datapack").collect();
                o.dedup();
                if o.len() > 1 {
                    conflicts.entry(o).or_default().push(p);
                }
            }
        }
    }
    stage(&mut run, "Analyse recipes", t);

    // ---- configs and scripts
    let t = Instant::now();
    let mut keys: Vec<(String, usize)> = Vec::new();
    for (i, n) in b.nodes.iter().enumerate() {
        if matches!(n.kind.as_str(), "mod" | "library" | "bundled") {
            for k in [squash(&n.id), squash(&n.name), squash(&stem(&n.file))] {
                if k.len() >= 2 && !keys.iter().any(|(x, _)| *x == k) {
                    keys.push((k, i));
                }
            }
        }
    }
    let known: HashSet<String> = b
        .ids
        .iter()
        .filter(|(k, i)| !shared_namespace(k) && matches!(b.nodes[**i].kind.as_str(), "mod" | "bundled" | "library"))
        .map(|(k, _)| k.clone())
        .collect();
    let is_known = |s: &str| known.contains(s);
    let mut configs = 0;
    let mut orphans: BTreeSet<String> = BTreeSet::new();
    let scripts: Vec<&source::FileEntry> = src.files.iter().filter(|f| is_script(&f.rel)).collect();
    let by_folder = scripts.len() > 60;
    for f in &src.files {
        let script = is_script(&f.rel);
        let config = (f.rel.starts_with("config/") || f.rel.starts_with("defaultconfigs/")) && in_datapack(&f.rel).is_none();
        if !script && !config {
            continue;
        }
        let from = if script {
            let id = if by_folder { f.rel.rsplit_once('/').map_or(f.rel.as_str(), |(d, _)| d) } else { f.rel.as_str() };
            match b.nodes.iter().position(|n| n.id == id) {
                Some(n) => n,
                None => {
                    b.nodes.push(Node { id: id.into(), name: id.rsplit('/').next().unwrap_or(id).into(), kind: "script".into(), file: id.into(), ..Default::default() });
                    b.nodes.len() - 1
                }
            }
        } else {
            configs += 1;
            match config_owner(&f.rel, &keys) {
                Some(n) => {
                    b.nodes[n].configs.push(f.rel.clone());
                    b.nodes[n].counts.configs += 1;
                    n
                }
                None => {
                    let first = f.rel.split('/').take(2).collect::<Vec<_>>().join("/");
                    let base = squash(first.rsplit('/').next().unwrap_or(""));
                    let loader_file = ["fml", "forge", "neoforge", "fabric", "splash", "quilt", "jade"].iter().any(|p| base.starts_with(p));
                    if !loader_file {
                        orphans.insert(first);
                    }
                    continue;
                }
            }
        };
        if f.size > 4 << 20 || (config && !is_text_config(&f.rel)) {
            continue;
        }
        let Ok(bytes) = reader.read(&f.rel) else { continue };
        let m = text::scan(&String::from_utf8_lossy(&bytes), &is_known);
        let (kind, what) = if script { ("script", "script") } else { ("config", "config") };
        let named: HashSet<&String> = m.ids.keys().collect();
        for (ns, (n, examples)) in &m.ids {
            if let Some(to) = b.id(ns).filter(|to| !b.carries(from, *to)) {
                b.link(from, to, kind, *n as u32, what, examples.join(", "), &f.rel);
            }
        }
        for (w, (n, line)) in m.words.iter().filter(|(w, _)| !named.contains(w)) {
            if let Some(to) = b.id(w).filter(|to| !b.carries(from, *to)) {
                b.link(from, to, kind, *n as u32, what, line.clone(), &f.rel);
            }
        }
    }
    // Scripts need the mod that runs them.
    for i in 0..b.nodes.len() {
        if b.nodes[i].kind != "script" {
            continue;
        }
        let engine = match b.nodes[i].id.split('/').next() {
            Some("kubejs") => "kubejs",
            Some("groovy") => "groovyscript",
            _ => "crafttweaker",
        };
        if let Some(to) = b.id(engine) {
            b.link(i, to, "requires", 1, "script", "runs this script", "");
        }
    }
    stage(&mut run, "Scan configs and scripts", t);

    // ---- result
    let t = Instant::now();
    let mut g = Graph {
        source: SourceInfo {
            kind: src.kind.into(),
            path: src.path.display().to_string(),
            name: src.name.clone(),
            minecraft: src.minecraft.clone(),
            loader: src.loader,
            not_included: src.listed_only.saturating_sub(run.jars.len()),
        },
        edges: std::mem::take(&mut b.edges).into_values().collect(),
        nodes: std::mem::take(&mut b.nodes),
        packages,
        fingerprint: src.fingerprint(),
        ..Default::default()
    };
    cluster(&mut g);
    let needed: HashSet<&str> = g.edges.iter().filter(|e| e.kind == "requires").map(|e| e.to.as_str()).collect();
    let content_free: Vec<bool> = g.nodes.iter().map(|n| n.counts.items == 0 && n.counts.recipes == 0 && needed.contains(n.id.as_str())).collect();
    for (n, free) in g.nodes.iter_mut().zip(content_free) {
        n.library = matches!(n.kind.as_str(), "mod" | "bundled" | "library") && ((n.library && n.counts.items < 5) || free);
    }
    let facts = issues::Facts {
        metas: &metas,
        loader_version: src.loader_version.as_deref().unwrap_or(""),
        unreadable,
        plain_jars,
        duplicate_ids,
        missing_optional,
        missing_content: missing_content.into_iter().map(|((n, ns), f)| ((g.nodes[n].id.clone(), ns), f)).collect(),
        conflicts: conflicts.into_iter().map(|(o, f)| (o.into_iter().map(|i| g.nodes[i].id.clone()).collect(), f)).collect(),
        copies: copies.into_iter().map(|((x, y), n)| ((g.nodes[x].id.clone(), g.nodes[y].id.clone()), n)).collect(),
        orphans: orphans.into_iter().collect(),
    };
    g.doubles = doubles::find(&g);
    issues::find(&mut g, &facts);
    let kind = |k: &str| g.nodes.iter().filter(|n| n.kind == k).count();
    g.summary = Summary {
        mods: kind("mod") + kind("library"),
        bundled: kind("bundled"),
        scripts: kind("script") + kind("datapack"),
        recipes: g.nodes.iter().map(|n| n.counts.recipes).sum(),
        tags: g.nodes.iter().map(|n| n.counts.tags).sum(),
        items: g.nodes.iter().map(|n| n.counts.items).sum(),
        configs,
        relations: g.edges.iter().filter(|e| e.to != "minecraft" && e.kind != "bundles").count(),
        errors: g.issues.iter().filter(|p| p.severity == "error").count(),
        warnings: g.issues.iter().filter(|p| p.severity == "warning").count(),
    };
    stage(&mut run, "Find issues", t);
    run.total_ms = ms(started);
    g.run = run;
    Ok(g)
}

pub(crate) fn dots(class: &str) -> String {
    class.replace('/', ".")
}

pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Group mods that mostly relate to each other (weighted label propagation, deterministic).
fn cluster(g: &mut Graph) {
    let index: HashMap<&str, usize> = g.nodes.iter().enumerate().map(|(i, n)| (n.id.as_str(), i)).collect();
    let mut adj: Vec<HashMap<usize, f64>> = vec![HashMap::new(); g.nodes.len()];
    for e in &g.edges {
        let (Some(&a), Some(&c)) = (index.get(e.from.as_str()), index.get(e.to.as_str())) else { continue };
        if a == 0 || c == 0 || e.kind == "incompatible" {
            continue;
        }
        let base = match e.kind {
            "requires" | "bundles" => 4.0,
            "optional" | "tags" | "config" => 0.5,
            _ => 1.0,
        };
        let w = base + (1.0 + e.weight as f64).log2().min(6.0) * 0.5;
        *adj[a].entry(c).or_default() += w;
        *adj[c].entry(a).or_default() += w;
    }
    // A mod everything touches (a common library) should not pull the whole pack together.
    let degree: Vec<f64> = adj.iter().map(|m| (m.len() as f64).max(1.0)).collect();
    let mut label: Vec<usize> = (0..g.nodes.len()).collect();
    for _ in 0..30 {
        let mut changed = false;
        for i in 0..label.len() {
            let mut score: BTreeMap<usize, f64> = BTreeMap::new();
            for (j, w) in &adj[i] {
                *score.entry(label[*j]).or_default() += w / degree[*j].sqrt();
            }
            let mut best: Option<(usize, f64)> = None;
            for (l, s) in score {
                if best.is_none_or(|(_, x)| s > x + 1e-9) {
                    best = Some((l, s));
                }
            }
            if let Some((l, _)) = best {
                if l != label[i] {
                    label[i] = l;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut size: BTreeMap<usize, usize> = BTreeMap::new();
    for l in &label {
        *size.entry(*l).or_default() += 1;
    }
    let mut ranked: Vec<(usize, usize)> = size.into_iter().collect();
    ranked.sort_by_key(|(l, n)| (std::cmp::Reverse(*n), *l));
    let rank: HashMap<usize, usize> = ranked.iter().enumerate().map(|(r, (l, _))| (*l, r)).collect();
    for (n, l) in g.nodes.iter_mut().zip(label) {
        n.cluster = rank[&l];
    }
}

#[cfg(test)]
mod tests;
