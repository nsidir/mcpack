//! Read every jar of an instance in parallel, timing each one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use serde::Serialize;

use super::classfile;
use super::data::{self, DataScan};
use super::source::Source;
use crate::check::{self, ModMeta};
use crate::meta::loader::LoaderKind;

/// Class name → stable 64-bit key (FNV-1a; names are not kept for the hundreds of thousands of classes).
pub fn class_key(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

#[derive(Debug, Default, Clone)]
pub struct ClassRef {
    /// How many classes of the jar mention it.
    pub count: u32,
    pub from: String,
    /// The first mention comes from a mixin.
    pub mixin: bool,
}

/// One jar (a mod file, or a jar bundled inside one).
#[derive(Debug, Default)]
pub struct Unit {
    /// `foo.jar` or `foo.jar!/META-INF/jars/bar.jar`.
    pub file: String,
    pub depth: u32,
    pub size: u64,
    /// Index of the unit this one is bundled in.
    pub parent: Option<usize>,
    pub metas: Vec<ModMeta>,
    pub classes: Vec<u64>,
    pub packages: BTreeSet<String>,
    pub refs: HashMap<String, ClassRef>,
    /// Ids named in classes that ask whether a mod is loaded: id → class.
    pub asks_for: BTreeMap<String, String>,
    /// `namespace` → (times, example id, class) from string constants.
    pub id_strings: BTreeMap<String, (u32, String, String)>,
    pub mixins: u32,
    pub coremod: bool,
    pub data: DataScan,
}

#[derive(Debug, Clone, Serialize)]
pub struct JarTiming {
    pub file: String,
    pub size: u64,
    pub entries: usize,
    /// When its worker started on it, since the start of the stage.
    pub start_ms: f64,
    pub ms: f64,
    pub worker: usize,
}

#[derive(Default)]
pub struct JarResult {
    pub units: Vec<Unit>,
    /// Metadata with nesting, for the dependency checks.
    pub meta: Option<ModMeta>,
    /// Uncompressed bytes by file extension.
    pub mix: BTreeMap<String, u64>,
    pub entries: usize,
    pub error: Option<String>,
}

pub fn extension(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() && e.len() <= 10 => e.to_ascii_lowercase(),
        _ => "other".into(),
    }
}

/// Everything one jar says, its bundled jars included.
pub fn scan_jar(bytes: &[u8], file: &str, loader: LoaderKind) -> JarResult {
    let mut out = JarResult { meta: check::read_jar_bytes(bytes, file, 0, loader).ok().flatten(), ..Default::default() };
    scan_unit(bytes, file, 0, None, loader, &mut out);
    out
}

fn scan_unit(bytes: &[u8], file: &str, depth: u32, parent: Option<usize>, loader: LoaderKind, out: &mut JarResult) {
    let mut zip = match zip::ZipArchive::new(Cursor::new(bytes)) {
        Ok(z) => z,
        Err(e) => {
            if depth == 0 {
                out.error = Some(format!("not a readable jar: {e}"));
            }
            return;
        }
    };
    let mut u = Unit { file: file.to_string(), depth, size: bytes.len() as u64, parent, ..Default::default() };
    // Depth 3 keeps `read_jar_bytes` from descending: bundled jars are units of their own.
    if let Ok(Some(mut m)) = check::read_jar_bytes(bytes, file, 3, loader) {
        let more = std::mem::take(&mut m.nested);
        u.metas.push(m);
        u.metas.extend(more);
    }
    let me = out.units.len();
    out.units.push(Unit::default());
    let mut nested: Vec<(String, Vec<u8>)> = Vec::new();
    let mut forge_mods = Vec::new();
    let mut buf = Vec::new();
    for i in 0..zip.len() {
        let Ok(mut f) = zip.by_index(i) else { continue };
        if f.is_dir() {
            continue;
        }
        let name = f.name().trim_start_matches('/').to_string();
        if depth == 0 {
            out.entries += 1;
            *out.mix.entry(extension(&name)).or_default() += f.size();
        }
        // Nothing useful is larger than this; it also bounds what a broken archive can make us read.
        const MAX: u64 = 256 << 20;
        let mut read = |f: &mut dyn Read| {
            buf.clear();
            f.take(MAX).read_to_end(&mut buf).is_ok()
        };
        if name.ends_with(".class") {
            // Multi-release copies would count everything twice.
            if name.starts_with("META-INF/") || name.ends_with("module-info.class") || !read(&mut f) {
                continue;
            }
            if let Some(c) = classfile::parse(&buf) {
                add_class(&mut u, c, &mut forge_mods);
            }
        } else if name.ends_with(".jar") && (name.starts_with("META-INF/jars/") || name.starts_with("META-INF/jarjar/") || name.starts_with("META-INF/libraries/")) {
            if depth < 3 && read(&mut f) {
                nested.push((name, buf.clone()));
            }
        } else if name == "META-INF/MANIFEST.MF" {
            if read(&mut f) {
                u.coremod = String::from_utf8_lossy(&buf).lines().any(|l| l.starts_with("FMLCorePlugin:"));
            }
        } else if name.starts_with("data/") || name.starts_with("assets/") {
            u.data.note(&name);
            if data::wants(&name) && read(&mut f) {
                u.data.add(&name, &buf);
            }
        }
    }
    legacy_metadata(&mut u, forge_mods, file);
    out.units[me] = u;
    for (name, b) in nested {
        scan_unit(&b, &format!("{file}!/{name}"), depth + 1, Some(me), loader, out);
    }
}

fn add_class(u: &mut Unit, c: classfile::ClassInfo, forge_mods: &mut Vec<classfile::ForgeMod>) {
    u.classes.push(class_key(&c.name));
    if let Some((p, _)) = c.name.rsplit_once('/') {
        if !u.packages.contains(p) {
            u.packages.insert(p.to_string());
        }
    }
    u.mixins += c.mixin as u32;
    for r in c.refs {
        let e = u.refs.entry(r).or_insert_with(|| ClassRef { count: 0, from: c.name.clone(), mixin: c.mixin });
        e.count += 1;
    }
    for s in c.strings {
        if data::is_id(&s) {
            let ns = data::namespace(&s).to_ascii_lowercase();
            let e = u.id_strings.entry(ns).or_insert_with(|| (0, s.clone(), c.name.clone()));
            e.0 += 1;
        } else if c.checks_mods && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
            u.asks_for.entry(s.to_ascii_lowercase()).or_insert_with(|| c.name.clone());
        }
    }
    forge_mods.extend(c.forge_mod);
}

/// Old Forge keeps the real dependencies (and, without mcmod.info, everything) in `@Mod`.
fn legacy_metadata(u: &mut Unit, found: Vec<classfile::ForgeMod>, file: &str) {
    let legacy = u.metas.iter().all(|m| m.platform == "legacyforge");
    if !legacy {
        return;
    }
    for f in found {
        // `@Mod("id")` without anything else is the modern form, described by mods.toml.
        if f.name.is_none() && f.version.is_none() && f.dependencies.is_none() && !u.metas.iter().any(|m| m.id == f.id) {
            continue;
        }
        let i = match u.metas.iter().position(|m| m.id.eq_ignore_ascii_case(&f.id)) {
            Some(i) => i,
            None => {
                u.metas.push(ModMeta { id: f.id.clone(), file: file.to_string(), platform: "legacyforge".into(), ..Default::default() });
                u.metas.len() - 1
            }
        };
        let m = &mut u.metas[i];
        if m.version.is_empty() || m.version.contains("${") {
            m.version = f.version.unwrap_or_default();
        }
        m.name = m.name.take().or(f.name);
        for (id, range, required) in classfile::forge_dependencies(f.dependencies.as_deref().unwrap_or("")) {
            let range = check::maven_range(&range);
            if required {
                m.optional.remove(&id);
                m.depends.insert(id, range);
            } else if !m.depends.contains_key(&id) {
                m.optional.insert(id, range);
            }
        }
    }
}

/// Workers to use: leave a core for the rest of the computer.
pub fn workers(jobs: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    cores.saturating_sub(1).clamp(1, 12).min(jobs.max(1))
}

/// Scan all mod jars, largest first so the workers finish together.
pub fn scan_mods(src: &Source, loader: LoaderKind) -> (Vec<(String, JarResult)>, Vec<JarTiming>, usize) {
    let mut jobs = src.mod_jars();
    jobs.sort_by_key(|f| std::cmp::Reverse(f.size));
    let n = workers(jobs.len());
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(String, JarResult, JarTiming)>> = Mutex::new(Vec::new());
    let started = Instant::now();
    std::thread::scope(|s| {
        for w in 0..n {
            let (jobs, next, done) = (&jobs, &next, &done);
            s.spawn(move || {
                let mut reader = src.reader();
                while let Some(f) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let t = Instant::now();
                    let start_ms = started.elapsed().as_secs_f64() * 1e3;
                    let name = f.rel.trim_start_matches("mods/").to_string();
                    let r = match reader.as_mut().map(|r| r.read(&f.rel)) {
                        Ok(Ok(b)) => scan_jar(&b, &name, loader),
                        Ok(Err(e)) => JarResult { error: Some(e.to_string()), ..Default::default() },
                        Err(e) => JarResult { error: Some(e.to_string()), ..Default::default() },
                    };
                    let timing = JarTiming { file: name.clone(), size: f.size, entries: r.entries, start_ms, ms: t.elapsed().as_secs_f64() * 1e3, worker: w };
                    done.lock().expect("scan results").push((name, r, timing));
                }
            });
        }
    });
    let mut v = done.into_inner().expect("scan results");
    v.sort_by(|a, b| a.0.cmp(&b.0));
    let mut results = Vec::with_capacity(v.len());
    let mut timings = Vec::with_capacity(v.len());
    for (name, r, t) in v {
        results.push((name, r));
        timings.push(t);
    }
    (results, timings, n)
}
