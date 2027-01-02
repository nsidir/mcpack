//! Pre-launch checks: lock freshness, manual downloads, and jar-level metadata dependency
//! validation: fabric.mod.json / quilt.mod.json (Fabric, Quilt), META-INF/mods.toml (Forge,
//! NeoForge 1.20.1 – 1.20.4), META-INF/neoforge.mods.toml (NeoForge 1.20.5+), mcmod.info (old Forge).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::diagnose::Problem;
use crate::graph::classfile::{self, OldForge};
use crate::instance::configpatch::json5;
use crate::meta::loader::LoaderKind;
use crate::meta::mc_at_least;
use crate::util;

#[derive(Debug, Clone, Serialize, Default)]
pub struct ModMeta {
    pub id: String,
    pub version: String,
    pub name: Option<String>,
    pub file: String,
    pub provides: Vec<String>,
    pub depends: BTreeMap<String, Vec<String>>,
    pub breaks: BTreeMap<String, Vec<String>>,
    /// Works with these when they are present (fabric `recommends`/`suggests`, optional Forge dependencies).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub optional: BTreeMap<String, Vec<String>>,
    /// Loads next to these but advises against it (fabric `conflicts`, NeoForge `discouraged`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub discouraged: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<ModMeta>,
    /// Which metadata it was read from: fabric | quilt | forge | neoforge | legacyforge.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub platform: String,
    /// Mod platforms the jar has metadata for (multi-loader jars list several).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    /// Further ids old Forge knows this jar by; of which version is not known.
    #[serde(skip)]
    pub also: Vec<String>,
}

impl ModMeta {
    /// How its loader compares versions.
    pub fn scheme(&self) -> Scheme {
        match self.platform.as_str() {
            "forge" | "neoforge" | "legacyforge" => Scheme::Maven,
            _ => Scheme::SemVer,
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CheckReport {
    pub ok: bool,
    pub problems: Vec<Problem>,
    pub mods_scanned: usize,
    pub mods: Vec<ModSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModSummary {
    pub id: String,
    pub version: String,
    pub file: String,
}

/// Ids provided by the platform rather than by mods.
pub(crate) const BUILTIN: &[&str] = &[
    "minecraft", "java", "fabricloader", "fabric-loader", "quilt_loader", "quilt_base", "forge", "neoforge", "fml", "javafml",
    "lowcodefml", "mcp", "Forge", "FML",
];

fn values(v: &serde_json::Value) -> Vec<String> {
    match v {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => vec!["*".to_string()],
    }
}

fn parse_fabric(json: &serde_json::Value, file: &str) -> Option<ModMeta> {
    let id = json.get("id")?.as_str()?.to_string();
    let mut m = ModMeta {
        id,
        version: json.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        name: json.get("name").and_then(|v| v.as_str()).map(str::to_string),
        file: file.to_string(),
        platform: "fabric".into(),
        ..Default::default()
    };
    if let Some(p) = json.get("provides").and_then(|p| p.as_array()) {
        m.provides = p.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    }
    for (field, target) in [
        ("depends", &mut m.depends),
        ("breaks", &mut m.breaks),
        ("conflicts", &mut m.discouraged),
    ] {
        if let Some(obj) = json.get(field).and_then(|d| d.as_object()) {
            for (k, v) in obj {
                target.insert(k.clone(), values(v));
            }
        }
    }
    for field in ["recommends", "suggests"] {
        for (k, v) in json.get(field).and_then(|d| d.as_object()).into_iter().flatten() {
            m.optional.insert(k.clone(), values(v));
        }
    }
    Some(m)
}

fn parse_quilt(json: &serde_json::Value, file: &str) -> Option<ModMeta> {
    let ql = json.get("quilt_loader")?;
    let mut m = ModMeta {
        id: ql.get("id")?.as_str()?.to_string(),
        version: ql.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        name: ql.get("metadata").and_then(|md| md.get("name")).and_then(|v| v.as_str()).map(str::to_string),
        file: file.to_string(),
        platform: "quilt".into(),
        ..Default::default()
    };
    if let Some(p) = ql.get("provides").and_then(|p| p.as_array()) {
        m.provides = p
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string).or_else(|| x.get("id").and_then(|i| i.as_str()).map(str::to_string)))
            .collect();
    }
    for (field, target) in [("depends", &mut m.depends), ("breaks", &mut m.breaks)] {
        if let Some(arr) = ql.get(field).and_then(|d| d.as_array()) {
            for d in arr {
                if let Some(s) = d.as_str() {
                    target.insert(s.to_string(), vec!["*".into()]);
                } else if let Some(id) = d.get("id").and_then(|i| i.as_str()) {
                    let vers = d.get("versions").map(values).unwrap_or_else(|| vec!["*".into()]);
                    if d.get("optional").and_then(|o| o.as_bool()) == Some(true) {
                        if field == "depends" {
                            m.optional.insert(id.to_string(), vers);
                        }
                        continue;
                    }
                    target.insert(id.to_string(), vers);
                }
            }
        }
    }
    Some(m)
}

/// Maven version range (Forge `versionRange`) → predicates [`version_matches`] understands.
/// `[1.2,2)` → `>=1.2 <2`; `[1.0]` → `=1.0`; ranges joined by commas are OR-ed; a bare
/// version is a soft requirement (anything).
pub fn maven_range(range: &str) -> Vec<String> {
    let r = range.trim();
    if r.is_empty() || r == "*" || !(r.starts_with('[') || r.starts_with('(')) {
        return vec!["*".into()];
    }
    let mut out = Vec::new();
    let mut rest = r;
    while let Some(start) = rest.find(['[', '(']) {
        let Some(end_rel) = rest[start..].find([']', ')']) else { break };
        let end = start + end_rel;
        let (open, close) = (&rest[start..=start], &rest[end..=end]);
        let inner = &rest[start + 1..end];
        let pred = match inner.split_once(',') {
            None => format!("={}", inner.trim()),
            Some((lo, hi)) => {
                let mut parts = Vec::new();
                if !lo.trim().is_empty() {
                    parts.push(format!("{}{}", if open == "[" { ">=" } else { ">" }, lo.trim()));
                }
                if !hi.trim().is_empty() {
                    parts.push(format!("{}{}", if close == "]" { "<=" } else { "<" }, hi.trim()));
                }
                if parts.is_empty() {
                    "*".to_string()
                } else {
                    parts.join(" ")
                }
            }
        };
        out.push(pred);
        rest = &rest[end + 1..];
    }
    if out.is_empty() {
        vec!["*".into()]
    } else {
        out
    }
}

type Zip<R> = zip::ZipArchive<R>;

const MANIFEST: &str = "META-INF/MANIFEST.MF";

/// Metadata is a few kilobytes; whatever is larger must not fill the memory.
const MAX_TEXT: u64 = 8 << 20;

fn read_entry<R: Read + Seek>(zip: &mut Zip<R>, name: &str, max: u64) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    zip.by_name(name).ok()?.take(max).read_to_end(&mut b).ok()?;
    Some(b)
}

fn read_text<R: Read + Seek>(zip: &mut Zip<R>, name: &str) -> Option<String> {
    Some(util::TextFile::decode(read_entry(zip, name, MAX_TEXT)?).text)
}

/// An attribute of a jar as a whole. Long values go on in lines that begin with a space.
pub(crate) fn manifest_value(manifest: &str, name: &str) -> Option<String> {
    let mut lines = manifest.lines().take_while(|l| !l.trim().is_empty());
    let mut value = lines.by_ref().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_string()))?;
    lines.map_while(|l| l.strip_prefix(' ')).for_each(|l| value.push_str(l));
    Some(value.trim().to_string()).filter(|v| !v.is_empty())
}

/// The loaders read these files more leniently than the JSON standard: comments, commas at the end,
/// line breaks in texts.
fn lenient(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str(text).ok().or_else(|| json5::parse(text).ok())
}

/// Versions a dependency may match besides the real one. This is NeoForge's own table
/// (`net.neoforged.fml.loading.VersionSupportMatrix`): on exactly 1.21.1, mods made for 1.21 load too.
fn also_supported(dep: &str, loader: LoaderKind, minecraft: &str) -> &'static [&'static str] {
    match (loader, minecraft, dep) {
        (LoaderKind::NeoForge, "1.21.1", "minecraft") => &["1.21"],
        (LoaderKind::NeoForge, "1.21.1", "neoforge") => &["21.0.166"],
        _ => &[],
    }
}

/// Forge / NeoForge `mods.toml`: every `[[mods]]` entry (the first is the jar's primary mod).
fn parse_mods_toml(text: &str, file: &str, platform: &str, jar_version: Option<&str>) -> Vec<ModMeta> {
    let Ok(doc) = text.parse::<toml::Table>() else { return vec![] };
    let deps = doc.get("dependencies").and_then(|d| d.as_table());
    let mut out = Vec::new();
    for m in doc.get("mods").and_then(|m| m.as_array()).into_iter().flatten() {
        let Some(id) = m.get("modId").and_then(|v| v.as_str()) else { continue };
        let mut version = m.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if version.contains("${file.jarVersion}") {
            version = jar_version.unwrap_or("").to_string();
        }
        let mut meta = ModMeta {
            id: id.to_string(),
            version,
            name: m.get("displayName").and_then(|v| v.as_str()).map(str::to_string),
            file: file.to_string(),
            platform: platform.to_string(),
            ..Default::default()
        };
        for d in deps.and_then(|t| t.get(id)).and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(dep) = d.get("modId").and_then(|v| v.as_str()) else { continue };
            if d.get("side").and_then(|v| v.as_str()).is_some_and(|s| s.eq_ignore_ascii_case("server")) {
                continue;
            }
            let range = maven_range(d.get("versionRange").and_then(|v| v.as_str()).unwrap_or("*"));
            // Forge: mandatory = true|false; NeoForge: type = required|optional|incompatible|discouraged.
            let kind = d.get("type").and_then(|v| v.as_str()).map(str::to_ascii_lowercase);
            let mandatory = d.get("mandatory").and_then(|v| v.as_bool());
            match (kind.as_deref(), mandatory) {
                (Some("required"), _) | (None, Some(true)) => {
                    meta.depends.insert(dep.to_string(), range);
                }
                (Some("incompatible"), _) => {
                    meta.breaks.insert(dep.to_string(), range);
                }
                (Some("discouraged"), _) => {
                    meta.discouraged.insert(dep.to_string(), range);
                }
                (Some("optional"), _) | (None, Some(false)) => {
                    meta.optional.insert(dep.to_string(), range);
                }
                _ => {}
            }
        }
        out.push(meta);
    }
    out
}

/// Old Forge `mcmod.info` (a JSON list, or `{"modList": [...]}`).
fn parse_mcmod_info(text: &str, file: &str) -> Vec<ModMeta> {
    let Some(json) = lenient(text) else { return vec![] };
    let list = json
        .as_array()
        .cloned()
        .or_else(|| json.get("modList").and_then(|l| l.as_array()).cloned())
        .unwrap_or_default();
    list.iter()
        .filter_map(|m| {
            let id = m.get("modid").and_then(|v| v.as_str())?;
            let mut meta = ModMeta {
                id: id.to_string(),
                version: m.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                name: m.get("name").and_then(|v| v.as_str()).map(str::to_string),
                file: file.to_string(),
                platform: "legacyforge".into(),
                ..Default::default()
            };
            // Forge ignores this list unless the file says otherwise: what counts is in `@Mod`.
            let counts = m.get("useDependencyInformation").is_some_and(|v| v == true || v == "true");
            let required = if counts { &mut meta.depends } else { &mut meta.optional };
            for d in m.get("requiredMods").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str()) {
                let (dep, range) = d.split_once('@').unwrap_or((d, "*"));
                required.insert(dep.to_string(), maven_range(range));
            }
            // `dependencies` only orders loading in practice: many packs run without the mods it names.
            for d in m.get("dependencies").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str()) {
                let (dep, range) = d.split_once('@').unwrap_or((d, "*"));
                if !dep.trim().is_empty() && !meta.depends.contains_key(dep) {
                    meta.optional.insert(dep.to_string(), maven_range(range));
                }
            }
            Some(meta)
        })
        .collect()
}

/// Old Forge keeps the real dependencies (and, without mcmod.info, everything) in `@Mod`.
pub(crate) fn add_forge_mods(metas: &mut Vec<ModMeta>, found: Vec<classfile::ForgeMod>, file: &str) {
    if !metas.iter().all(|m| m.platform == "legacyforge") {
        return;
    }
    for f in found {
        // `@Mod("id")` without anything else is the modern form, described by mods.toml.
        if f.name.is_none() && f.version.is_none() && f.dependencies.is_none() && !metas.iter().any(|m| m.id == f.id) {
            continue;
        }
        let i = match metas.iter().position(|m| m.id.eq_ignore_ascii_case(&f.id)) {
            Some(i) => i,
            None => {
                metas.push(ModMeta { id: f.id.clone(), file: file.to_string(), platform: "legacyforge".into(), ..Default::default() });
                metas.len() - 1
            }
        };
        let m = &mut metas[i];
        // The id in the code is the one that counts, also where only the letters' case differs.
        m.id = f.id;
        // Here, too, the code comes first.
        if let Some(v) = f.version.filter(|v| !v.is_empty() && !(v.contains(['$', '@']) && !m.version.is_empty())) {
            m.version = v;
        }
        m.name = m.name.take().or(f.name);
        for (id, range, required) in classfile::forge_dependencies(f.dependencies.as_deref().unwrap_or("")) {
            let range = maven_range(&range);
            if required {
                m.optional.remove(&id);
                m.depends.insert(id, range);
            } else if !m.depends.contains_key(&id) {
                m.optional.insert(id, range);
            }
        }
        let minecraft = match f.minecraft.as_deref().unwrap_or("").trim() {
            // Forge for 1.12.2 reads these as if they said 1.12.x.
            "[1.12]" | "[1.12.1]" | "[1.12,1.12.1]" => "[1.12,1.12.2]",
            other => other,
        };
        if !minecraft.is_empty() {
            m.depends.insert("minecraft".into(), maven_range(minecraft));
        }
    }
}

/// Metadata platforms in the order to prefer for a pack's loader (multi-loader jars carry several).
fn platform_order(loader: LoaderKind) -> &'static [&'static str] {
    match loader {
        LoaderKind::Quilt => &["quilt", "fabric", "neoforge", "forge", "legacyforge"],
        LoaderKind::Forge => &["forge", "legacyforge", "neoforge", "fabric", "quilt"],
        LoaderKind::NeoForge => &["neoforge", "forge", "fabric", "quilt", "legacyforge"],
        _ => &["fabric", "quilt", "neoforge", "forge", "legacyforge"],
    }
}

/// Read mod metadata (with nested jar-in-jar mods) from jar bytes, preferring the metadata
/// of `loader` when a jar supports several loaders.
pub fn read_jar_bytes(bytes: &[u8], file: &str, depth: u32, loader: LoaderKind) -> Option<ModMeta> {
    read_jar(&mut Zip::new(Cursor::new(bytes)).ok()?, file, depth, loader, false)
}

/// `old`: look for mods in the classes as well, the way Forge up to 1.12 does.
fn read_jar<R: Read + Seek>(zip: &mut Zip<R>, file: &str, depth: u32, loader: LoaderKind, old: bool) -> Option<ModMeta> {
    let manifest = read_text(zip, MANIFEST).unwrap_or_default();
    let jar_version = manifest_value(&manifest, "Implementation-Version");
    // A jar that is only a wrapper: FML loads the mods in its `META-INF/jarjar`.
    let container = matches!(manifest_value(&manifest, "FMLModType").as_deref(), Some("LIBRARY" | "GAMELIBRARY"));
    let mut found: Vec<Vec<ModMeta>> = Vec::new();
    for (name, platform) in [
        ("fabric.mod.json", "fabric"),
        ("quilt.mod.json", "quilt"),
        ("META-INF/neoforge.mods.toml", "neoforge"),
        ("META-INF/mods.toml", "forge"),
        ("mcmod.info", "legacyforge"),
    ] {
        let Some(text) = read_text(zip, name) else { continue };
        let metas: Vec<ModMeta> = match platform {
            "fabric" | "quilt" => {
                lenient(&text).and_then(|json| if platform == "fabric" { parse_fabric(&json, file) } else { parse_quilt(&json, file) }).into_iter().collect()
            }
            "legacyforge" => parse_mcmod_info(&text, file),
            _ => {
                let mut v = parse_mods_toml(&text, file, platform, jar_version.as_deref());
                // NeoForge 1.20.2 – 1.20.4 mods still use META-INF/mods.toml.
                if platform == "forge" && v.iter().any(|m| m.depends.contains_key("neoforge")) {
                    for m in &mut v {
                        m.platform = "neoforge".into();
                    }
                }
                v
            }
        };
        if !metas.is_empty() {
            found.push(metas);
        }
    }
    let mut platforms: Vec<String> = Vec::new();
    for f in &found {
        if !platforms.contains(&f[0].platform) {
            platforms.push(f[0].platform.clone());
        }
    }
    let order = platform_order(loader);
    found.sort_by_key(|f| order.iter().position(|o| *o == f[0].platform).unwrap_or(order.len()));
    let mut also = Vec::new();
    let mut metas = Vec::new();
    if old {
        // Files of later versions mean nothing to it; some jars have them by mistake.
        metas = found.iter().position(|f| f[0].platform == "legacyforge").map(|i| found.remove(i)).unwrap_or_default();
        let OldForge { mods, provides } = in_classes(zip);
        add_forge_mods(&mut metas, mods, file);
        if !metas.is_empty() && !platforms.iter().any(|p| p == "legacyforge") {
            platforms.push("legacyforge".into());
        }
        also = provides;
    }
    if metas.is_empty() && also.is_empty() {
        metas = found.into_iter().next().unwrap_or_default();
    }
    let mut nested: Vec<ModMeta> = Vec::new();
    if depth < 3 {
        let names: Vec<String> = zip.file_names().filter(|n| is_bundled_jar(n)).map(str::to_string).collect();
        for n in names {
            // Nothing useful is larger, and a damaged file must not fill the memory.
            let Some(mut inner) = read_entry(zip, &n, 512 << 20).and_then(|b| Zip::new(Cursor::new(b)).ok()) else { continue };
            let Some(mut m) = read_jar(&mut inner, &format!("{file}!/{n}"), depth + 1, loader, old) else { continue };
            // A wrapper jar is as good a NeoForge mod as the one it carries, whatever other metadata it has.
            if container && loader == LoaderKind::NeoForge && m.platforms.iter().any(|p| p == "neoforge") && !platforms.iter().any(|p| p == "neoforge") {
                platforms.push("neoforge".into());
            }
            // Nested jars are libraries of the outer mod: their loader is the outer one's.
            m.platforms.clear();
            nested.push(m);
        }
    }
    let mut metas = metas.into_iter();
    let mut meta = match metas.next() {
        Some(m) => ModMeta { platforms, ..m },
        // A wrapper without a name of its own stands for what it carries (Kotlin for Forge).
        None if !nested.is_empty() => ModMeta { file: file.to_string(), ..nested.remove(0) },
        None if !also.is_empty() => ModMeta { file: file.to_string(), platform: "legacyforge".into(), ..Default::default() },
        None => return None,
    };
    meta.also.extend(also);
    // Further mods declared by the same jar, and those inside of it.
    meta.nested.extend(metas);
    meta.nested.extend(nested);
    Some(meta)
}

/// Jar-in-jar of Fabric and Quilt (`META-INF/jars`), Forge and NeoForge (`jarjar`) and old Forge (`libraries`).
pub(crate) fn is_bundled_jar(name: &str) -> bool {
    name.ends_with(".jar") && ["META-INF/jars/", "META-INF/jarjar/", "META-INF/libraries/"].iter().any(|d| name.starts_with(d))
}

/// What old Forge finds by looking through the classes of a jar.
fn in_classes<R: Read + Seek>(zip: &mut Zip<R>) -> OldForge {
    let mut out = OldForge::default();
    let mut buf = Vec::new();
    for i in 0..zip.len() {
        let Ok(f) = zip.by_index(i) else { continue };
        if !f.name().ends_with(".class") || f.name().starts_with("META-INF/") {
            continue;
        }
        buf.clear();
        if f.take(MAX_TEXT).read_to_end(&mut buf).is_ok() {
            if let Some(c) = classfile::old_forge(&buf) {
                out.mods.extend(c.mods);
                out.provides.extend(c.provides);
            }
        }
    }
    out
}

// ------------------------------------------------------------------ the mods folder

/// Forge up to 1.12 works in another way: mods without metadata files, core mods, zip files as mods.
pub fn is_old_forge(loader: LoaderKind, minecraft: &str) -> bool {
    loader == LoaderKind::Forge && !mc_at_least(minecraft, "1.13")
}

/// The files of an instance that its loader takes for mods, in the order in which old Forge loads them.
pub fn mod_files(instance: &Path, loader: LoaderKind, minecraft: &str) -> Vec<PathBuf> {
    let old = is_old_forge(loader, minecraft);
    let mods = instance.join("mods");
    let dirs = if old { vec![mods.join(minecraft), mods] } else { vec![mods] };
    let mut files: Vec<PathBuf> = dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path()).collect();
    files.retain(|p| p.extension().is_some_and(|e| e == "jar" || (old && e == "zip")) && p.is_file());
    files.sort_by_cached_key(|p| (p.file_name().map(|n| n.to_string_lossy().to_lowercase()), p.clone()));
    files
}

#[derive(Debug, Default)]
pub struct Scan {
    pub mods: Vec<ModMeta>,
    /// Files without a mod whose purpose nothing in them tells, as paths inside `mods/`.
    pub unknown: Vec<String>,
    /// What is wrong with the files themselves or their order.
    pub problems: Vec<Problem>,
}

struct ModFile {
    meta: Option<ModMeta>,
    /// Part of the game by the time its loader looks for mods (coremods, libraries, tweakers).
    early: bool,
    /// Classes its core mod is built on that are not in the jar itself.
    needs: Vec<String>,
}

/// Read all mod files of an instance. Slow: call it from a blocking thread.
pub fn scan(instance: &Path, loader: LoaderKind, minecraft: &str) -> Scan {
    let old = is_old_forge(loader, minecraft);
    let files = mod_files(instance, loader, minecraft);
    let mods = instance.join("mods");
    let name = |p: &PathBuf| p.strip_prefix(&mods).unwrap_or(p).to_string_lossy().replace('\\', "/");
    let read = util::in_parallel(&files, |p| read_mod_file(p, &name(p), loader, old));
    let mut out = Scan::default();
    let mut good: Vec<(&PathBuf, ModFile)> = Vec::new();
    for (path, r) in files.iter().zip(read) {
        match r {
            Ok(f) => good.push((path, f)),
            Err(e) => out.problems.push(
                Problem::error("damaged_file", format!("mods/{} cannot be read: {e}", name(path)))
                    .files(vec![name(path)])
                    .suggest("`repair` fetches damaged files of the pack again; a file you added yourself has to be downloaded again"),
            ),
        }
    }
    for (i, (path, f)) in good.iter().enumerate() {
        for class in &f.needs {
            let entry = format!("{class}.class");
            let has = |p: &Path| std::fs::File::open(p).ok().and_then(|f| Zip::new(std::io::BufReader::new(f)).ok()).is_some_and(|z| z.index_for_name(&entry).is_some());
            if good[..i].iter().any(|(p, f)| f.early && has(p)) {
                continue;
            }
            let Some((other, _)) = good[i + 1..].iter().find(|(p, _)| has(p)) else { continue };
            let (this, other) = (name(path), name(other));
            let base = other.rsplit('/').next().unwrap_or(&other).to_string();
            out.problems.push(
                Problem::error(
                    "coremod_order",
                    format!("{this} is built on {other} ({}), but Forge loads it first: for 1.12 and older, core mods are loaded in the order of their file names, and the game will crash", class.replace('/', ".")),
                )
                .suggest(format!("let {base} come first: give its entry in pack.toml a name like filename = \"!{base}\""))
                .files(vec![this.clone(), other]),
            );
        }
    }
    for (path, f) in good {
        match f.meta {
            Some(m) => out.mods.push(m),
            None if !f.early => out.unknown.push(name(path)),
            None => {}
        }
    }
    out
}

/// What a single mod file says about itself.
pub(crate) fn mod_meta(path: &Path, name: &str, loader: LoaderKind, old: bool) -> Option<ModMeta> {
    read_mod_file(path, name, loader, old).ok()?.meta
}

fn read_mod_file(path: &Path, name: &str, loader: LoaderKind, old: bool) -> std::result::Result<ModFile, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = Zip::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let manifest = read_text(&mut zip, MANIFEST).unwrap_or_default();
    let has = |k: &str| manifest_value(&manifest, k);
    let plugin = has("FMLCorePlugin").filter(|_| old);
    Ok(ModFile {
        early: if old { plugin.is_some() || has("TweakClass").is_some() } else { has("FMLModType").is_some_and(|t| t != "MOD") },
        needs: plugin.map(|p| built_on(&mut zip, &p)).unwrap_or_default(),
        meta: read_jar(&mut zip, name, 0, loader, old),
    })
}

/// Classes that must be there to load a class at all: what it extends and implements, also indirectly.
/// Those of the jar itself, of Java, Minecraft and the loader are left out.
fn built_on<R: Read + Seek>(zip: &mut Zip<R>, class: &str) -> Vec<String> {
    let mut todo = vec![class.replace('.', "/")];
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    while let Some(c) = todo.pop() {
        if !seen.insert(c.clone()) {
            continue;
        }
        match read_entry(zip, &format!("{c}.class"), MAX_TEXT) {
            Some(b) => todo.extend(classfile::supertypes(&b).unwrap_or_default()),
            None if seen.len() > 1 && !classfile::is_platform_class(&c) => out.push(c),
            None => {}
        }
    }
    out
}

/// Does a mod with metadata for `platforms` load on `loader` (Minecraft `mc`)?
pub fn platform_supported(platforms: &[String], loader: LoaderKind, mc: &str) -> bool {
    let has = |p: &str| platforms.iter().any(|x| x == p);
    match loader {
        LoaderKind::Fabric => has("fabric"),
        LoaderKind::Quilt => has("quilt") || has("fabric"),
        LoaderKind::Forge if is_old_forge(loader, mc) => has("legacyforge"),
        LoaderKind::Forge => has("forge"),
        // NeoForge for 1.20.1 is a Forge fork that still loads Forge mods.
        LoaderKind::NeoForge => has("neoforge") || (mc == "1.20.1" && has("forge")),
        LoaderKind::Vanilla => false,
    }
}

/// Every version of each mod id present (top-level jars and jar-in-jar copies). Fabric picks
/// one candidate per id while satisfying dependencies, so any of them may be the one loaded.
fn collect_ids(m: &ModMeta, out: &mut BTreeMap<String, Vec<String>>) {
    for id in std::iter::once(&m.id).chain(&m.provides).filter(|id| !id.is_empty()) {
        out.entry(id.clone()).or_default().push(m.version.clone());
    }
    for id in &m.also {
        out.entry(id.clone()).or_default().push(String::new());
    }
    for n in &m.nested {
        collect_ids(n, out);
    }
}

/// Validate jar-level dependencies against Minecraft version and Java major.
pub fn check_mods(mods: &[ModMeta], minecraft: &str, java_major: Option<u32>, loader: LoaderKind, loader_version: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for m in mods {
        collect_ids(m, &mut ids);
    }
    ids.insert("minecraft".into(), vec![minecraft.into()]);
    if let Some(j) = java_major {
        ids.insert("java".into(), vec![j.to_string()]);
    }
    if !loader_version.is_empty() {
        // Old Forge builds carry the Minecraft version as a suffix ("10.13.4.1614-1.7.10").
        let lv = loader_version.strip_suffix(&format!("-{minecraft}")).unwrap_or(loader_version).to_string();
        let builtin = if is_old_forge(loader, minecraft) { &["forge", "Forge"] } else { loader.builtin_mod_ids() };
        for id in builtin {
            ids.insert((*id).to_string(), vec![lv.clone()]);
        }
        if loader == LoaderKind::NeoForge && minecraft == "1.20.1" {
            ids.insert("forge".into(), vec![lv.clone()]);
        }
        if loader.is_forge_like() && !is_old_forge(loader, minecraft) {
            // Language providers are versioned with the loader's major version.
            let major = lv.split('.').next().unwrap_or("").to_string();
            ids.insert("javafml".into(), vec![major.clone()]);
            ids.insert("lowcodefml".into(), vec![major]);
        }
    }

    // Mods that let a loader run those of another one.
    let bridged: &[&str] = if loader.is_forge_like() && (ids.contains_key("connectormod") || ids.contains_key("connector")) {
        &["fabric", "quilt"]
    } else if ids.contains_key("kilt") {
        &["forge"]
    } else {
        &[]
    };
    if !bridged.is_empty() {
        // `fabric-api` of one world is `fabric_api` in the other.
        for (id, versions) in ids.clone() {
            for other in [id.replace('-', "_"), id.replace('_', "-")] {
                ids.entry(other).or_insert_with(|| versions.clone());
            }
        }
    }

    // Jars built for another loader do not load at all.
    for m in mods {
        let runs = platform_supported(&m.platforms, loader, minecraft) || m.platforms.iter().any(|p| bridged.contains(&p.as_str()));
        if !m.platforms.is_empty() && loader != LoaderKind::Vanilla && !runs {
            let made_for = m.platforms.iter().map(|p| match p.as_str() {
                "fabric" => "Fabric",
                "quilt" => "Quilt",
                "neoforge" => "NeoForge",
                "legacyforge" => "Forge for Minecraft 1.12 and older",
                _ if is_old_forge(loader, minecraft) => "Forge for Minecraft 1.13 and newer",
                _ => "Forge",
            });
            problems.push(
                Problem::error(
                    "wrong_loader",
                    format!(
                        "{} ({}) is made for {}; this pack uses {} {minecraft}",
                        m.name.as_deref().unwrap_or(&m.id),
                        m.file,
                        made_for.collect::<Vec<_>>().join(" and "),
                        loader.display()
                    ),
                )
                .mods(vec![m.id.clone()])
                .files(vec![m.file.clone()])
                .suggest(format!("replace it with the {} version of the mod (pack_add finds it by slug)", loader.display())),
            );
        }
    }

    // Duplicates among top-level jars.
    let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
    for m in mods.iter().filter(|m| !m.id.is_empty()) {
        if let Some(prev) = seen.insert(&m.id, &m.file) {
            problems.push(
                Problem::error("duplicate_mod", format!("mod '{}' is in both {prev} and {}", m.id, m.file))
                    .mods(vec![m.id.clone()])
                    .suggest("remove one of the jars"),
            );
        }
    }

    let mut all: Vec<&ModMeta> = Vec::new();
    fn flatten<'a>(m: &'a ModMeta, out: &mut Vec<&'a ModMeta>) {
        out.push(m);
        for n in &m.nested {
            flatten(n, out);
        }
    }
    for m in mods {
        flatten(m, &mut all);
    }

    let mut reported: BTreeSet<(String, String)> = BTreeSet::new();
    for m in &all {
        for (dep, preds) in &m.depends {
            match ids.get(dep) {
                None if BUILTIN.contains(&dep.as_str()) => {}
                None => {
                    if reported.insert((m.id.clone(), dep.clone())) {
                        problems.push(
                            Problem::error("missing_dependency", format!("{} ({}) requires '{dep}' {}, which is missing", m.name.as_deref().unwrap_or(&m.id), m.id, preds.join(" || ")))
                                .mods(vec![m.id.clone(), dep.clone()])
                                .files(vec![m.file.clone()])
                                .suggest(format!("pack_add id=\"{dep}\" (use search_mods if the Modrinth slug differs)")),
                        );
                    }
                }
                Some(haves) => {
                    let also = also_supported(dep, loader, minecraft).iter().copied();
                    let results: Vec<Option<bool>> = haves.iter().map(String::as_str).chain(also).map(|h| version_matches(m.scheme(), h, preds)).collect();
                    if results.iter().all(|r| *r == Some(false)) {
                        let have = best_version(m.scheme(), haves);
                        let kind = if dep == "java" { "wrong_java" } else { "wrong_dependency_version" };
                        let pr = Problem::error(
                            kind,
                            format!("{} ({}) requires {dep} {} but {have} is present", m.name.as_deref().unwrap_or(&m.id), m.id, preds.join(" || ")),
                        )
                        .mods(vec![m.id.clone(), dep.clone()])
                        .files(vec![m.file.clone()])
                        .suggest(if dep == "minecraft" {
                            format!("'{}' is not built for Minecraft {minecraft}; pin a compatible version or remove it", m.id)
                        } else {
                            format!("change versions of '{}' or '{dep}'", m.id)
                        });
                        problems.push(pr);
                    }
                }
            }
        }
        for (other, preds) in &m.breaks {
            if let Some(haves) = ids.get(other) {
                // Unavoidable only when every candidate version is in the broken range.
                if haves.iter().all(|h| version_matches(m.scheme(), h, preds) == Some(true)) && other != &m.id {
                    let have = best_version(m.scheme(), haves);
                    problems.push(
                        Problem::error("incompatible_mods", format!("{} declares it breaks with '{other}' {} ({have} present)", m.id, preds.join(" || ")))
                            .mods(vec![m.id.clone(), other.clone()])
                            .suggest(format!("remove '{}' or '{other}'", m.id)),
                    );
                }
            }
        }
    }
    problems
}

/// The highest parseable version (for messages).
fn best_version(scheme: Scheme, vs: &[String]) -> String {
    vs.iter()
        .max_by(|a, b| match (scheme, parse_ver(a), parse_ver(b)) {
            (Scheme::Maven, ..) => maven_cmp(a, b),
            (_, Some(x), Some(y)) => cmp_ver(&x, &y),
            (_, x, y) => x.is_some().cmp(&y.is_some()),
        })
        .cloned()
        .unwrap_or_default()
}

/// How a loader compares versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// Fabric, Quilt
    SemVer,
    /// Forge, NeoForge
    Maven,
}

// ---------- Maven versions ----------

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Num(u128),
    Word(String),
    List(Vec<Part>),
}

impl Part {
    fn of(text: &str, number: bool, before_number: bool) -> Part {
        if number {
            return Part::Num(text.parse().unwrap_or(u128::MAX));
        }
        let word = match text {
            "a" if before_number => "alpha",
            "b" if before_number => "beta",
            "m" if before_number => "milestone",
            "ga" | "final" | "release" => "",
            "cr" => "rc",
            other => other,
        };
        Part::Word(word.to_string())
    }

    fn is_null(&self) -> bool {
        match self {
            Part::Num(n) => *n == 0,
            Part::Word(w) => w.is_empty(),
            Part::List(l) => l.is_empty(),
        }
    }

    /// Words with a meaning come in this order, all others after them.
    fn rank(word: &str) -> (usize, &str) {
        let known = ["alpha", "beta", "milestone", "rc", "snapshot", "", "sp"].iter().position(|k| *k == word);
        known.map_or((7, word), |i| (i, ""))
    }

    /// `None`: the other version has ended.
    fn cmp(&self, other: Option<&Part>) -> Ordering {
        use Part::*;
        match (self, other) {
            (Num(a), None) => a.cmp(&0),
            (Num(a), Some(Num(b))) => a.cmp(b),
            (Num(_), Some(_)) => Ordering::Greater,
            (Word(a), None) => Part::rank(a).cmp(&Part::rank("")),
            (Word(a), Some(Word(b))) => Part::rank(a).cmp(&Part::rank(b)),
            (Word(_), Some(_)) => Ordering::Less,
            (List(_), Some(Num(_))) => Ordering::Less,
            (List(_), Some(Word(_))) => Ordering::Greater,
            (List(a), None) => cmp_parts(a, &[]),
            (List(a), Some(List(b))) => cmp_parts(a, b),
        }
    }
}

fn cmp_parts(a: &[Part], b: &[Part]) -> Ordering {
    (0..a.len().max(b.len()))
        .map(|i| match (a.get(i), b.get(i)) {
            (Some(x), y) => x.cmp(y),
            (None, Some(y)) => y.cmp(None).reverse(),
            (None, None) => Ordering::Equal,
        })
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

fn maven_parts(v: &str) -> Vec<Part> {
    let mut out = Vec::new();
    let (mut start, mut number) = (0, false);
    let mut rest = None;
    for (i, c) in v.char_indices() {
        let digit = c.is_ascii_digit();
        if c == '.' || c == '-' {
            out.push(if i == start { Part::Num(0) } else { Part::of(&v[start..i], number, false) });
            start = i + 1;
            if c == '-' {
                rest = Some(start);
                break;
            }
        } else if i > start && digit != number {
            // `1.0beta2`: letters and digits are parts of their own.
            out.push(Part::of(&v[start..i], number, digit));
            rest = Some(i);
            break;
        } else {
            number = digit;
        }
    }
    match rest {
        Some(i) => out.push(Part::List(maven_parts(&v[i..]))),
        None if start < v.len() => out.push(Part::of(&v[start..], number, false)),
        None => {}
    }
    // `1.0` and `1` are the same.
    for i in (0..out.len()).rev() {
        if out[i].is_null() {
            out.remove(i);
        } else if !matches!(out[i], Part::List(_)) {
            break;
        }
    }
    out
}

/// Maven's order of versions (`ComparableVersion`), which decides in Forge and NeoForge.
fn maven_cmp(a: &str, b: &str) -> Ordering {
    let parts = |v: &str| maven_parts(&v.trim().chars().take(200).collect::<String>().to_lowercase());
    cmp_parts(&parts(a), &parts(b))
}

fn maven_single(have: &str, constraint: &str) -> Option<bool> {
    let (op, want) = [">=", "<=", ">", "<", "="].iter().find_map(|op| Some((*op, constraint.strip_prefix(op)?)))?;
    let o = maven_cmp(have, want);
    Some(match op {
        ">=" => o.is_ge(),
        "<=" => o.is_le(),
        ">" => o.is_gt(),
        "<" => o.is_lt(),
        _ => o.is_eq(),
    })
}

// ---------- version predicates (Fabric semver-ish) ----------

fn parse_ver(v: &str) -> Option<Vec<u64>> {
    let core = v.split('+').next()?.split('-').next()?;
    let parts: Vec<u64> = core.split('.').map(|p| p.parse::<u64>()).collect::<std::result::Result<_, _>>().ok()?;
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

fn cmp_ver(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            o => return o,
        }
    }
    std::cmp::Ordering::Equal
}

/// The pre-release part (`1.20-3.1.44` -> `3.1.44`), ignoring build metadata after `+`.
fn pre_release(v: &str) -> Option<&str> {
    v.split('+').next()?.split_once('-').map(|(_, p)| p).filter(|p| !p.is_empty())
}

/// SemVer precedence for pre-release parts: a version with one sorts before the same version
/// without; dot-separated identifiers compare numerically when both are numbers.
fn cmp_pre(a: Option<&str>, b: Option<&str>) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a, b) {
        (None, None) => Equal,
        (None, Some(_)) => Greater,
        (Some(_), None) => Less,
        (Some(a), Some(b)) => {
            let (mut x, mut y) = (a.split('.'), b.split('.'));
            loop {
                match (x.next(), y.next()) {
                    (None, None) => return Equal,
                    (None, Some(_)) => return Less,
                    (Some(_), None) => return Greater,
                    (Some(p), Some(q)) => {
                        let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                            (Ok(m), Ok(n)) => m.cmp(&n),
                            (Ok(_), Err(_)) => Less,
                            (Err(_), Ok(_)) => Greater,
                            _ => p.cmp(q),
                        };
                        if o != Equal {
                            return o;
                        }
                    }
                }
            }
        }
    }
}

fn single(have: &[u64], have_pre: Option<&str>, c: &str) -> Option<bool> {
    use std::cmp::Ordering::*;
    let c = c.trim();
    if c.is_empty() || c == "*" {
        return Some(true);
    }
    let (op, rest) = if let Some(r) = c.strip_prefix(">=") {
        (">=", r)
    } else if let Some(r) = c.strip_prefix("<=") {
        ("<=", r)
    } else if let Some(r) = c.strip_prefix('>') {
        (">", r)
    } else if let Some(r) = c.strip_prefix('<') {
        ("<", r)
    } else if let Some(r) = c.strip_prefix('=') {
        ("=", r)
    } else if let Some(r) = c.strip_prefix('~') {
        ("~", r)
    } else if let Some(r) = c.strip_prefix('^') {
        ("^", r)
    } else {
        ("=", c)
    };
    let rest = rest.trim();
    // Wildcards like 1.21.x / 1.21.*
    if rest.ends_with(".x") || rest.ends_with(".X") || rest.ends_with(".*") {
        let prefix = parse_ver(&rest[..rest.len() - 2])?;
        return Some(have.len() >= prefix.len() && have[..prefix.len()] == prefix[..]);
    }
    let want = parse_ver(rest)?;
    // A trailing `-` (`>=2.2.4-`) is Fabric's idiom for "including pre-releases": an empty
    // pre-release that sorts below every other one, so keep it rather than reading a release.
    let want_pre = pre_release(rest).or_else(|| rest.split('+').next().filter(|v| v.ends_with('-')).map(|_| ""));
    let o = cmp_ver(have, &want).then_with(|| cmp_pre(have_pre, want_pre));
    Some(match op {
        ">=" => o != Less,
        "<=" => o != Greater,
        ">" => o == Greater,
        "<" => o == Less,
        "=" => o == Equal,
        "~" => {
            // >= want, < next minor
            let mut upper = want.clone();
            if upper.len() < 2 {
                upper.resize(2, 0);
            }
            upper[1] += 1;
            upper.truncate(2);
            o != Less && cmp_ver(have, &upper) == Less
        }
        "^" => {
            // Fabric: same major version (no npm-style special case for 0.x).
            let upper = vec![want.first().copied().unwrap_or(0) + 1];
            o != Less && cmp_ver(have, &upper) == Less
        }
        _ => return None,
    })
}

/// `preds` are OR-ed; each may contain space-separated AND-ed constraints.
/// Returns None when versions cannot be interpreted.
pub fn version_matches(scheme: Scheme, have: &str, preds: &[String]) -> Option<bool> {
    if preds.iter().any(|p| matches!(p.trim(), "" | "*")) {
        return Some(true);
    }
    // A version nobody filled in (`${version}`, `@VERSION@`) says nothing.
    if have.is_empty() || have.contains(['$', '@']) {
        return None;
    }
    let hv = parse_ver(have);
    let hpre = pre_release(have);
    let mut any_parsed = false;
    for p in preds {
        let mut all = true;
        let mut parsed = true;
        for c in p.split_whitespace() {
            let fits = match scheme {
                Scheme::Maven => maven_single(have, c),
                Scheme::SemVer => hv.as_ref().and_then(|v| single(v, hpre, c)),
            };
            match fits {
                Some(true) => {}
                Some(false) => all = false,
                None => parsed = false,
            }
        }
        if parsed {
            any_parsed = true;
            if all {
                return Some(true);
            }
        }
    }
    if any_parsed {
        Some(false)
    } else {
        None
    }
}

/// Jars for tests, here and elsewhere.
#[cfg(test)]
pub(crate) mod samples {
    use super::*;

    pub fn write(path: &Path, files: &[(&str, &[u8])]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, data) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut z, data).unwrap();
        }
        z.finish().unwrap();
    }

    fn manifest(plugin: &str) -> String {
        format!("Manifest-Version: 1.0\r\nFMLCorePlugin: {}\r\n {}\r\n\r\nName: x\r\nFMLCorePlugin: no\r\n", &plugin[..3], &plugin[3..])
    }

    /// A core mod for old Forge whose first class extends one of [`coremod_library`].
    pub fn coremod(path: &Path) {
        let mut b: Vec<u8> = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52, 0, 5];
        for name in ["day/zero/Plugin", "zone/mixinbooter/IEarly"] {
            b.push(1);
            b.extend((name.len() as u16).to_be_bytes());
            b.extend(name.as_bytes());
        }
        b.extend([7, 0, 1, 7, 0, 2, 0, 0x21, 0, 3, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
        write(path, &[(MANIFEST, manifest("day.zero.Plugin").as_bytes()), ("day/zero/Plugin.class", &b)]);
    }

    pub fn coremod_library(path: &Path) {
        write(path, &[(MANIFEST, manifest("zone.Plugin").as_bytes()), ("zone/mixinbooter/IEarly.class", b"")]);
    }
}

#[cfg(test)]
mod tests {
    use super::samples::{coremod, coremod_library, write};
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn predicates() {
        assert_eq!(version_matches(Scheme::SemVer, "1.21.1", &s(&["~1.21"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "1.20.1", &s(&["~1.21"])), Some(false));
        assert_eq!(version_matches(Scheme::SemVer, "1.21.1", &s(&[">=1.21 <1.21.2"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "1.21.3", &s(&[">=1.21 <1.21.2"])), Some(false));
        assert_eq!(version_matches(Scheme::SemVer, "1.20.1", &s(&["1.20", "1.20.1"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "1.21.1", &s(&["1.21.x"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "21", &s(&[">=17"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "0.16.14", &s(&[">=0.15.0"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "0.92.2+1.20.1", &s(&["*"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "0.6.3", &s(&["^0.4.3"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "1.20-3.1.44", &s(&["<=1.20-2.7.32"])), Some(false));
        assert_eq!(version_matches(Scheme::SemVer, "1.20-2.7.30", &s(&["<=1.20-2.7.32"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "1.0.0-beta.2", &s(&[">=1.0.0-beta.10"])), Some(false));
        assert_eq!(version_matches(Scheme::SemVer, "1.0.0", &s(&["^0.4.3"])), Some(false));
        assert_eq!(version_matches(Scheme::SemVer, "1.21.1", &s(&["1.21-alpha.24.1.a"])), Some(false));
        // Trailing `-` admits pre-releases of that version (Wilder Wild -> frozenlib >=2.2.4-).
        assert_eq!(version_matches(Scheme::SemVer, "2.2.4-mc1.21.1", &s(&[">=2.2.4-"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "2.2.4", &s(&[">=2.2.4-"])), Some(true));
        assert_eq!(version_matches(Scheme::SemVer, "2.2.3-mc1.21.1", &s(&[">=2.2.4-"])), Some(false));
        assert_eq!(version_matches(Scheme::SemVer, "2.2.4-mc1.21.1", &s(&[">=2.2.4"])), Some(false));
    }

    #[test]
    fn missing_and_present_deps() {
        let a = ModMeta {
            id: "a".into(),
            version: "1.0".into(),
            depends: BTreeMap::from([("fabric-api".to_string(), s(&["*"])), ("minecraft".to_string(), s(&["~1.21"]))]),
            ..Default::default()
        };
        let p = check_mods(std::slice::from_ref(&a), "1.21.1", Some(21), LoaderKind::Fabric, "0.16.14");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].kind, "missing_dependency");
        let api = ModMeta {
            id: "fabric-api".into(),
            version: "0.100.0".into(),
            nested: vec![ModMeta { id: "fabric-api-base".into(), version: "0.4".into(), ..Default::default() }],
            ..Default::default()
        };
        assert!(check_mods(&[a.clone(), api.clone()], "1.21.1", Some(21), LoaderKind::Fabric, "").is_empty());
        let p = check_mods(&[a, api], "1.20.1", Some(17), LoaderKind::Fabric, "");
        assert!(p.iter().any(|x| x.kind == "wrong_dependency_version"));
    }

    #[test]
    fn older_nested_copy_does_not_hide_newer_top_level() {
        let user = ModMeta {
            id: "wands".into(),
            version: "2.6.9".into(),
            depends: BTreeMap::from([("cloth-config".to_string(), s(&[">=11.1.106"]))]),
            nested: vec![ModMeta { id: "cloth-config".into(), version: "11.0.99".into(), ..Default::default() }],
            ..Default::default()
        };
        let cloth = ModMeta { id: "cloth-config".into(), version: "11.1.136".into(), ..Default::default() };
        assert!(check_mods(&[user.clone(), cloth], "1.20.1", Some(17), LoaderKind::Fabric, "").is_empty());
        let p = check_mods(&[user], "1.20.1", Some(17), LoaderKind::Fabric, "");
        assert!(p[0].message.contains("11.0.99"));
    }

    fn jar(files: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            for (name, text) in files {
                z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut z, text.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn maven_ranges() {
        assert_eq!(maven_range("[47,)"), s(&[">=47"]));
        assert_eq!(maven_range("[1.20.1,1.21)"), s(&[">=1.20.1 <1.21"]));
        assert_eq!(maven_range("(,2.0]"), s(&["<=2.0"]));
        assert_eq!(maven_range("[1.0]"), s(&["=1.0"]));
        assert_eq!(maven_range("[1,2),[3,4)"), s(&[">=1 <2", ">=3 <4"]));
        assert_eq!(maven_range("1.0"), s(&["*"]));
        assert_eq!(version_matches(Scheme::Maven, "47.4.28", &maven_range("[47,)")), Some(true));
        assert_eq!(version_matches(Scheme::Maven, "1.20.1", &maven_range("[1.20,1.21)")), Some(true));
        assert_eq!(version_matches(Scheme::Maven, "1.21.1", &maven_range("[1.20,1.21)")), Some(false));
    }

    #[test]
    fn forge_mods_toml() {
        let toml = r#"
modLoader="javafml"
loaderVersion="[47,)"
[[mods]]
modId="jei"
version="${file.jarVersion}"
displayName="Just Enough Items"
[[dependencies.jei]]
modId="forge"
mandatory=true
versionRange="[47.1,)"
side="BOTH"
[[dependencies.jei]]
modId="minecraft"
mandatory=true
versionRange="[1.20.1,1.20.2)"
[[dependencies.jei]]
modId="optionalthing"
mandatory=false
[[dependencies.jei]]
modId="serveronly"
mandatory=true
side="SERVER"
"#;
        let bytes = jar(&[("META-INF/mods.toml", toml), ("META-INF/MANIFEST.MF", "Manifest-Version: 1.0
Implementation-Version: 15.2.0.27
")]);
        let m = read_jar_bytes(&bytes, "jei.jar", 0, LoaderKind::Forge).unwrap();
        assert_eq!(m.id, "jei");
        assert_eq!(m.version, "15.2.0.27");
        assert_eq!(m.platform, "forge");
        assert_eq!(m.depends.keys().cloned().collect::<Vec<_>>(), vec!["forge", "minecraft"]);
        assert!(check_mods(std::slice::from_ref(&m), "1.20.1", Some(17), LoaderKind::Forge, "47.4.28").is_empty());
        let p = check_mods(std::slice::from_ref(&m), "1.20.1", Some(17), LoaderKind::Forge, "47.0.1");
        assert_eq!(p[0].kind, "wrong_dependency_version");
        // Neither old Forge nor Fabric load it.
        let p = check_mods(std::slice::from_ref(&m), "1.12.2", Some(8), LoaderKind::Forge, "14.23.5.2860");
        assert!(p[0].message.contains("is made for Forge for Minecraft 1.13 and newer; this pack uses Forge 1.12.2"), "{}", p[0].message);
        let p = check_mods(std::slice::from_ref(&m), "1.20.1", Some(17), LoaderKind::Fabric, "0.16.14");
        assert!(p.iter().any(|x| x.kind == "wrong_loader"));
        // NeoForge for 1.20.1 loads Forge mods; later NeoForge does not.
        assert!(check_mods(std::slice::from_ref(&m), "1.20.1", Some(17), LoaderKind::NeoForge, "47.1.106").is_empty());
        assert!(check_mods(&[m], "1.21.1", Some(21), LoaderKind::NeoForge, "21.1.77").iter().any(|x| x.kind == "wrong_loader"));
    }

    #[test]
    fn neoforge_and_multiloader_jars() {
        let neo = r#"
[[mods]]
modId="sodium"
version="0.6.0"
[[dependencies.sodium]]
modId="neoforge"
type="required"
versionRange="[21.1,)"
[[dependencies.sodium]]
modId="embeddium"
type="incompatible"
"#;
        let fabric = r#"{"schemaVersion":1,"id":"sodium","version":"0.6.0+fabric","depends":{"fabricloader":">=0.16"}}"#;
        let bytes = jar(&[("META-INF/neoforge.mods.toml", neo), ("fabric.mod.json", fabric)]);
        let on_neo = read_jar_bytes(&bytes, "sodium.jar", 0, LoaderKind::NeoForge).unwrap();
        assert_eq!(on_neo.platform, "neoforge");
        assert!(on_neo.breaks.contains_key("embeddium"));
        assert!(check_mods(&[on_neo], "1.21.1", Some(21), LoaderKind::NeoForge, "21.1.77").is_empty());
        let on_fabric = read_jar_bytes(&bytes, "sodium.jar", 0, LoaderKind::Fabric).unwrap();
        assert_eq!(on_fabric.platform, "fabric");
        assert!(check_mods(&[on_fabric], "1.21.1", Some(21), LoaderKind::Fabric, "0.16.14").is_empty());
    }

    #[test]
    fn legacy_mcmod_info() {
        // Comments, a comma too much and the byte order mark are common in these files.
        let info = "\u{feff}[{\"modid\":\"journeymap\",\"name\":\"JourneyMap\", // the map\n\"version\":\"5.7.1\",\"requiredMods\":[\"Forge@[14.23,)\", \"nothere\"],}]";
        let bytes = jar(&[("mcmod.info", info)]);
        let m = read_jar_bytes(&bytes, "jm.jar", 0, LoaderKind::Forge).unwrap();
        assert_eq!((m.id.as_str(), m.platform.as_str()), ("journeymap", "legacyforge"));
        // Forge does not look at `requiredMods`, unless the file asks for it.
        assert!(check_mods(&[m], "1.12.2", Some(8), LoaderKind::Forge, "14.23.5.2864").is_empty());
        let bytes = jar(&[("mcmod.info", &info.replace("[{", "[{\"useDependencyInformation\": true, "))]);
        let m = read_jar_bytes(&bytes, "jm.jar", 0, LoaderKind::Forge).unwrap();
        let p = check_mods(&[m], "1.12.2", Some(8), LoaderKind::Forge, "14.20.0.0");
        assert_eq!(p.iter().map(|p| p.kind.as_str()).collect::<Vec<_>>(), ["wrong_dependency_version", "missing_dependency"]);
    }

    #[test]
    fn neoforge_1_21_1_accepts_mods_for_1_21() {
        let needs = |dep: &str, range: &str| ModMeta {
            id: "jei".into(),
            version: "1".into(),
            depends: BTreeMap::from([(dep.to_string(), maven_range(range))]),
            ..Default::default()
        };
        let kinds = |m: ModMeta, mc: &str, l: LoaderKind, lv: &str| check_mods(&[m], mc, Some(21), l, lv).into_iter().map(|p| p.kind.to_string()).collect::<Vec<_>>();
        let bad = vec!["wrong_dependency_version".to_string()];
        assert!(kinds(needs("minecraft", "[1.21, 1.21.1)"), "1.21.1", LoaderKind::NeoForge, "21.1.269").is_empty());
        assert!(kinds(needs("neoforge", "[21.0,21.1)"), "1.21.1", LoaderKind::NeoForge, "21.1.269").is_empty());
        // Nothing wider than NeoForge's table: other versions, other loaders and other game versions still fail.
        assert_eq!(kinds(needs("minecraft", "[1.20.1,1.21)"), "1.21.1", LoaderKind::NeoForge, "21.1.269"), bad);
        assert_eq!(kinds(needs("minecraft", "[1.21.2,)"), "1.21.1", LoaderKind::NeoForge, "21.1.269"), bad);
        assert_eq!(kinds(needs("neoforge", "[21.2,)"), "1.21.1", LoaderKind::NeoForge, "21.1.269"), bad);
        assert_eq!(kinds(needs("minecraft", "[1.21, 1.21.1)"), "1.21.2", LoaderKind::NeoForge, "21.2.1"), bad);
        assert_eq!(kinds(needs("minecraft", "[1.21, 1.21.1)"), "1.21.1", LoaderKind::Forge, "52.0.1"), bad);
    }

    #[test]
    fn neoforge_mod_in_a_library_wrapper() {
        let info = r#"[{"modid":"mezz_config","name":"MezzConfig","version":"0.7.6"}]"#;
        let inner = |meta: &str| jar(&[(meta, "[[mods]]\nmodId=\"mezz_config\"\nversion=\"0.7.6\"\n")]);
        let outer = |manifest: &str, nested: &[u8]| {
            let mut buf = Cursor::new(Vec::new());
            let mut z = zip::ZipWriter::new(&mut buf);
            for (name, data) in [("mcmod.info", info.as_bytes()), ("META-INF/MANIFEST.MF", manifest.as_bytes()), ("META-INF/jarjar/inner.jar", nested)] {
                z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut z, data).unwrap();
            }
            z.finish().unwrap();
            buf.into_inner()
        };
        let wrong_loader = |bytes: &[u8]| {
            let m = read_jar_bytes(bytes, "mezz.jar", 0, LoaderKind::NeoForge).unwrap();
            check_mods(&[m], "1.21.1", Some(21), LoaderKind::NeoForge, "21.1.269").iter().any(|p| p.kind == "wrong_loader")
        };
        let lib = "Manifest-Version: 1.0\r\nFMLModType: GAMELIBRARY\r\n";
        assert!(!wrong_loader(&outer(lib, &inner("META-INF/neoforge.mods.toml"))));
        // Not a wrapper, or a wrapper round a mod for another loader: still wrong.
        assert!(wrong_loader(&outer("Manifest-Version: 1.0\r\n", &inner("META-INF/neoforge.mods.toml"))));
        assert!(wrong_loader(&outer(lib, &inner("META-INF/mods.toml"))));
    }

    fn kinds(s: &Scan, mc: &str, loader: LoaderKind, lv: &str) -> Vec<String> {
        s.problems.iter().cloned().chain(check_mods(&s.mods, mc, None, loader, lv)).map(|p| p.kind).collect()
    }

    /// Forge 1.12 reads what mods need from their classes, and also counts APIs, libraries inside of
    /// jars and mods that only exist in code.
    #[test]
    fn old_forge_mods() {
        use classfile::testing::class;
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        let needs = |deps: &str| class("a/Mod", &[], &[], &[], Some(&[("modid", "a"), ("version", "1"), ("dependencies", deps), ("acceptedMinecraftVersions", "[1.12]")]));
        let one = needs("required-after:forge@[14.23.5.2838,);required-after:tconstruct@[1.12.2-2.9,);required-after:lib;required-after:codemod;after:jei");
        write(&mods.join("A.jar"), &[("a/Mod.class", &one)]);
        let scan_it = || scan(dir.path(), LoaderKind::Forge, "1.12.2");
        let found = scan_it();
        assert_eq!(found.mods[0].id, "a");
        assert_eq!(kinds(&found, "1.12.2", LoaderKind::Forge, "14.23.5.2860"), ["missing_dependency"; 3]);
        // Another Minecraft and an older Forge than the mod asks for.
        let other = kinds(&found, "1.10.2", LoaderKind::Forge, "12.18.3.2511");
        assert_eq!(other.iter().filter(|k| *k == "wrong_dependency_version").count(), 2, "{other:?}");
        // Tinkers' as a zip in the folder of the version, a library inside of a mod, and a mod made in code.
        let construct = class("t/Mod", &[], &[], &[], Some(&[("modid", "tconstruct"), ("version", "1.12.2-2.13.0.183")]));
        // The version in the code counts, and a file for later versions does not.
        let (info, toml) = (br#"[{"modid":"tconstruct","version":"2.8"}]"#, b"[[mods]]\nmodId=\"tconstruct\"\nversion=\"1\"\n[[dependencies.tconstruct]]\nmodId=\"minecraft\"\nmandatory=true\nversionRange=\"[1.17,)\"\n");
        write(&mods.join("1.12.2/t.zip"), &[("t/Mod.class", &construct), ("mcmod.info", info), ("META-INF/mods.toml", toml)]);
        let lib = jar(&[("mcmod.info", r#"[{"modid":"lib","version":"1"}]"#)]);
        write(&mods.join("b.jar"), &[("META-INF/libraries/lib.jar", &lib)]);
        let container = class("c/Container", &["net/minecraftforge/fml/common/DummyModContainer"], &["codemod"], &[], None);
        write(&mods.join("c.jar"), &[("c/Container.class", &container)]);
        write(&mods.join("notes.jar"), &[("readme.txt", b"x")]);
        std::fs::write(mods.join("half.jar"), b"PK").unwrap();
        let found = scan_it();
        assert_eq!(kinds(&found, "1.12.2", LoaderKind::Forge, "14.23.5.2860"), ["damaged_file"], "{:?}", found.mods);
        assert_eq!(found.unknown, ["notes.jar"]);
        // Later versions neither read classes nor zip files.
        let found = scan(dir.path(), LoaderKind::Forge, "1.20.1");
        assert!(found.mods.iter().all(|m| m.id == "lib") && found.unknown.len() == 3, "{found:?}");
        // And one that only has files for later versions is for those.
        write(&mods.join("new.jar"), &[("META-INF/mods.toml", b"[[mods]]\nmodId=\"new\"\nversion=\"1\"\n")]);
        assert_eq!(kinds(&scan_it(), "1.12.2", LoaderKind::Forge, "14.23.5.2860"), ["damaged_file", "wrong_loader"]);
    }

    /// What kept "50 Days Later" from starting: a library that had lost the `!` in front of its name.
    #[test]
    fn coremods_that_load_before_what_they_need() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        coremod(&mods.join("50Days.jar"));
        let library = |name: &str| coremod_library(&mods.join(name));
        library("_mixinbooter.jar");
        let found = scan(dir.path(), LoaderKind::Forge, "1.12.2");
        assert_eq!((found.problems.len(), found.problems[0].kind.as_str()), (1, "coremod_order"));
        assert_eq!(found.problems[0].files, ["50Days.jar", "_mixinbooter.jar"]);
        std::fs::remove_file(mods.join("_mixinbooter.jar")).unwrap();
        library("!mixinbooter.jar");
        assert!(scan(dir.path(), LoaderKind::Forge, "1.12.2").problems.is_empty());
    }

    #[test]
    fn maven_order() {
        // Each one older than the next, as Maven's own tests have it.
        for v in [
            &["1-alpha2", "1-alpha-123", "1-beta-2", "1-m2", "1-rc", "1-snapshot", "1", "1-sp", "1-abc", "1-1", "1.1"][..],
            &["47.1.0", "47.1.3", "47.2", "47.10.1", "48"],
            &["1.20.1", "1.20.1-3.2.1", "1.20.1-3.10", "1.20.2"],
            &["1.12.2-2.9.0.55", "1.12.2-2.13.0.183"],
        ] {
            for w in v.windows(2) {
                assert!(maven_cmp(w[0], w[1]).is_lt() && maven_cmp(w[1], w[0]).is_gt(), "{w:?}");
            }
        }
        for (a, b) in [("1", "1.0.0"), ("1.0", "1-0"), ("1.0-ga", "1"), ("1-cr2", "1-RC2"), ("1a1", "1-alpha-1")] {
            assert!(maven_cmp(a, b).is_eq(), "{a} {b}");
        }
        // Fabric would take the part behind the dash for a pre-release.
        assert_eq!(version_matches(Scheme::Maven, "1.20.1-3.2.1", &maven_range("[1.20.1,)")), Some(true));
        assert_eq!(version_matches(Scheme::Maven, "${version}", &maven_range("[1,)")), None);
        assert_eq!(version_matches(Scheme::SemVer, "mc1.21", &s(&["*"])), Some(true));
    }

    #[test]
    fn kotlin_for_forge_and_sinytra_connector() {
        let inner = jar(&[("META-INF/neoforge.mods.toml", "[[mods]]\nmodId=\"kotlinforforge\"\nversion=\"5.6.0\"\n")]);
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        write(&mods.join("kff-all.jar"), &[(MANIFEST, b"FMLModType: LIBRARY\n"), ("META-INF/jarjar/kffmod.jar", &inner)]);
        let needs = "[[mods]]\nmodId=\"a\"\nversion=\"1\"\n[[dependencies.a]]\nmodId=\"kotlinforforge\"\ntype=\"required\"\nversionRange=\"[5,)\"\n";
        write(&mods.join("a.jar"), &[("META-INF/neoforge.mods.toml", needs.as_bytes())]);
        let all = |lv: &str| kinds(&scan(dir.path(), LoaderKind::NeoForge, "1.21.1"), "1.21.1", LoaderKind::NeoForge, lv);
        assert!(all("21.1.77").is_empty());
        let fabric = r#"{"schemaVersion":1,"id":"f","version":"1","depends":{"fabric-api":"*","fabricloader":">=0.16"}}"#;
        write(&mods.join("f.jar"), &[("fabric.mod.json", fabric.as_bytes())]);
        assert_eq!(all("21.1.77"), ["wrong_loader", "missing_dependency"]);
        let connector = "[[mods]]\nmodId=\"connectormod\"\nversion=\"2\"\n[[mods]]\nmodId=\"fabric_api\"\nversion=\"1\"\n";
        write(&mods.join("connector.jar"), &[("META-INF/neoforge.mods.toml", connector.as_bytes())]);
        assert!(all("21.1.77").is_empty());
    }
}
