//! What a mod's (or data pack's) files say about other mods: recipes, tags, loot, load conditions.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// One recipe file, reduced to the ids it names.
#[derive(Debug, Clone, Default)]
pub struct Recipe {
    pub file: String,
    /// Recipe type (`create:crushing`), when it is namespaced.
    pub kind: String,
    /// Item / fluid ids and `#tags` it consumes.
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// Only loads under conditions (so naming something that is missing may be fine).
    pub conditional: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Tag {
    /// `c:item/ingots`.
    pub id: String,
    pub file: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DataScan {
    pub recipes: Vec<Recipe>,
    pub tags: Vec<Tag>,
    /// Mod ids that must be present for a file to load → example files.
    pub conditions: BTreeMap<String, Vec<String>>,
    /// Ids named by loot tables, world generation and similar: (id, file).
    pub other: Vec<(String, String)>,
    /// Blocks that world generation puts into the ground: (block, file).
    pub ores: Vec<(String, String)>,
    /// Item / block ids this pack of files defines (from its models and names).
    pub items: BTreeSet<String>,
    /// Files placed in some namespace: `data/minecraft/recipe/stick.json`.
    pub paths: Vec<String>,
}

/// `ns:path` or `#ns:path`, the way ids are written in JSON.
pub fn is_id(s: &str) -> bool {
    let t = s.strip_prefix('#').unwrap_or(s);
    let Some((ns, path)) = t.split_once(':') else { return false };
    !ns.is_empty()
        && path.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && ns.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':'))
}

pub fn namespace(id: &str) -> &str {
    let t = id.strip_prefix('#').unwrap_or(id);
    t.split_once(':').map(|(n, _)| n).unwrap_or(t)
}

const CONDITION_KEYS: &[&str] =
    &["conditions", "fabric:load_conditions", "neoforge:conditions", "forge:conditions", "porting_lib:conditions", "quilt:load_conditions"];

fn is_output_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    k.contains("result") || k.contains("output") || k.contains("byproduct") || k == "product" || k == "products"
}

fn walk_ids(v: &Value, output: bool, r: &mut Recipe) {
    match v {
        Value::String(s) if is_id(s) => {
            let list = if output { &mut r.outputs } else { &mut r.inputs };
            if !list.contains(s) {
                list.push(s.clone());
            }
        }
        Value::Array(a) => a.iter().for_each(|x| walk_ids(x, output, r)),
        Value::Object(o) => {
            for (k, x) in o {
                if CONDITION_KEYS.contains(&k.as_str()) || matches!(k.as_str(), "type" | "category" | "group" | "components" | "nbt" | "sound" | "research") {
                    continue;
                }
                match (k.as_str(), x) {
                    ("tag" | "fluidTag" | "fluid_tag" | "item_tag", Value::String(s)) if is_id(s) && !s.starts_with('#') => {
                        walk_ids(&Value::String(format!("#{s}")), output, r)
                    }
                    _ => walk_ids(x, output || is_output_key(k), r),
                }
            }
        }
        _ => {}
    }
}

/// Mod ids in a `conditions` block that must be loaded (negated conditions are left out).
fn condition_mods(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| condition_mods(x, out)),
        Value::Object(o) => {
            let ty = o.get("type").or_else(|| o.get("condition")).and_then(|t| t.as_str()).unwrap_or("");
            let name = ty.rsplit(':').next().unwrap_or("");
            if name == "not" || name == "false" {
                return;
            }
            if name.contains("mod") {
                for k in ["modid", "mod", "values", "mods", "modids"] {
                    match o.get(k) {
                        Some(Value::String(s)) => {
                            out.insert(s.clone());
                        }
                        Some(Value::Array(a)) => out.extend(a.iter().filter_map(|x| x.as_str()).map(str::to_string)),
                        _ => {}
                    }
                }
            }
            // and / or / wrappers
            for x in o.values().filter(|x| x.is_array() || x.is_object()) {
                condition_mods(x, out);
            }
        }
        _ => {}
    }
}

fn parse_json(bytes: &[u8]) -> Option<Value> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice(bytes).ok()
}

/// Is this a file [`DataScan::add`] wants to read (as opposed to only knowing its name)?
pub fn wants(path: &str) -> bool {
    if path.ends_with(".lang") {
        return path.contains("/lang/en_");
    }
    if !path.ends_with(".json") {
        return false;
    }
    let mut p = path.split('/');
    match (p.next(), p.next(), p.next()) {
        (Some("data"), Some(_), Some(dir)) => !matches!(dir, "structures" | "structure"),
        (Some("assets"), Some(_), Some("recipes")) => true,
        (Some("assets"), Some(_), Some("lang")) => path.ends_with("/en_us.json"),
        _ => false,
    }
}

impl DataScan {
    /// Note a file by name only.
    pub fn note(&mut self, path: &str) {
        let mut p = path.splitn(3, '/');
        if let (Some("data" | "assets"), Some(ns), Some(rest)) = (p.next(), p.next(), p.next()) {
            if ns.is_empty() || rest.is_empty() || rest.ends_with('/') {
                return;
            }
            self.paths.push(path.to_string());
        }
    }

    /// Read one file (path inside the jar or data pack).
    pub fn add(&mut self, path: &str, bytes: &[u8]) {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() < 4 {
            return;
        }
        let (root, ns, dir) = (parts[0], parts[1], parts[2]);
        if root == "assets" && dir == "lang" {
            self.names(ns, path, bytes);
            return;
        }
        // `_constants.json`, `_factories.json`: old Forge bookkeeping, not recipes.
        if parts.last().is_some_and(|f| f.starts_with('_')) {
            return;
        }
        let Some(v) = parse_json(bytes) else { return };
        if let Some(o) = v.as_object() {
            let mut mods = BTreeSet::new();
            for k in CONDITION_KEYS {
                if let Some(c) = o.get(*k) {
                    // Loot tables have their own `conditions`, which never name mods this way.
                    condition_mods(c, &mut mods);
                }
            }
            for m in mods {
                let files = self.conditions.entry(m).or_default();
                files.push(path.to_string());
            }
        }
        match dir {
            "recipe" | "recipes" => {
                let mut r = Recipe {
                    file: path.to_string(),
                    kind: v.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string(),
                    ..Default::default()
                };
                walk_ids(&v, false, &mut r);
                r.inputs.retain(|i| !r.outputs.contains(i) || i.starts_with('#'));
                r.conditional = v.as_object().is_some_and(|o| CONDITION_KEYS.iter().any(|k| o.contains_key(*k)));
                self.recipes.push(r);
            }
            "tags" => {
                let rel = parts[3..].join("/");
                let mut t = Tag { id: format!("{ns}:{}", rel.trim_end_matches(".json")), file: path.to_string(), values: vec![] };
                for x in v.get("values").and_then(|x| x.as_array()).into_iter().flatten() {
                    if let Some(s) = x.as_str().or_else(|| x.get("id").and_then(|i| i.as_str())) {
                        t.values.push(s.to_string());
                    }
                }
                self.tags.push(t);
            }
            "advancement" | "advancements" => {}
            _ => {
                if dir == "worldgen" && parts[3] == "configured_feature" && v["type"].as_str().is_some_and(|t| t.ends_with("ore")) {
                    for t in v["config"]["targets"].as_array().into_iter().flatten() {
                        if let Some(block) = t["state"]["Name"].as_str().filter(|b| is_id(b)) {
                            self.ores.push((block.to_string(), path.to_string()));
                        }
                    }
                }
                let mut r = Recipe::default();
                walk_ids(&v, false, &mut r);
                for id in r.inputs.into_iter().chain(r.outputs) {
                    // References inside its own namespace say nothing about other mods.
                    if namespace(&id) != ns && namespace(&id) != "minecraft" {
                        self.other.push((id, path.to_string()));
                    }
                }
            }
        }
    }

    /// Item and block names in the English language file: the best list of what a mod registers.
    fn names(&mut self, ns: &str, path: &str, bytes: &[u8]) {
        if path.ends_with(".json") {
            let Some(Value::Object(o)) = parse_json(bytes) else { return };
            for k in o.keys() {
                let mut p = k.splitn(3, '.');
                if let (Some("item" | "block"), Some(n), Some(id)) = (p.next(), p.next(), p.next()) {
                    if !id.contains('.') {
                        self.items.insert(format!("{n}:{id}"));
                    }
                }
            }
        } else {
            // 1.12 and older: `item.modid.thing.name=Thing` / `tile.thing.name=Thing`.
            for line in String::from_utf8_lossy(bytes).lines() {
                let Some(k) = line.split('=').next().and_then(|k| k.trim().strip_suffix(".name")) else { continue };
                let Some(id) = k.strip_prefix("item.").or_else(|| k.strip_prefix("tile.")) else { continue };
                let id = id.strip_prefix(ns).map(|r| r.trim_start_matches(['.', ':', '_'])).filter(|r| !r.is_empty()).unwrap_or(id);
                self.items.insert(format!("{ns}:{id}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_split_into_inputs_and_outputs() {
        let mut d = DataScan::default();
        d.add(
            "data/a/recipe/x.json",
            br##"{"type":"create:crushing","neoforge:conditions":[{"type":"neoforge:mod_loaded","modid":"farmersdelight"}],
                "ingredients":[{"item":"create:zinc_ore"},{"tag":"c:ingots/zinc"},"minecraft:stick","#b:logs"],
                "results":[{"id":"a:dust","count":2},{"item":"b:slag"}]}"##,
        );
        let r = &d.recipes[0];
        assert_eq!(r.kind, "create:crushing");
        assert_eq!(r.inputs, ["create:zinc_ore", "#c:ingots/zinc", "minecraft:stick", "#b:logs"]);
        assert_eq!(r.outputs, ["a:dust", "b:slag"]);
        assert_eq!(d.conditions.keys().collect::<Vec<_>>(), ["farmersdelight"]);
    }

    #[test]
    fn conditions_of_every_loader() {
        let v: Value = serde_json::json!([
            {"condition": "fabric:all_mods_loaded", "values": ["a", "b"]},
            {"type": "forge:not", "value": {"type": "forge:mod_loaded", "modid": "never"}},
            {"type": "forge:and", "values": [{"type": "forge:mod_loaded", "modid": "c"}]},
            {"type": "neoforge:item_exists", "item": "x:y"}
        ]);
        let mut out = BTreeSet::new();
        condition_mods(&v, &mut out);
        assert_eq!(out.into_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn names_give_the_registered_items() {
        let mut d = DataScan::default();
        d.add("assets/a/lang/en_us.json", br#"{"item.a.gear":"Gear","item.a.gear.tooltip":"x","block.a.press":"Press","gui.a.x":"X"}"#);
        d.add("assets/old/lang/en_us.lang", b"item.old.wrench.name=Wrench\ntile.machine.name=Machine\nitemGroup.old=Old\n");
        assert_eq!(d.items.iter().cloned().collect::<Vec<_>>(), ["a:gear", "a:press", "old:machine", "old:wrench"]);
    }

    #[test]
    fn ores_in_the_ground() {
        let mut d = DataScan::default();
        let f = "data/a/worldgen/configured_feature/tin.json";
        d.add(f, br#"{"type":"minecraft:ore","config":{"size":9,"targets":[{"target":{"tag":"minecraft:stone_ore_replaceables"},"state":{"Name":"a:tin_ore"}}]}}"#);
        d.add("data/a/worldgen/configured_feature/tree.json", br#"{"type":"minecraft:tree","config":{"targets":[{"state":{"Name":"a:log"}}]}}"#);
        assert_eq!(d.ores, [("a:tin_ore".to_string(), f.to_string())]);
    }

    #[test]
    fn tags_keep_their_values() {
        let mut d = DataScan::default();
        d.add("data/c/tags/item/ingots.json", br#"{"values":["a:x",{"id":"b:y","required":false}]}"#);
        assert_eq!(d.tags[0].id, "c:item/ingots");
        assert_eq!(d.tags[0].values, ["a:x", "b:y"]);
    }

    #[test]
    fn ids() {
        assert!(is_id("a:b2") && is_id("#c:ingots/x") && !is_id("http://x") && !is_id("plain") && !is_id("a: b"));
    }
}
