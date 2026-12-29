use serde_json::json;

use super::*;
use crate::graph::Node;

fn graph() -> Graph {
    let node = |id: &str, name: &str, file: &str| Node { id: id.into(), name: name.into(), kind: "mod".into(), file: file.into(), ..Default::default() };
    Graph {
        nodes: vec![node("create", "Create", "create-1.0.jar"), node("jei", "JEI", "jei.jar"), node("sodium", "Sodium", "sodium+x.jar")],
        packages: [("mezz/jei".to_string(), "jei".to_string())].into(),
        ..Default::default()
    }
}

/// Frames: class, method, source, module as text.
fn recording(phase: &str, ms: u64, threads: serde_json::Value, frames: &[(&str, &str, Option<&str>, Option<&str>)], stacks: serde_json::Value) -> Recording {
    let mut strings: Vec<String> = vec![];
    let mut s = |t: Option<&str>| match t {
        None => -1,
        Some(t) => {
            strings.push(t.into());
            strings.len() as i64 - 1
        }
    };
    let f: Vec<_> = frames.iter().map(|(c, m, src, md)| json!([s(Some(c)), s(Some(m)), s(*src), s(*md)])).collect();
    serde_json::from_value(json!({
        "java": "21", "cores": 8, "started_ms": 1000, "saved_ms": 1000 + ms, "closed": true,
        "memory": {"heap_max": 4294967296u64, "heap_used": 1073741824u64},
        "phases": [{"name": phase, "ms": ms, "ticks": 10, "process_us": 9_500_000, "threads": threads, "stacks": stacks, "frames": f, "strings": strings}],
    }))
    .unwrap()
}

#[test]
fn charges_each_stack_to_the_right_mod() {
    let frames = [
        ("java.util.HashMap", "get", None, Some("java.base")),                                              // 0
        ("com.simibubi.create.Belt", "tick", Some("union:/C:/my%20pack/mods/create-1.0.jar%23123!/"), None), // 1
        ("net.minecraft.world.level.Level", "tick", None, Some("minecraft")),                               // 2
        ("net.minecraft.client.Minecraft", "wrapOperation$abc000$sodium$render", None, None),               // 3
        ("net.minecraft.client.Minecraft", "handler$abc000$jei$onTick", None, None),                        // 4
        ("org.lwjgl.opengl.GL11C", "nglDrawElements", None, None),                                          // 5
        ("mezz.jei.gui.Overlay", "draw", None, None),                                                       // 6
        ("java.lang.Thread", "run", None, None),                                                            // 7
    ];
    let threads = json!([
        {"id": 1, "name": "Render thread", "cpu_us": 8_000_000, "samples": 100, "busy": 95},
        {"id": 2, "name": "Worker-Main-1", "cpu_us": 500_000, "samples": 9, "busy": 9},
        {"id": 3, "name": "Worker-Main-2", "cpu_us": 500_000, "samples": 9, "busy": 9},
        {"id": 4, "name": "mcpack-recorder", "cpu_us": 200_000}
    ]);
    let stacks = json!([
        [1, 3_000_000, 0, 10, [0, 1, 2, 7]], // Java called by Create: Create's own work
        [1, 1_000_000, 0, 10, [2, 1, 7]],    // Minecraft called by Create
        [1, 1_000_000, 0, 10, [2, 3, 7]],    // Minecraft inside Sodium's wrapper: still Minecraft
        [1, 1_000_000, 0, 10, [0, 4, 2, 7]], // JEI's mixin
        [1, 1_000_000, 0, 10, [5, 6, 2, 7]], // the driver, called by JEI
        [2, 500_000, 1024, 9, [6, 7]],
        [3, 500_000, 1024, 9, [6, 7]],
    ]);
    let rep = analyze(&recording("world", 10_000, threads, &frames, stacks), &graph(), "session", "x.json");
    let p = &rep.phases[0];
    let ms = |id: &str| p.mods.iter().find(|m| m.id == id).map_or(0.0, |m| m.ms);
    assert_eq!((ms("create"), ms("jei"), ms("minecraft"), ms("graphics"), ms("sodium")), (4000.0, 2000.0, 1000.0, 1000.0, 0.0));
    let create = p.mods.iter().find(|m| m.id == "create").unwrap();
    assert_eq!((create.own_ms, create.called_ms), (3000.0, 1000.0));
    assert_eq!(p.threads[0].name, "Render thread");
    assert_eq!(p.threads[0].core_pct, 80.0);
    let pool = &p.threads[1];
    assert_eq!((pool.name.as_str(), pool.count, pool.owner.as_deref(), pool.alloc_mb), ("Worker-Main", 2, Some("JEI"), 0.0));
    assert!(p.threads.iter().flat_map(|t| &t.hot).any(|h| h.method == "mezz.jei.gui.Overlay.draw → glDrawElements"));
    // 9.5 s process − 9 s game threads − 0.2 s recorder
    assert_eq!((p.jvm_cores, p.recorder_pct), (0.03, 2.0));
    assert!(rep.findings.iter().any(|f| f.kind == "heavy_mod" && f.mods == ["create"]), "{:#?}", rep.findings);
    assert!(rep.text.contains("Render thread"));
}

fn with_memory(curve: impl Fn(f64) -> f64, minutes: u64) -> Report {
    let mut r = recording("world", minutes * 60_000, json!([]), &[], json!([]));
    r.marks = serde_json::from_value(json!([{"t": 0, "phase": "startup"}, {"t": 30_000, "phase": "world", "place": "w|overworld"}])).unwrap();
    r.points = (0..minutes * 30)
        .map(|i| {
            let m = i as f64 / 30.0;
            // Saw tooth of garbage on top of what stays.
            let heap = curve(m) + (i % 10) as f64 * 80.0;
            serde_json::from_value(json!({"t": i * 2000, "heap": (heap * 1048576.0) as u64, "floor": 0})).unwrap()
        })
        .collect();
    analyze(&r, &graph(), "session", "x")
}

#[test]
fn tells_a_leak_from_a_saw_tooth() {
    let steady = with_memory(|_| 1500.0, 20);
    assert_eq!(steady.memory.trend, "steady", "{}", steady.memory.detail);
    let leak = with_memory(|m| 1200.0 + 40.0 * m, 20);
    assert_eq!(leak.memory.trend, "growing", "{}", leak.memory.detail);
    assert!((leak.memory.growth_mb_per_min.unwrap() - 40.0).abs() < 3.0);
    assert!(leak.findings.iter().any(|f| f.kind == "memory_growing"));
    // A cache that fills up and stops is not a leak.
    assert_eq!(with_memory(|m| 1200.0 + 60.0 * m.min(6.0), 24).memory.trend, "steady");
    assert_eq!(with_memory(|_| 3700.0, 20).memory.trend, "tight");
    assert_eq!(with_memory(|_| 1000.0, 4).memory.trend, "unknown");
}

#[test]
fn compares_live_objects() {
    let h = |t: u64, belts: u64, worlds: u64| -> Histogram {
        serde_json::from_value(json!({
            "taken_ms": t, "heap_max": 4294967296u64, "live_bytes": 500_000_000 + belts * 100,
            "classes_seen": [
                ["[B", 1000, 300_000_000, null],
                ["com.simibubi.create.Belt", belts, belts * 100, "file:/p/mods/create-1.0.jar"],
                ["net.minecraft.client.multiplayer.ClientLevel", worlds, worlds * 500, null]
            ]
        }))
        .unwrap()
    };
    let r = compare(Some(&h(0, 1000, 1)), &h(600_000, 50_000, 3), &graph());
    assert_eq!(r.grew[0].mod_id, "create");
    assert_eq!(r.grew[0].more_instances, 49_000);
    assert!(r.findings.iter().any(|f| f.kind == "old_world_kept"));
    assert!(r.findings.iter().any(|f| f.kind == "growing_objects" && f.severity == "warning" && f.mods == ["create"]));
    let same = compare(Some(&h(0, 1000, 1)), &h(600_000, 1000, 1), &graph());
    assert_eq!(same.findings[0].kind, "no_leak");
    assert_eq!(compare(None, &h(0, 1, 1), &graph()).findings[0].kind, "first_count");
}

#[test]
fn recordings_are_listed_and_pruned() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(recordings_dir(t.path())).unwrap();
    std::fs::write(recordings_dir(t.path()).join("5.json"), "{}").unwrap();
    std::fs::write(recordings_dir(t.path()).join("junk.txt"), "").unwrap();
    for i in 1..9 {
        save_sample(t.path(), i, &json!({})).unwrap();
    }
    let l = recordings(t.path());
    assert_eq!(l.iter().filter(|r| r.kind == "sample").map(|r| r.started_ms).collect::<Vec<_>>(), [4, 5, 6, 7, 8]);
    assert!(l.iter().any(|r| r.kind == "session" && r.file == "5.json"));
}
