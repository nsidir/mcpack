//! Is something kept in memory that should be gone? Compares two counts of live objects.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::{info, round, Blamer};
use crate::diagnose::Problem;
use crate::graph::Graph;

/// `histogram` of the agent: live objects per class, right after a full collection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Histogram {
    /// Set by the launcher when it was taken.
    pub taken_ms: u64,
    pub uptime_ms: u64,
    pub heap_max: i64,
    pub live_bytes: u64,
    pub threads: u64,
    pub classes: u64,
    /// class, instances, bytes, jar
    pub classes_seen: Vec<(String, u64, u64, Option<String>)>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Growth {
    pub class: String,
    pub mod_id: String,
    pub mod_name: String,
    pub instances: u64,
    pub more_instances: i64,
    pub kb: f64,
    pub more_kb: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ModMemory {
    pub id: String,
    pub name: String,
    pub mb: f64,
    pub more_mb: f64,
    /// Of everything live.
    pub pct: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LeakReport {
    /// Between the two counts.
    pub seconds: f64,
    pub live_mb: f64,
    pub more_mb: f64,
    pub heap_max_mb: f64,
    pub findings: Vec<Problem>,
    /// Memory of objects of each mod's own classes (what they point to counts for its own class).
    pub mods: Vec<ModMemory>,
    /// Classes with clearly more objects than before, mods first.
    pub grew: Vec<Growth>,
    /// Largest classes now.
    pub largest: Vec<Growth>,
}

/// Classes of which there should be one at a time, under their names on each loader.
const SINGLE: &[(&[&str], &str)] = &[
    (
        &["net.minecraft.client.multiplayer.ClientLevel", "net.minecraft.class_638", "net.minecraft.client.multiplayer.WorldClient", "net.minecraft.client.multiplayer.ClientWorld", "net.minecraft.client.world.ClientWorld"],
        "client worlds",
    ),
    (&["net.minecraft.client.server.IntegratedServer", "net.minecraft.class_1132", "net.minecraft.server.integrated.IntegratedServer"], "singleplayer servers"),
    (&["net.minecraft.client.player.LocalPlayer", "net.minecraft.class_746", "net.minecraft.client.entity.EntityPlayerSP", "net.minecraft.client.entity.player.ClientPlayerEntity"], "player objects"),
];

pub fn compare(before: Option<&Histogram>, now: &Histogram, g: &Graph) -> LeakReport {
    let blamer = Blamer::new(g);
    let old: HashMap<&str, (u64, u64)> = before.iter().flat_map(|b| &b.classes_seen).map(|(c, n, by, _)| (c.as_str(), (*n, *by))).collect();
    let mut rep = LeakReport {
        seconds: before.map_or(0.0, |b| now.taken_ms.saturating_sub(b.taken_ms) as f64 / 1e3),
        live_mb: round(now.live_bytes as f64 / 1048576.0, 1),
        more_mb: before.map_or(0.0, |b| round((now.live_bytes as f64 - b.live_bytes as f64) / 1048576.0, 1)),
        heap_max_mb: round(now.heap_max as f64 / 1048576.0, 0),
        ..Default::default()
    };
    let mut by_mod: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    let mut rows: Vec<Growth> = Vec::new();
    for (class, n, bytes, src) in now.classes_seen.iter().filter(|(c, ..)| !c.starts_with("dev.mcpack.agent.")) {
        let who = blamer.class(class, src.as_deref(), None);
        // A class the earlier (cut) list did not have is not evidence of growth.
        let (n0, b0) = old.get(class.as_str()).copied().unwrap_or((*n, *bytes));
        let e = by_mod.entry(who.clone()).or_default();
        e.0 += *bytes as f64;
        e.1 += *bytes as f64 - b0 as f64;
        rows.push(Growth {
            mod_name: blamer.name(&who),
            class: class.clone(),
            mod_id: who,
            instances: *n,
            more_instances: *n as i64 - n0 as i64,
            kb: round(*bytes as f64 / 1024.0, 1),
            more_kb: round((*bytes as f64 - b0 as f64) / 1024.0, 1),
        });
    }
    let mb = |b: f64| round(b / 1048576.0, 2);
    rep.mods = by_mod
        .into_iter()
        .map(|(id, (b, more))| ModMemory { name: blamer.name(&id), id, mb: mb(b), more_mb: mb(more), pct: round(100.0 * b / now.live_bytes.max(1) as f64, 1) })
        .collect();
    rep.mods.sort_by(|a, b| b.mb.total_cmp(&a.mb));
    rep.mods.truncate(25);
    rep.largest = rows.iter().take(20).cloned().collect();
    let mut grew: Vec<Growth> = rows
        .into_iter()
        .filter(|r| {
            let had = r.instances as i64 - r.more_instances;
            r.more_instances >= 50 && r.more_instances * 10 >= had && r.more_kb >= 8.0
        })
        .collect();
    grew.sort_by(|a, b| (Blamer::is_platform(&a.mod_id), b.more_kb).partial_cmp(&(Blamer::is_platform(&b.mod_id), a.more_kb)).expect("no NaN"));
    grew.truncate(40);

    for (names, what) in SINGLE {
        let n: u64 = now.classes_seen.iter().filter(|(c, ..)| names.contains(&c.as_str())).map(|(_, n, ..)| *n).sum();
        if n > 1 {
            rep.findings.push(
                Problem::warning("old_world_kept", format!("{n} {what} are in memory, but only one can be in use: something still holds on to a world you left"))
                    .suggest("a mod keeps a reference to the old world or player; the classes that grew below are the first suspects"),
            );
        }
    }
    let mut suspects: BTreeMap<String, (f64, String)> = BTreeMap::new();
    for g in grew.iter().filter(|g| !Blamer::is_platform(&g.mod_id)) {
        let e = suspects.entry(g.mod_id.clone()).or_insert((0.0, g.class.clone()));
        e.0 += g.more_kb;
    }
    let mut suspects: Vec<_> = suspects.into_iter().collect();
    suspects.sort_by(|a, b| b.1 .0.total_cmp(&a.1 .0));
    // Growth over seconds is usually just the game doing something; say how sure this is.
    let long = rep.seconds >= 300.0;
    for (id, (kb, class)) in suspects.into_iter().filter(|(_, (kb, _))| *kb >= 64.0).take(6) {
        let msg = format!("objects of {} grew by {:.1} MB in {:.0} s, mostly {class}", blamer.name(&id), kb / 1024.0, rep.seconds);
        let p = if long && kb >= 1024.0 { Problem::warning("growing_objects", msg) } else { info("growing_objects", msg) };
        rep.findings.push(p.mods(vec![id]).suggest("normal while exploring or loading; a leak if it keeps happening while you stand still"));
    }
    if before.is_none() {
        rep.findings.push(info("first_count", "first count of this session: run it again later to see what grew since".into()));
    } else if rep.findings.is_empty() {
        rep.findings.push(if rep.more_mb >= 32.0 {
            info(
                "shared_growth",
                format!("no mod's own objects grew in {:.0} s, but {:+.0} MB of Java, library and Minecraft objects are new", rep.seconds, rep.more_mb),
            )
            .suggest("loading a world or new chunks does this once; if every further check adds as much while you stand still, something collects them (a heap dump, agent method `heap_dump`, shows who holds them)")
        } else {
            info("no_leak", format!("nothing kept growing in {:.0} s ({:+.1} MB in total)", rep.seconds, rep.more_mb))
        });
    }
    rep.grew = grew;
    rep
}
