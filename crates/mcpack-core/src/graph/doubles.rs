//! The same thing from several mods: tin from four of them, or two minimaps.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;

use super::{data::is_id, Graph, Node};

/// Something more than one mod brings.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Double {
    /// `material` or `job`.
    pub kind: &'static str,
    /// `tin`, or `Minimap`.
    pub name: String,
    /// Node ids.
    pub mods: Vec<String>,
    /// Materials: `ingot` → the items.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub forms: BTreeMap<String, Vec<String>>,
    /// Materials: the mods that put its ore into the world (since 1.18, where this is written down).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub generated_by: Vec<String>,
    /// Mod that takes care of it already.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handled_by: Option<String>,
}

/// (singular, plural) as items and tags are called.
const FORMS: &[(&str, &str)] = &[
    ("ore", "ores"),
    ("raw", "raw_materials"),
    ("ingot", "ingots"),
    ("nugget", "nuggets"),
    ("dust", "dusts"),
    ("plate", "plates"),
    ("sheet", "sheets"),
    ("gear", "gears"),
    ("rod", "rods"),
    ("wire", "wires"),
    ("gem", "gems"),
];
/// Around an ore: the same ore in another stone.
const STONES: &[&str] = &["deepslate", "nether", "netherrack", "end", "endstone", "stone", "tuff", "granite", "diorite", "andesite", "sandstone", "gravel", "sand", "basalt", "blackstone", "blue", "black", "overworld"];
const VANILLA: &[(&str, &str)] = &[("ingot", "iron"), ("ingot", "gold"), ("ingot", "copper"), ("ingot", "netherite"), ("nugget", "iron"), ("nugget", "gold"), ("raw", "iron"), ("raw", "gold"), ("raw", "copper")];
/// Mods that make one of many.
const UNIFIERS: &[&str] = &["almostunified", "unidict", "oreunification", "ftboreunification", "jaopca"];

/// Mods with the same job. Two of them work, but one is enough.
const JOBS: &[(&str, &[&str])] = &[
    ("Minimap", &["journeymap", "xaerominimap", "xaerominimapfair", "voxelmap", "antiqueatlas", "ftbchunks"]),
    ("Recipe viewer", &["jei", "roughlyenoughitems", "emi", "nei", "notenoughitems"]),
    ("Block information", &["jade", "waila", "hwyla", "wthit", "theoneprobe"]),
    ("Chunk renderer", &["sodium", "embeddium", "rubidium", "optifine", "optifabric", "vulkanmod", "magnesium", "celeritas", "neonium"]),
    ("Shaders", &["iris", "oculus", "optifine"]),
    ("Dynamic lights", &["lambdynlights", "ryoamiclights", "sodiumdynamiclights", "dynamiclights", "dynamic_lights", "dynamiclightsreforged"]),
    ("Zoom", &["zoomify", "okzoomer", "ok_zoomer", "wi_zoom", "justzoom", "logical_zoom", "zoomme"]),
    ("Inventory sorting", &["inventorytweaks", "invtweaks", "inventorysorter", "inventoryprofilesnext", "invsort", "bogosorter"]),
    ("Vein mining", &["veinminer", "ftbultimine", "oreexcavation", "vein_mining", "ultimine"]),
    ("Graves", &["gravestone", "corpse", "yigd", "tombstone", "gravestones", "universal_graves", "corail_tombstone", "openblocks_graves"]),
    ("Game logic optimization", &["lithium", "radium", "canary"]),
    ("Light engine", &["starlight", "scalablelux", "phosphor", "alfheim", "hesperus"]),
    ("Mod list button", &["modmenu", "catalogue", "configured_modlist", "betterforgemodlist"]),
    ("Player revival", &["playerrevive", "hardcorerevival"]),
    ("Backpacks", &["sophisticatedbackpacks", "travelersbackpack", "ironbackpacks", "improvedbackpacks", "forestry_backpacks", "usefulbackpacks"]),
];

/// Words of a name, `ingotTin` like `ingot_tin`.
fn words(name: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() || (c.is_ascii_uppercase() && lower) {
            out.push(String::new());
        }
        lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        if c.is_ascii_alphanumeric() {
            out.last_mut().expect("never empty").push(c.to_ascii_lowercase());
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

/// `deepslate_tin_ore`, `oreTin` and `metal.ingot_tin` → form and `tin`.
fn item(path: &str) -> Option<(&'static str, String)> {
    let path = path.rsplit('/').next().unwrap_or(path);
    path.rsplit_once('.').and_then(|(_, last)| named(last)).or_else(|| named(path))
}

fn named(name: &str) -> Option<(&'static str, String)> {
    let w = words(name);
    let form = |s: &String| FORMS.iter().find(|(one, _)| one == s).map(|(one, _)| *one);
    let (form, rest) = match (w.first().and_then(form), w.last().and_then(form)) {
        _ if !(2..=5).contains(&w.len()) => return None,
        (_, Some(f)) if f != "raw" => (f, &w[..w.len() - 1]),
        (Some(f), _) => (f, &w[1..]),
        _ => return None,
    };
    let rest: Vec<&str> = rest.iter().map(String::as_str).filter(|x| form != "ore" || !STONES.contains(x)).collect();
    (!rest.is_empty() && !rest.contains(&"block")).then(|| (if form == "sheet" { "plate" } else { form }, rest.join("_")))
}

/// `c:item/ingots/tin`, `forge:ores/tin`, `c:tin_ingots`.
fn tag(id: &str) -> Option<(&'static str, String)> {
    let (ns, path) = id.split_once(':')?;
    if !super::shared_namespace(ns) {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    let (form, material) = match parts.as_slice() {
        [.., form, material] if FORMS.iter().any(|(_, many)| many == form) => (*form, material.to_string()),
        [.., last] => {
            let (material, form) = last.rsplit_once('_')?;
            (form, material.to_string())
        }
        _ => return None,
    };
    let one = FORMS.iter().find(|(_, many)| *many == form)?.0;
    // `ores_in_ground/stone` and the like name no material.
    (!STONES.contains(&material.as_str())).then(|| (if one == "sheet" { "plate" } else { one }, material))
}

pub fn find(g: &Graph) -> Vec<Double> {
    let mods: Vec<&Node> = g.nodes.iter().filter(|n| matches!(n.kind.as_str(), "mod" | "library" | "bundled")).collect();
    let mut by_id: HashMap<String, &str> = HashMap::new();
    for n in &mods {
        for id in std::iter::once(&n.id).chain(&n.aliases) {
            by_id.entry(id.to_ascii_lowercase()).or_insert(g.owner(&n.id));
        }
    }
    let of = |item: &str| item.split_once(':').and_then(|(ns, _)| by_id.get(&ns.to_ascii_lowercase()).copied());

    // material → form → mod → items
    let mut all: BTreeMap<String, BTreeMap<&'static str, BTreeMap<&str, BTreeSet<&str>>>> = BTreeMap::new();
    let mut made: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for n in &g.nodes {
        for it in &n.data.items {
            if let (Some((form, material)), Some(m)) = (it.split_once(':').and_then(|(_, p)| item(p)), of(it)) {
                all.entry(material).or_default().entry(form).or_default().entry(m).or_default().insert(it);
            }
        }
        for t in &n.data.tags {
            let Some((form, material)) = tag(&t.id) else { continue };
            for v in t.values.iter().filter(|v| is_id(v) && !v.starts_with('#')) {
                if let Some(m) = of(v) {
                    all.entry(material.clone()).or_default().entry(form).or_default().entry(m).or_default().insert(v);
                }
            }
        }
        for (block, _) in &n.data.ores {
            if let Some((_, material)) = block.split_once(':').filter(|(ns, _)| *ns != "minecraft").and_then(|(_, p)| item(p)) {
                made.entry(material).or_default().insert(g.owner(&n.id));
            }
        }
    }
    let unifier = mods.iter().find(|n| UNIFIERS.contains(&n.id.to_ascii_lowercase().as_str())).map(|n| n.id.clone());
    // Vanilla has copper since 1.17.
    let copper = g.source.minecraft.as_deref().is_some_and(|v| crate::meta::mc_at_least(v, "1.17"));
    let mut out = Vec::new();
    for (material, forms) in all {
        let mut d = Double { kind: "material", handled_by: unifier.clone(), ..Default::default() };
        let mut who: BTreeSet<&str> = BTreeSet::new();
        for (form, by) in &forms {
            let vanilla = VANILLA.contains(&(form, &material)) && (copper || (*form != "raw" && material != "copper")) && !by.is_empty();
            if by.len() + vanilla as usize > 1 {
                who.extend(by.keys().copied());
                let mut items: Vec<String> = by.values().flatten().map(|s| s.to_string()).collect();
                if vanilla {
                    who.insert("minecraft");
                    items.insert(0, if *form == "raw" { format!("minecraft:raw_{material}") } else { format!("minecraft:{material}_{form}") });
                }
                d.forms.insert(form.to_string(), items);
            }
        }
        let makers: Vec<String> = made.remove(&material).unwrap_or_default().into_iter().map(str::to_string).collect();
        if makers.len() > 1 {
            who.extend(makers.iter().filter_map(|m| g.node(m)).map(|n| n.id.as_str()));
            d.generated_by = makers;
        }
        if who.len() > 1 {
            (d.name, d.mods) = (material, who.into_iter().map(str::to_string).collect());
            out.push(d);
        }
    }
    // The most providers first.
    out.sort_by_key(|d| (std::cmp::Reverse((d.generated_by.len(), d.mods.len(), d.forms.len())), d.name.clone()));
    for (job, ids) in JOBS {
        let all: BTreeSet<&str> = ids.iter().filter_map(|id| by_id.get(*id).copied()).collect();
        // One that is built on the other is no second one. Jade does not say so, but it was an addition to
        // Waila before 1.16.
        let old = g.source.minecraft.as_deref().is_some_and(|v| !crate::meta::mc_at_least(v, "1.16"));
        let builds_on = |m: &str| (m == "jade" && old) || g.edges.iter().any(|e| e.kind == "requires" && e.from == m && e.to != m && all.contains(e.to.as_str()));
        let has: BTreeSet<&str> = all.iter().copied().filter(|m| !builds_on(m)).collect();
        if has.len() > 1 {
            out.push(Double { kind: "job", name: job.to_string(), mods: has.into_iter().map(str::to_string).collect(), ..Default::default() });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_materials() {
        let is = |s: &str, form: &'static str, m: &str| assert_eq!(item(s), Some((form, m.to_string())), "{s}");
        is("tin_ingot", "ingot", "tin");
        is("ingotTin", "ingot", "tin");
        is("ingot_tin", "ingot", "tin");
        is("raw_tin", "raw", "tin");
        is("deepslate_tin_ore", "ore", "tin");
        is("oreTin", "ore", "tin");
        is("steel_sheet", "plate", "steel");
        is("metal.ingot_steel", "ingot", "steel");
        is("ingot.tin", "ingot", "tin");
        is("refined_obsidian_dust", "dust", "refined_obsidian");
        for no in ["ore", "sword", "nether_ore", "raw_tin_block", "stick", "plate_of_very_odd_food_here"] {
            assert_eq!(item(no), None, "{no}");
        }
        let is = |s: &str, form: &'static str, m: &str| assert_eq!(tag(s), Some((form, m.to_string())), "{s}");
        is("c:item/ingots/tin", "ingot", "tin");
        is("forge:blocks/ores/tin", "ore", "tin");
        is("c:tin_ingots", "ingot", "tin");
        is("c:raw_materials/tin", "raw", "tin");
        for no in ["c:item/ingots", "a:ingots/tin", "forge:ores_in_ground/stone", "c:item/foods"] {
            assert_eq!(tag(no), None, "{no}");
        }
    }

    #[test]
    fn several_sources_of_one_thing() {
        let node = |id: &str, items: &[&str], ores: &[&str], tags: &[(&str, &[&str])]| {
            let mut n = Node { id: id.into(), name: id.into(), kind: "mod".into(), ..Default::default() };
            n.data.items = items.iter().map(|s| s.to_string()).collect();
            n.data.ores = ores.iter().map(|s| (s.to_string(), String::new())).collect();
            n.data.tags = tags.iter().map(|(id, v)| super::super::data::Tag { id: id.to_string(), file: String::new(), values: v.iter().map(|s| s.to_string()).collect() }).collect();
            n
        };
        let mut g = Graph {
            nodes: vec![
                node("a", &["a:tin_ingot", "a:tin_ore", "a:copper_ingot", "a:only_ingot"], &["a:tin_ore"], &[]),
                node("b", &["b:ingotTin"], &["b:deepslate_tin_ore", "minecraft:iron_ore"], &[]),
                // Its item has an odd name, but the tag says what it is; `gone` is not installed.
                node("c", &[], &[], &[("c:item/ingots/tin", &["c:shiny_thing", "gone:tin_ingot", "#c:x"])]),
                node("journeymap", &[], &[], &[]),
                node("xaerominimap", &[], &[], &[]),
            ],
            ..Default::default()
        };
        g.source.minecraft = Some("1.21.1".into());
        let d = find(&g);
        assert_eq!(d.iter().map(|d| (d.kind, d.name.as_str())).collect::<Vec<_>>(), [("material", "tin"), ("material", "copper"), ("job", "Minimap")]);
        assert_eq!(d[0].mods, ["a", "b", "c"]);
        assert_eq!(d[0].forms["ingot"], ["a:tin_ingot", "b:ingotTin", "c:shiny_thing"]);
        assert_eq!(d[0].generated_by, ["a", "b"]);
        assert_eq!(d[1].forms["ingot"], ["minecraft:copper_ingot", "a:copper_ingot"]);
        assert_eq!(d[2].mods, ["journeymap", "xaerominimap"]);
        g.edges.push(super::super::Edge { from: "journeymap".into(), to: "xaerominimap".into(), kind: "requires", weight: 1, versions: None, fine: false, evidence: vec![] });
        g.source.minecraft = Some("1.16.5".into());
        g.nodes.push(node("AlmostUnified", &[], &[], &[]));
        let d = find(&g);
        assert_eq!((d.len(), d[0].handled_by.as_deref()), (1, Some("AlmostUnified")));
    }
}
