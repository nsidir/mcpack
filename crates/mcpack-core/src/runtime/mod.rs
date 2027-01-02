//! What a running (or the last) game spent its time and memory on, and which mod is behind it.
//!
//! The agent samples the JVM ([`raw`]) and leaves a recording in `<instance>/.mcpack/runtime`;
//! this module maps every sampled class to a mod with the mod graph and draws conclusions.

mod blame;
mod leaks;
mod raw;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::diagnose::{Diagnosis, Problem};
use crate::error::{Error, IoContext, Result};
use crate::graph::Graph;
pub use blame::Blamer;
pub use leaks::{compare, Histogram, LeakReport};
pub use raw::Recording;

/// Recordings of an instance's games, newest last.
pub fn recordings_dir(instance: &Path) -> PathBuf {
    instance.join(".mcpack").join("runtime")
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingInfo {
    pub file: String,
    pub started_ms: u64,
    /// session: recorded while playing; sample: a closer look on request.
    pub kind: &'static str,
    pub bytes: u64,
}

pub fn recordings(instance: &Path) -> Vec<RecordingInfo> {
    let mut v: Vec<RecordingInfo> = std::fs::read_dir(recordings_dir(instance))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let stem = file.strip_suffix(".json")?;
            let (kind, t) = match stem.strip_prefix("sample-") {
                Some(t) => ("sample", t),
                None => ("session", stem),
            };
            Some(RecordingInfo { started_ms: t.parse().ok()?, kind, bytes: e.metadata().map_or(0, |m| m.len()), file })
        })
        .collect();
    v.sort_by_key(|r| r.started_ms);
    v
}

pub fn load(path: &Path) -> Result<Recording> {
    let text = std::fs::read(path).ctx(path)?;
    serde_json::from_slice(&text).map_err(Error::from)
}

/// Save a sample next to the recordings, keeping the last few.
pub fn save_sample(instance: &Path, started_ms: u64, raw: &serde_json::Value) -> Result<PathBuf> {
    let dir = recordings_dir(instance);
    let p = dir.join(format!("sample-{started_ms}.json"));
    crate::util::write_atomic(&p, serde_json::to_string(raw)?.as_bytes())?;
    let old: Vec<RecordingInfo> = recordings(instance).into_iter().filter(|r| r.kind == "sample").collect();
    for r in old.iter().rev().skip(5) {
        let _ = std::fs::remove_file(dir.join(&r.file));
    }
    Ok(p)
}

// ------------------------------------------------------------------ report

#[derive(Debug, Clone, Default, Serialize)]
pub struct Share {
    pub id: String,
    pub name: String,
    pub ms: f64,
    pub pct: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Hot {
    /// `com.foo.Bar.tick`
    pub method: String,
    pub mod_id: String,
    pub mod_name: String,
    pub ms: f64,
    pub pct: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Wait {
    pub on: String,
    pub pct: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ThreadReport {
    pub name: String,
    /// Threads in this pool (names that differ only in their number are one row).
    pub count: usize,
    pub role: String,
    /// The mod whose thread it is, when it belongs to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub cpu_ms: f64,
    /// Of one CPU core, over the phase (a pool can exceed 100).
    pub core_pct: f64,
    /// Of all CPU time the game's threads used.
    pub share_pct: f64,
    pub alloc_mb: f64,
    /// Main threads only: how much of the time it was waiting rather than working.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_pct: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<Wait>,
    pub mods: Vec<Share>,
    pub hot: Vec<Hot>,
    /// The busiest threads of a pool.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<Share>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ModReport {
    pub id: String,
    pub name: String,
    pub ms: f64,
    /// Of all CPU time the game's threads used.
    pub pct: f64,
    /// Running the mod's own code.
    pub own_ms: f64,
    /// Game, loader or library code that the mod called.
    pub called_ms: f64,
    pub alloc_mb: f64,
    pub threads: Vec<Share>,
    pub hot: Vec<Hot>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PhaseReport {
    /// startup | menu | world | sample
    pub name: String,
    pub ms: f64,
    pub samples: u64,
    /// Average load of the game's threads in cores (1.0 = one core busy all the time).
    pub cores: f64,
    /// The same for everything that is not a Java thread: garbage collection, compiling, and the
    /// graphics driver's own threads.
    pub jvm_cores: f64,
    /// What this recording cost, in percent of one core (not part of the numbers below).
    pub recorder_pct: f64,
    pub threads: Vec<ThreadReport>,
    /// Mods, plus `minecraft`, `loader` and `java` for time no mod is behind.
    pub mods: Vec<ModReport>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MemoryReport {
    pub heap_max_mb: f64,
    pub heap_used_mb: f64,
    pub direct_mb: f64,
    pub gc_count: u64,
    pub gc_ms: u64,
    /// Of the time recorded.
    pub gc_pct: f64,
    pub gc: Vec<String>,
    pub loaded_classes: u64,
    /// steady | growing | tight | unknown
    pub trend: &'static str,
    /// Growth of what stays in memory after collections, while in a world.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub growth_mb_per_min: Option<f64>,
    pub detail: String,
}

/// Columns of equal length, for charts.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Timeline {
    pub t_ms: Vec<u64>,
    pub heap_mb: Vec<f64>,
    /// Heap left after the last collection.
    pub floor_mb: Vec<f64>,
    /// Garbage collection pauses since the previous point.
    pub gc_ms: Vec<u64>,
    /// Cores in use by the busiest threads: name → value per point.
    pub threads: Vec<(String, Vec<f64>)>,
    /// (t, phase, world | dimension)
    pub marks: Vec<(u64, String, String)>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub kind: String,
    pub file: String,
    pub started_ms: u64,
    pub length_ms: u64,
    /// The game ended normally (false: still running, or it crashed or was killed).
    pub closed: bool,
    pub java: String,
    pub cores: usize,
    /// The report in a few lines.
    pub text: String,
    pub findings: Vec<Problem>,
    pub phases: Vec<PhaseReport>,
    pub memory: MemoryReport,
    pub timeline: Timeline,
    pub recordings: Vec<RecordingInfo>,
    /// Problems in the latest log and crash report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<Diagnosis>,
}

impl Report {
    /// For an instance without a recording: only what its log says.
    pub fn from_log(log: Diagnosis) -> Report {
        let text = format!("no recording of this game (it was not played with this launcher's agent); from its log: {}\n", log.summary);
        Report { kind: "log".into(), closed: true, memory: MemoryReport { trend: "unknown", ..Default::default() }, text, log: Some(log), ..Default::default() }
    }
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// `Worker-Main-12` → `Worker-Main`.
fn pool(name: &str) -> &str {
    let t = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if t.len() == name.len() || t.trim_end_matches(['-', '#', ' ', '_', ':']).len() < 2 {
        return name;
    }
    t.trim_end_matches(['-', '#', ' ', '_', ':'])
}

fn role(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    match () {
        _ if n == "render thread" || n == "client thread" => "draws frames and runs the client",
        _ if n == "server thread" => "simulates the world (ticks)",
        _ if n == "main" => "starts the game",
        _ if n.starts_with("worker-main") || n.starts_with("worker-bootstrap") => "background work: loading, world generation, chunk meshes",
        _ if n.contains("chunk") && (n.contains("render") || n.contains("build") || n.contains("mesh")) => "builds chunk meshes",
        _ if n.starts_with("modloading") => "loads mods",
        _ if n.starts_with("io-worker") || n.contains("region") => "reads and writes the world",
        _ if n.contains("netty") => "network",
        _ if n.starts_with("sound") => "sound",
        _ if n.starts_with("forkjoinpool") => "shared background pool",
        _ => "",
    }
}

fn is_main(name: &str) -> bool {
    matches!(name, "Render thread" | "Client thread" | "Server thread")
}

#[derive(Default)]
struct Tally {
    own: f64,
    called: f64,
    alloc: f64,
    threads: BTreeMap<String, f64>,
    hot: HashMap<String, f64>,
}

fn shares(map: impl IntoIterator<Item = (String, f64)>, total: f64, name: &dyn Fn(&str) -> String, max: usize) -> Vec<Share> {
    let mut v: Vec<Share> = map
        .into_iter()
        .filter(|(_, ms)| *ms > 0.0)
        .map(|(id, ms)| Share { name: name(&id), id, ms: round(ms, 1), pct: round(100.0 * ms / total.max(1e-9), 1) })
        .collect();
    v.sort_by(|a, b| b.ms.total_cmp(&a.ms).then_with(|| a.id.cmp(&b.id)));
    v.truncate(max);
    v
}

fn phase(p: &raw::Phase, blamer: &mut Blamer) -> PhaseReport {
    blamer.enter(p);
    struct Group {
        count: usize,
        cpu: f64,
        alloc: f64,
        samples: u64,
        busy: u64,
        waits: BTreeMap<String, u64>,
        mods: HashMap<String, f64>,
        hot: HashMap<(String, String), f64>,
        starts: HashMap<String, f64>,
        members: Vec<(String, f64)>,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut of_thread: HashMap<u64, String> = HashMap::new();
    let mut total = 0.0;
    let mut recorder = 0.0;
    for t in &p.threads {
        if t.name.starts_with("mcpack-") {
            recorder += t.cpu_us as f64 / 1e3;
            continue;
        }
        let g = pool(&t.name).to_string();
        of_thread.insert(t.id, g.clone());
        let cpu = t.cpu_us as f64 / 1e3;
        total += cpu;
        let e = groups.entry(g).or_insert_with(|| Group {
            count: 0,
            cpu: 0.0,
            alloc: 0.0,
            samples: 0,
            busy: 0,
            waits: BTreeMap::new(),
            mods: HashMap::new(),
            hot: HashMap::new(),
            starts: HashMap::new(),
            members: vec![],
        });
        e.count += 1;
        e.cpu += cpu;
        e.alloc += t.alloc_kb as f64 / 1024.0;
        e.samples += t.samples;
        e.busy += t.busy;
        e.members.push((t.name.clone(), cpu));
        for (k, n) in &t.waits {
            *e.waits.entry(blamer.describe_wait(k)).or_default() += n;
        }
    }
    let mut mods: BTreeMap<String, Tally> = BTreeMap::new();
    for s in &p.stacks {
        let Some(gname) = of_thread.get(&s.0) else { continue };
        let ms = s.1 as f64 / 1e3;
        let mb = s.2 as f64 / 1024.0;
        let b = blamer.stack(&s.4);
        let t = mods.entry(b.who.clone()).or_default();
        if b.own { t.own += ms } else { t.called += ms }
        t.alloc += mb;
        *t.threads.entry(gname.clone()).or_default() += ms;
        *t.hot.entry(b.method.clone()).or_default() += ms;
        let g = groups.get_mut(gname).expect("group of a known thread");
        *g.mods.entry(b.who.clone()).or_default() += ms;
        *g.hot.entry((b.method, b.who)).or_default() += ms;
        *g.starts.entry(b.thread_owner).or_default() += ms;
    }
    let ms = p.ms.max(1) as f64;
    let name = |id: &str| blamer.name(id);
    let hot = |h: Vec<(String, String, f64)>, total: f64, max: usize| -> Vec<Hot> {
        let mut v: Vec<Hot> = h
            .into_iter()
            .map(|(method, id, x)| Hot { method, mod_name: name(&id), mod_id: id, ms: round(x, 1), pct: round(100.0 * x / total.max(1e-9), 1) })
            .collect();
        v.sort_by(|a, b| b.ms.total_cmp(&a.ms).then_with(|| a.method.cmp(&b.method)));
        v.truncate(max);
        v
    };
    let mut threads: Vec<ThreadReport> = groups
        .into_iter()
        .map(|(n, g)| {
            // A pool is a mod's when its threads start in that mod's code.
            let owner = g.starts.iter().max_by(|a, b| a.1.total_cmp(b.1)).filter(|(id, _)| !Blamer::is_platform(id)).map(|(id, _)| name(id));
            let waiting = (is_main(&n) && g.samples > 0).then(|| round(100.0 * (g.samples - g.busy.min(g.samples)) as f64 / g.samples as f64, 1));
            let mut waits: Vec<Wait> = g.waits.iter().map(|(on, c)| Wait { on: on.clone(), pct: round(100.0 * *c as f64 / g.samples.max(1) as f64, 1) }).collect();
            waits.sort_by(|a, b| b.pct.total_cmp(&a.pct));
            waits.truncate(4);
            waits.retain(|w| w.pct >= 1.0);
            ThreadReport {
                role: role(&n).into(),
                count: g.count,
                owner,
                cpu_ms: round(g.cpu, 1),
                core_pct: round(100.0 * g.cpu / ms, 1),
                share_pct: round(100.0 * g.cpu / total.max(1e-9), 1),
                alloc_mb: round(g.alloc, 1),
                waiting_pct: waiting,
                waits,
                mods: shares(g.mods, g.cpu, &name, 12),
                hot: hot(g.hot.into_iter().map(|((m, id), x)| (m, id, x)).collect(), g.cpu, 8),
                members: if g.count > 1 { shares(g.members, g.cpu, &|s| s.to_string(), 16) } else { vec![] },
                name: n,
            }
        })
        .collect();
    threads.sort_by(|a, b| b.cpu_ms.total_cmp(&a.cpu_ms));
    threads.retain(|t| t.cpu_ms >= 1.0);
    let mut mods: Vec<ModReport> = mods
        .into_iter()
        .map(|(id, t)| {
            let sum = t.own + t.called;
            ModReport {
                name: name(&id),
                ms: round(sum, 1),
                pct: round(100.0 * sum / total.max(1e-9), 1),
                own_ms: round(t.own, 1),
                called_ms: round(t.called, 1),
                alloc_mb: round(t.alloc, 1),
                threads: shares(t.threads, sum, &|s| s.to_string(), 6),
                hot: hot(t.hot.into_iter().map(|(m, x)| (m, id.clone(), x)).collect(), sum, 6),
                id,
            }
        })
        .collect();
    mods.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    mods.retain(|m| m.ms >= 1.0);
    PhaseReport {
        name: p.name.clone(),
        ms,
        samples: p.ticks,
        cores: round(total / ms, 2),
        jvm_cores: round((p.process_us as f64 / 1e3 - total - recorder).max(0.0) / ms, 2),
        recorder_pct: round(100.0 * recorder / ms, 1),
        threads,
        mods,
    }
}

fn timeline(r: &Recording) -> Timeline {
    let mb = |v: i64| if v < 0 { 0.0 } else { round(v as f64 / 1048576.0, 1) };
    let mut names: HashMap<u64, &str> = HashMap::new();
    for t in r.phases.iter().flat_map(|p| &p.threads).filter(|t| !t.name.starts_with("mcpack-")) {
        names.insert(t.id, pool(&t.name));
    }
    let mut total: BTreeMap<&str, u64> = BTreeMap::new();
    for p in &r.points {
        for (id, ms) in &p.cpu {
            if let Some(n) = id.parse().ok().and_then(|id: u64| names.get(&id)) {
                *total.entry(n).or_default() += ms;
            }
        }
    }
    let mut top: Vec<(&str, u64)> = total.into_iter().collect();
    top.sort_by_key(|(_, ms)| std::cmp::Reverse(*ms));
    top.truncate(6);
    let mut out = Timeline::default();
    let mut threads: Vec<(String, Vec<f64>)> = top.iter().map(|(n, _)| (n.to_string(), vec![])).collect();
    let mut last_t = r.points.first().map_or(0, |p| p.t);
    let mut last_gc = r.points.first().map_or(0, |p| p.gc_ms);
    for (i, p) in r.points.iter().enumerate() {
        let span = if i == 0 { r.points.get(1).map_or(1, |n| n.t.saturating_sub(p.t)) } else { p.t.saturating_sub(last_t) }.max(1) as f64;
        out.t_ms.push(p.t);
        out.heap_mb.push(mb(p.heap));
        out.floor_mb.push(mb(p.floor));
        out.gc_ms.push(p.gc_ms.saturating_sub(last_gc));
        for (n, v) in &mut threads {
            let ms: u64 = p.cpu.iter().filter(|(id, _)| id.parse().ok().and_then(|id: u64| names.get(&id)).is_some_and(|x| x == n)).map(|(_, ms)| *ms).sum();
            v.push(round(ms as f64 / span, 3));
        }
        last_t = p.t;
        last_gc = p.gc_ms;
    }
    out.threads = threads;
    out.marks = r.marks.iter().map(|m| (m.t, m.phase.clone(), m.place.clone().unwrap_or_default())).collect();
    out
}

/// Least-squares slope and fit (r²).
fn slope(points: &[(f64, f64)]) -> (f64, f64) {
    let n = points.len() as f64;
    let (mx, my) = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
    let sxx: f64 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let syy: f64 = points.iter().map(|p| (p.1 - my).powi(2)).sum();
    let sxy: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    if sxx <= 0.0 || syy <= 0.0 {
        return (0.0, 0.0);
    }
    (sxy / sxx, sxy * sxy / (sxx * syy))
}

/// Minutes in one stay in a world before its memory curve says anything.
const TREND_MINUTES: f64 = 5.0;

fn memory(r: &Recording) -> MemoryReport {
    let mb = |v: i64| round(v.max(0) as f64 / 1048576.0, 1);
    let m = &r.memory;
    let length = r.points.last().map_or(0, |p| p.t).max(1);
    let max = m.heap_max.max(1) as f64;
    let mut out = MemoryReport {
        heap_max_mb: mb(m.heap_max),
        heap_used_mb: mb(m.heap_used),
        direct_mb: mb(m.direct),
        gc_count: m.gc_count,
        gc_ms: m.gc_ms,
        gc_pct: round(100.0 * m.gc_ms as f64 / m.uptime_ms.max(length) as f64, 2),
        gc: m.collectors.clone(),
        loaded_classes: m.classes,
        trend: "unknown",
        ..Default::default()
    };
    // The longest uninterrupted stay in one world: loading and leaving worlds move memory for good reasons.
    let mut best: (u64, u64) = (0, 0);
    for (i, k) in r.marks.iter().enumerate() {
        let end = r.marks.get(i + 1).map_or(length, |n| n.t);
        if k.phase == "world" && end - k.t.min(end) > best.1 - best.0 {
            best = (k.t, end);
        }
    }
    // What stays after collections: the lowest heap seen in each half minute, once the world has settled.
    let from = best.0 + 60_000;
    let mut low: BTreeMap<u64, f64> = BTreeMap::new();
    for p in r.points.iter().filter(|p| p.t >= from && p.t <= best.1 && p.heap > 0) {
        let e = low.entry(p.t / 30_000).or_insert(f64::MAX);
        *e = e.min(p.heap as f64 / 1048576.0);
    }
    let pts: Vec<(f64, f64)> = low.into_iter().map(|(k, v)| (k as f64 / 2.0, v)).collect();
    let minutes = pts.last().map_or(0.0, |l| l.0 - pts[0].0);
    if minutes < TREND_MINUTES || pts.len() < 6 {
        out.detail = format!("not enough time in one world to judge memory growth ({:.0} of {TREND_MINUTES:.0} minutes)", minutes.max(0.0));
        return out;
    }
    // A young collection does not clean everything, so the curve between big collections is a saw:
    // compare the lowest points of thirds as well as the trend line.
    let (k, fit) = slope(&pts);
    let third = pts.len() / 3;
    let lowest = |s: &[(f64, f64)]| s.iter().map(|p| p.1).fold(f64::MAX, f64::min);
    let (a, b, c) = (lowest(&pts[..third]), lowest(&pts[third..2 * third]), lowest(&pts[2 * third..]));
    out.growth_mb_per_min = Some(round(k, 2));
    let grew = c - a;
    let max_mb = max / 1048576.0;
    if a < b && b < c && fit > 0.5 && grew > max_mb * 0.03 && grew > 50.0 {
        out.trend = "growing";
        let left = (max_mb - c) / k.max(1e-6);
        out.detail = format!("what stays in memory grew from {a:.0} to {c:.0} MB in {minutes:.0} minutes (about {k:.0} MB a minute); at this rate it is full in {left:.0} minutes");
    } else if c > max_mb * 0.85 {
        out.trend = "tight";
        out.detail = format!("{c:.0} of {max_mb:.0} MB stay in use even after collections");
    } else {
        out.trend = "steady";
        out.detail = format!("between {:.0} and {:.0} MB stay in use after collections; no steady growth in {minutes:.0} minutes", a.min(b).min(c), a.max(b).max(c));
    }
    out
}

fn info(kind: &str, message: String) -> Problem {
    Problem { severity: "info".into(), ..Problem::warning(kind, message) }
}

fn phase_words(name: &str) -> &'static str {
    match name {
        "startup" => "while starting",
        "menu" => "in the menus",
        "world" => "in the world",
        _ => "during the sample",
    }
}

fn findings(rep: &Report, r: &Recording) -> Vec<Problem> {
    let mut out = Vec::new();
    for p in &rep.phases {
        if p.ms < 3000.0 {
            continue;
        }
        let when = phase_words(&p.name);
        for t in &p.threads {
            let top: Vec<&Share> = t.mods.iter().filter(|m| !Blamer::is_platform(&m.id) && m.pct >= 5.0).take(3).collect();
            let who = top.iter().map(|m| format!("{} {:.0}%", m.name, m.pct)).collect::<Vec<_>>().join(", ");
            let who = if who.is_empty() { "mostly the game itself".to_string() } else { format!("mods: {who}") };
            if p.name != "startup" && is_main(&t.name) && t.core_pct >= 90.0 {
                let effect = if t.name == "Server thread" { "the world lags when it cannot finish a tick in time" } else { "it limits the frame rate" };
                out.push(
                    Problem::warning("busy_thread", format!("{} is busy {:.0}% of the time {when}; {effect} ({who})", t.name, t.core_pct.min(100.0)))
                        .mods(top.iter().map(|m| m.id.clone()).collect())
                        .evidence(t.hot.first().map(|h| format!("most time in {} ({:.0}%)", h.method, h.pct)).unwrap_or_default()),
                );
            }
            if p.name != "startup" && (t.name == "Render thread" || t.name == "Client thread") {
                if let Some(w) = t.waiting_pct.filter(|w| *w >= 50.0) {
                    let on = t.waits.first().map(|x| format!(" (mostly in {})", x.on)).unwrap_or_default();
                    out.push(info("render_waits", format!("{} waits {w:.0}% of the time {when}{on}: the frame limit or the graphics card sets the pace, not the mods", t.name)));
                }
            }
            for m in &t.mods {
                if p.name != "startup" && is_main(&t.name) && !Blamer::is_platform(&m.id) && m.pct >= 25.0 && t.core_pct >= 30.0 {
                    let hot = t.hot.iter().find(|h| h.mod_id == m.id).map(|h| format!(", mostly {}", h.method)).unwrap_or_default();
                    let msg = format!("{} is behind {:.0}% of the work on {} {when}{hot}", m.name, m.pct, t.name);
                    // Menus include the wait for a world, where a mod may do its one-time work.
                    let p = if p.name == "menu" { info("heavy_mod", msg) } else { Problem::warning("heavy_mod", msg) };
                    out.push(p.mods(vec![m.id.clone()]));
                }
            }
            if t.count >= 60 {
                let by = t.owner.as_ref().map(|o| format!(" by {o}")).unwrap_or_default();
                out.push(Problem::warning("many_threads", format!("{} threads named “{}” were started{by} {when}; threads that are never reused or stopped waste memory", t.count, t.name)));
            }
        }
        if p.name == "startup" {
            let top: Vec<&ModReport> = p.mods.iter().filter(|m| !Blamer::is_platform(&m.id)).take(5).collect();
            if !top.is_empty() {
                let text = top.iter().map(|m| format!("{} {:.1} s", m.name, m.ms / 1e3)).collect::<Vec<_>>().join(", ");
                out.push(info("slow_start", format!("Starting took {:.0} s; the mods that used the most CPU time: {text}", p.ms / 1e3)).mods(top.iter().map(|m| m.id.clone()).collect()));
            }
        }
    }
    let m = &rep.memory;
    if m.gc_pct >= 8.0 {
        out.push(
            Problem::warning("gc_pressure", format!("the game stood still for garbage collection {:.0}% of the time ({} collections, {:.1} s)", m.gc_pct, m.gc_count, m.gc_ms as f64 / 1e3))
                .suggest("give the game more memory (pack_set path=jvm.memory) or remove what allocates the most"),
        );
    }
    match m.trend {
        "growing" => out.push(
            Problem::warning("memory_growing", format!("possible memory leak: {}", m.detail)).suggest("run memory_check while playing to see which mod's objects keep increasing"),
        ),
        "tight" => out.push(Problem::warning("memory_tight", m.detail.clone()).suggest("give the game more memory (pack_set path=jvm.memory)")),
        _ => {}
    }
    if rep.kind == "session" && !rep.closed && r.saved_ms + 120_000 < crate::util::now_millis() {
        out.push(info("not_closed", "the game did not shut down normally (crash, or closed by force); the last seconds are missing".into()));
    }
    out.sort_by_key(|p| (p.severity != "error", p.severity != "warning"));
    out
}

fn text(r: &Report) -> String {
    use std::fmt::Write;
    let mut o = String::new();
    let _ = writeln!(o, "{:.1} minutes recorded, Java {}, {} CPU threads", r.length_ms as f64 / 60e3, r.java, r.cores);
    for p in &r.phases {
        let _ = writeln!(o, "\n{} ({:.0} s, {:.1} cores busy)", p.name, p.ms / 1e3, p.cores);
        for t in p.threads.iter().take(6) {
            let mods = t.mods.iter().take(4).map(|m| format!("{} {:.0}%", m.name, m.pct)).collect::<Vec<_>>().join(", ");
            let n = if t.count > 1 { format!(" ×{}", t.count) } else { String::new() };
            let _ = writeln!(o, "  {}{n}: {:.0}% of a core — {mods}", t.name, t.core_pct);
        }
        let mods = p.mods.iter().take(8).map(|m| format!("{} {:.1}%", m.name, m.pct)).collect::<Vec<_>>().join(", ");
        let _ = writeln!(o, "  by mod: {mods}");
    }
    let m = &r.memory;
    let _ = writeln!(o, "\nmemory: {:.0} of {:.0} MB used, {} collections ({:.1} s), {}: {}", m.heap_used_mb, m.heap_max_mb, m.gc_count, m.gc_ms as f64 / 1e3, m.trend, m.detail);
    for f in &r.findings {
        let _ = writeln!(o, "{}: {}", f.severity, f.message);
    }
    o
}

/// Turn a recording into a report, using the graph to say whose code each class is.
pub fn analyze(r: &Recording, graph: &Graph, kind: &str, file: &str) -> Report {
    let mut blamer = Blamer::new(graph);
    let mut rep = Report {
        kind: kind.into(),
        file: file.into(),
        started_ms: r.started_ms,
        length_ms: r.saved_ms.saturating_sub(r.started_ms),
        closed: r.closed || kind == "sample",
        java: r.java.clone(),
        cores: r.cores,
        phases: ["startup", "menu", "world", "sample"]
            .iter()
            .flat_map(|n| r.phases.iter().filter(move |p| p.ticks > 0 && p.name == *n))
            .map(|p| phase(p, &mut blamer))
            .collect(),
        memory: memory(r),
        timeline: timeline(r),
        ..Default::default()
    };
    rep.findings = findings(&rep, r);
    rep.text = text(&rep);
    rep
}

/// Collapsed stacks (`a;b;c 12`), for flame graph viewers such as speedscope.
pub fn folded(r: &Recording) -> String {
    use std::fmt::Write;
    let mut o = String::new();
    for p in &r.phases {
        let names: HashMap<u64, &str> = p.threads.iter().map(|t| (t.id, t.name.as_str())).collect();
        for s in &p.stacks {
            let frames: Vec<String> = s.4.iter().rev().filter_map(|f| p.frame(*f)).map(|f| format!("{}.{}", f.class, f.method)).collect();
            let _ = writeln!(o, "{};{};{} {}", p.name, names.get(&s.0).copied().unwrap_or("?").replace(';', ","), frames.join(";"), s.1.max(1));
        }
    }
    o
}

/// Load per thread and memory over time as a Chrome trace (chrome://tracing, Perfetto).
pub fn trace(rep: &Report) -> String {
    use serde_json::json;
    let t = &rep.timeline;
    let mut ev = Vec::new();
    for (i, at) in t.t_ms.iter().enumerate() {
        let ts = at * 1000;
        ev.push(json!({"ph": "C", "pid": 1, "name": "memory (MB)", "ts": ts, "args": {"heap": t.heap_mb[i], "after GC": t.floor_mb[i]}}));
        for (n, v) in &t.threads {
            ev.push(json!({"ph": "C", "pid": 1, "name": n, "ts": ts, "args": {"cores": v[i]}}));
        }
    }
    for (i, (at, phase, place)) in t.marks.iter().enumerate() {
        let end = t.marks.get(i + 1).map_or(rep.length_ms, |m| m.0);
        ev.push(json!({"ph": "X", "pid": 1, "tid": 1, "name": phase, "ts": at * 1000, "dur": end.saturating_sub(*at) * 1000, "args": {"place": place}}));
    }
    json!({"traceEvents": ev}).to_string()
}

#[cfg(test)]
mod tests;
