use std::io::Write;

use super::classfile::testing::class;
use super::*;

/// A jar (or data pack) from (path, bytes).
fn jar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (n, b) in files {
        z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b).unwrap();
    }
    z.finish().unwrap().into_inner()
}

fn put(root: &std::path::Path, rel: &str, b: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}

fn graph(root: &std::path::Path) -> Graph {
    build(&Source::open(root).unwrap()).unwrap()
}

fn edge<'a>(g: &'a Graph, from: &str, to: &str, kind: &str) -> Option<&'a Edge> {
    g.edges.iter().find(|e| e.from == from && e.to == to && e.kind == kind)
}

fn fabric_pack() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let lib = jar(&[
        ("fabric.mod.json", br#"{"id":"gearlib","version":"1.0","name":"Gear Lib"}"#),
        ("g/lib/Api.class", &class("g/lib/Api", &[], &[], &[], None)),
    ]);
    let inner = jar(&[("fabric.mod.json", br#"{"id":"tiny","version":"1"}"#), ("t/Tiny.class", &class("t/Tiny", &[], &[], &[], None))]);
    let press = jar(&[
        ("fabric.mod.json", br#"{"id":"press","version":"2.0","name":"Press","depends":{"gearlib":">=1","minecraft":"1.21.1"},"suggests":{"cooker":"*","absent":"*"}}"#),
        ("p/Main.class", &class("p/Main", &["g/lib/Api", "t/Tiny"], &["cooker"], &["isModLoaded"], None)),
        ("p/mixin/CookerMixin.class", &class("p/mixin/CookerMixin", &["c/Oven"], &[], &["Lorg/spongepowered/asm/mixin/Mixin;"], None)),
        ("assets/press/lang/en_us.json", br#"{"item.press.plate":"Plate","block.press.press":"Press"}"#),
        ("data/press/recipe/plate.json", br#"{"type":"press:pressing","ingredient":"minecraft:iron_ingot","result":{"id":"press:plate"}}"#),
        ("data/press/recipe/pan.json", br#"{"type":"minecraft:crafting_shaped","fabric:load_conditions":[{"condition":"fabric:all_mods_loaded","values":["cooker"]}],"key":{"p":"press:plate"},"result":{"id":"cooker:pan"}}"#),
        ("data/press/recipe/lost.json", br#"{"type":"minecraft:crafting_shapeless","ingredients":["ghost:dust"],"result":{"id":"press:plate"}}"#),
        ("data/cooker/tags/item/pans.json", br#"{"values":["press:plate"]}"#),
        ("META-INF/jars/tiny-1.0.jar", &inner),
    ]);
    let cooker = jar(&[
        ("fabric.mod.json", br#"{"id":"cooker","version":"1.0","name":"Cooker","breaks":{"press":"<1"}}"#),
        ("c/Oven.class", &class("c/Oven", &[], &[], &[], None)),
        ("assets/cooker/lang/en_us.json", br#"{"item.cooker.pan":"Pan"}"#),
        ("data/cooker/recipe/pan.json", br#"{"type":"press:pressing","ingredient":"minecraft:iron_ingot","result":{"id":"cooker:pan"}}"#),
    ]);
    let alone = jar(&[("fabric.mod.json", br#"{"id":"alone","version":"1.0","name":"Alone"}"#), ("assets/alone/lang/en_us.json", br#"{"item.alone.x":"X"}"#)]);
    let unused = jar(&[("fabric.mod.json", br#"{"id":"dustylib","version":"1.0","name":"Dusty Lib"}"#)]);
    for (n, b) in [("gearlib.jar", lib), ("press.jar", press), ("cooker.jar", cooker), ("alone.jar", alone), ("dusty.jar", unused)] {
        put(t.path(), &format!("mods/{n}"), &b);
    }
    put(t.path(), "mmc-pack.json", br#"{"components":[{"uid":"net.minecraft","version":"1.21.1"},{"uid":"net.fabricmc.fabric-loader","version":"0.16.0"}]}"#);
    put(t.path(), "config/cooker-common.toml", b"# alone:x is only a comment\nblocked = [\"press:plate\", \"minecraft:stick\"]\n");
    put(t.path(), "config/oldmod.cfg", b"x=1");
    put(t.path(), "kubejs/server_scripts/tweaks.js", b"ServerEvents.recipes(e => { e.remove({mod: 'cooker'}); e.shapeless('press:plate', ['minecraft:dirt']) })");
    put(t.path(), "kubejs/data/cooker/recipe/pan.json", br#"{"type":"minecraft:crafting_shapeless","ingredients":["alone:x"],"result":{"id":"cooker:pan"}}"#);
    t
}

#[test]
fn finds_every_kind_of_relation() {
    let t = fabric_pack();
    let g = graph(t.path());
    assert_eq!((g.source.minecraft.as_deref(), g.source.loader), (Some("1.21.1"), Some(LoaderKind::Fabric)));
    assert_eq!((g.summary.mods, g.summary.bundled, g.summary.scripts), (5, 1, 2));
    let has = |a: &str, b: &str, k: &str| assert!(edge(&g, a, b, k).is_some(), "{a} -{k}-> {b} missing: {:#?}", g.edges.iter().map(|e| (&e.from, e.kind, &e.to)).collect::<Vec<_>>());
    has("press", "gearlib", "requires");
    has("press", "cooker", "optional");
    has("cooker", "press", "incompatible");
    has("press", "cooker", "makes");
    has("cooker", "press", "machines");
    has("press", "cooker", "tags");
    has("press", "cooker", "loads_with");
    has("press", "gearlib", "code");
    has("press", "tiny", "bundles");
    has("cooker", "press", "config");
    has("kubejs/server_scripts/tweaks.js", "cooker", "script");
    has("kubejs/server_scripts/tweaks.js", "press", "script");
    has("kubejs", "cooker", "script");
    has("kubejs", "alone", "materials");
    has("press", "minecraft", "materials");
    // Only a comment names `alone`, and bundled code is the mod's own.
    assert!(edge(&g, "cooker", "alone", "config").is_none());
    assert!(edge(&g, "press", "tiny", "code").is_none());
    let mixes = edge(&g, "press", "cooker", "code").unwrap();
    assert!(mixes.evidence.iter().any(|e| e.what == "mixin") && mixes.evidence.iter().any(|e| e.what == "string"));
    assert_eq!(edge(&g, "press", "gearlib", "requires").unwrap().versions.as_deref(), Some(">=1"));
}

#[test]
fn says_whether_a_mod_is_used() {
    let t = fabric_pack();
    let g = graph(t.path());
    let u = |id: &str| usage::of(&g, g.find(id).unwrap(), 5);
    assert_eq!(u("gearlib").verdict, "required");
    assert_eq!(u("gearlib").breaks, ["press"]);
    assert_eq!(u("cooker").verdict, "used");
    assert_eq!(u("Alone").verdict, "used"); // by the KubeJS data
    assert_eq!(u("dustylib").verdict, "unused");
    assert_eq!(u("press").frees, ["gearlib"]);
    let order: Vec<_> = usage::all(&g).into_iter().map(|u| u.id).collect();
    assert_eq!(order[0], "dustylib");
}

#[test]
fn reports_issues_and_insights() {
    let t = fabric_pack();
    let g = graph(t.path());
    let has = |list: &[Problem], kind: &str, text: &str| assert!(list.iter().any(|p| p.kind == kind && (p.message.contains(text) || p.files.iter().any(|f| f.contains(text)))), "{kind} {text}: {list:#?}");
    has(&g.issues, "missing_content", "ghost");
    assert!(!g.issues.iter().any(|p| p.severity == "error"), "{:#?}", g.issues);
    has(&g.insights, "unused_library", "Dusty Lib");
    has(&g.insights, "optional_missing", "absent");
    has(&g.insights, "orphan_config", "oldmod.cfg");
    has(&g.insights, "patches_mods", "Press → Cooker");
}

/// The kind of pack in the wild: Forge 1.12.2 in a zip, dependencies in `@Mod`, `.cfg` and ZenScript.
#[test]
fn reads_an_old_forge_pack_from_a_zip() {
    let baubles = jar(&[("mcmod.info", br#"[{"modid":"baubles","name":"Baubles","version":"1.5"}]"#), ("b/B.class", &class("b/B", &[], &[], &[], None))]);
    let magic = jar(&[
        ("mcmod.info", br#"[{"modid":"magic","name":"Magic","version":"${version}"}]"#),
        ("m/M.class", &class("m/M", &["b/B"], &["jei"], &["isModLoaded"], Some(&[("modid", "magic"), ("version", "3.1"), ("dependencies", "required-after:baubles@[1.5,);after:jei")]))),
        ("assets/magic/recipes/ring.json", br##"{"type":"minecraft:crafting_shaped","key":{"#":{"item":"baubles:ring"}},"result":{"item":"magic:Ring","data":0}}"##),
        ("assets/magic/lang/en_us.lang", b"item.magic.ring.name=Ring\n"),
    ]);
    // No mcmod.info at all: only the annotation names it.
    let jei = jar(&[("j/J.class", &class("j/J", &[], &[], &[], Some(&[("modid", "jei"), ("name", "Just Enough Items"), ("version", "4.16")])))]);
    let pack = jar(&[
        ("Old Pack/instance.json", br#"{"id":"1.12.2","launcher":{"name":"Old Pack","loaderVersion":{"type":"Forge","version":"14.23.5.2860"}}}"#),
        ("Old Pack/mods/baubles.jar", &baubles),
        ("Old Pack/mods/1.12.2/magic.jar", &magic),
        ("Old Pack/mods/jei.jar", &jei),
        ("Old Pack/config/magic.cfg", b"lists {\n    S:blacklist <\n        baubles:ring\n     >\n}\n"),
        ("Old Pack/scripts/fix.zs", b"recipes.remove(<magic:ring>);\n"),
        ("Old Pack/saves/w/region/r.0.0.mca", b"ignored"),
    ]);
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "OldPack.zip", &pack);
    let g = graph(&t.path().join("OldPack.zip"));
    assert_eq!((g.source.kind.as_str(), g.source.name.as_str(), g.source.loader), ("archive", "Old Pack", Some(LoaderKind::Forge)));
    assert_eq!(g.summary.mods, 3);
    assert_eq!(g.node("magic").unwrap().version, "3.1");
    assert_eq!(g.node("jei").unwrap().name, "Just Enough Items");
    for (a, b, k) in [
        ("magic", "baubles", "requires"),
        ("magic", "jei", "optional"),
        ("magic", "baubles", "code"),
        ("magic", "jei", "code"),
        ("magic", "baubles", "materials"),
        ("magic", "baubles", "config"),
        ("scripts/fix.zs", "magic", "script"),
    ] {
        assert!(edge(&g, a, b, k).is_some(), "{a} -{k}-> {b}");
    }
}

#[test]
fn a_mods_folder_can_be_picked_directly() {
    let t = fabric_pack();
    let g = graph(&t.path().join("mods"));
    assert_eq!(g.summary.mods, 5);
    assert!(Source::open(&t.path().join("config")).is_err());
}

#[test]
fn searches_items_recipes_and_tags() {
    let t = fabric_pack();
    let g = graph(t.path());
    let hits = usage::search(&g, "press:plate", 40);
    let has = |what: &str, owner: &str, how: &str| hits.iter().any(|h| h.what == what && h.owner == owner && h.how == how);
    assert_eq!((hits[0].what, hits[0].owner.as_str()), ("item", "press"));
    assert!(has("recipe", "press", "makes") && has("recipe", "press", "uses"), "{hits:#?}");
    assert!(usage::search(&g, "pans", 40).iter().any(|h| h.what == "tag" && h.id == "cooker:item/pans"));
    assert!(usage::search(&g, "x", 40).is_empty());
}

#[test]
fn exports() {
    let t = fabric_pack();
    let g = graph(t.path());
    assert!(export::dot(&g).contains("\"press\" -> \"gearlib\""));
    assert!(export::graphml(&g).contains("<edge source=\"press\" target=\"gearlib\">"));
    assert!(export::csv(&g).lines().any(|l| l.starts_with("press,gearlib,requires,1,>=1,")));
    let v: serde_json::Value = serde_json::from_str(&export::trace(&g.run)).unwrap();
    assert!(v["traceEvents"].as_array().unwrap().len() > 8);
}
