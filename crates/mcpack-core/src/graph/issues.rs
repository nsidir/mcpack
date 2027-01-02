//! What the graph says is wrong (issues) or worth knowing (insights).

use std::collections::{BTreeMap, BTreeSet};

use super::{count, usage, Graph};
use crate::check::{self, ModMeta};
use crate::diagnose::Problem;
use crate::meta::loader::LoaderKind;

pub struct Facts<'a> {
    pub metas: &'a [ModMeta],
    pub loader_version: &'a str,
    pub unreadable: Vec<(String, String)>,
    pub plain_jars: Vec<String>,
    pub duplicate_ids: BTreeMap<String, Vec<String>>,
    /// Mod that is not installed → mods that would work with it.
    pub missing_optional: BTreeMap<String, BTreeSet<String>>,
    /// (mod, namespace nobody provides) → recipe files.
    pub missing_content: BTreeMap<(String, String), Vec<String>>,
    /// Mods that replace the same file.
    pub conflicts: Vec<(Vec<String>, Vec<String>)>,
    /// (mod, mod) → classes present in both jars.
    pub copies: BTreeMap<(String, String), usize>,
    pub orphans: Vec<String>,
}

fn info(kind: &str, message: impl Into<String>) -> Problem {
    Problem { severity: "info".into(), ..Problem::warning(kind, message) }
}

fn some(v: &[String], n: usize) -> String {
    let mut s = v.iter().take(n).cloned().collect::<Vec<_>>().join(", ");
    if v.len() > n {
        s.push_str(&format!(" and {} more", v.len() - n));
    }
    s
}

pub fn find(g: &mut Graph, f: &Facts) {
    let name = |id: &str| g.node(id).map_or_else(|| id.to_string(), |n| n.name.clone());
    let mut issues: Vec<Problem> = Vec::new();
    let mut insights: Vec<Problem> = Vec::new();

    for (file, why) in &f.unreadable {
        issues.push(Problem::error("unreadable_jar", format!("mods/{file}: {why}")).files(vec![file.clone()]).suggest("download the file again"));
    }
    // The same checks as `check`, when the versions are known.
    match (g.source.loader, g.source.minecraft.as_deref()) {
        (Some(l), Some(mc)) if l != LoaderKind::Vanilla => issues.extend(check::check_mods(f.metas, mc, None, l, f.loader_version)),
        _ => {
            for n in g.nodes.iter().filter(|n| n.kind == "missing") {
                let by: Vec<String> = g.edges.iter().filter(|e| e.to == n.id && e.kind == "requires").map(|e| name(&e.from)).collect();
                issues.push(Problem::error("missing_dependency", format!("{} is required by {} but not installed", n.id, some(&by, 4))).mods(vec![n.id.clone()]));
            }
            for (id, files) in &f.duplicate_ids {
                issues.push(Problem::error("duplicate_mod", format!("{id} is installed {} times: {}", files.len(), files.join(", "))).mods(vec![id.clone()]).files(files.clone()));
            }
        }
    }
    for file in &f.plain_jars {
        issues.push(Problem::warning("not_a_mod", format!("mods/{file} has no mod metadata")).files(vec![file.clone()]));
    }
    if g.source.not_included > 0 {
        issues.push(
            Problem::warning("mods_not_included", format!("this export lists {} for download instead of containing them, so they are not in the graph", count(g.source.not_included, "mod", "mods")))
                .suggest("import the pack first (import_pack), then graph the imported pack"),
        );
    }
    for ((id, ns), files) in &f.missing_content {
        issues.push(
            Problem::warning(
                "missing_content",
                format!("{} has {} using items of “{ns}”, which is not installed; they will not work", name(id), count(files.len(), "recipe", "recipes")),
            )
            .mods(vec![id.clone(), ns.clone()])
            .files(files.iter().take(8).cloned().collect()),
        );
    }
    for (mods, files) in &f.conflicts {
        let data: Vec<String> = files.iter().filter(|p| p.starts_with("data/")).cloned().collect();
        let names: Vec<String> = mods.iter().map(|m| name(m)).collect();
        let (list, assets) = if data.is_empty() { (files, true) } else { (&data, false) };
        let mut sorted = list.clone();
        sorted.sort();
        let rest = if sorted.len() > 1 { format!(" and {} more", sorted.len() - 1) } else { String::new() };
        let msg = format!("{} all replace {}{rest}; only one version is used", names.join(", "), sorted[0]);
        let p = if assets { info("same_file", msg) } else { Problem::warning("same_file", msg) };
        let p = p.mods(mods.clone()).files(sorted.into_iter().take(8).collect());
        if assets { &mut insights } else { &mut issues }.push(p);
    }
    for ((a, b), n) in &f.copies {
        if *n >= 10 {
            insights.push(
                info("shared_classes", format!("{} and {} both contain {n} of the same classes; the game uses whichever loads first", name(a), name(b)))
                    .mods(vec![a.clone(), b.clone()]),
            );
        }
    }

    // ---- insights
    let all = usage::all(g);
    let ids = |v: &[&usage::Usage]| v.iter().map(|u| u.id.clone()).collect::<Vec<_>>();
    let names = |v: &[&usage::Usage]| some(&v.iter().map(|u| u.name.clone()).collect::<Vec<_>>(), 8);
    let unused_libs: Vec<&usage::Usage> = all.iter().filter(|u| u.library && u.verdict == "unused").collect();
    if !unused_libs.is_empty() {
        insights.push(
            info("unused_library", format!("{} nothing in this pack uses: {}", count(unused_libs.len(), "library", "libraries"), names(&unused_libs)))
                .mods(ids(&unused_libs))
                .suggest("probably left over from a mod that was removed; try the pack without"),
        );
    }
    let optional_libs: Vec<&usage::Usage> = all.iter().filter(|u| u.library && u.verdict == "optional").collect();
    if !optional_libs.is_empty() {
        insights.push(
            info("optional_library", format!("{} only used optionally: {}", count(optional_libs.len(), "library", "libraries"), names(&optional_libs))).mods(ids(&optional_libs)),
        );
    }
    let standalone: Vec<&usage::Usage> = all.iter().filter(|u| !u.library && u.verdict == "unused").collect();
    if !standalone.is_empty() {
        insights.push(
            info("standalone", format!("{} no other mod uses: {}", count(standalone.len(), "mod", "mods"), names(&standalone)))
                .mods(ids(&standalone))
                .suggest("safe to remove one of these as far as other mods are concerned; its own content would go"),
        );
    }
    let mut hubs: Vec<(&usage::Usage, usize)> = all.iter().map(|u| (u, u.used_by.iter().filter(|r| r.kind != "script" && r.kind != "datapack").count())).collect();
    hubs.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    hubs.retain(|(_, n)| *n >= 3);
    if !hubs.is_empty() {
        let text: Vec<String> = hubs.iter().take(5).map(|(u, n)| format!("{} ({n})", u.name)).collect();
        insights.push(info("hubs", format!("Used by the most mods: {}", text.join(", "))).mods(hubs.iter().take(5).map(|(u, _)| u.id.clone()).collect()));
    }
    let mut missing: Vec<(&String, &BTreeSet<String>)> = f.missing_optional.iter().filter(|(id, _)| !check::BUILTIN.contains(&id.as_str())).collect();
    missing.sort_by_key(|(id, by)| (std::cmp::Reverse(by.len()), id.to_string()));
    if !missing.is_empty() {
        let text: Vec<String> = missing.iter().map(|(id, by)| format!("{id} ({})", by.len())).collect();
        insights.push(
            info("optional_missing", format!("{} your mods support but the pack does not have: {}", count(missing.len(), "mod", "mods"), some(&text, 10)))
                .mods(missing.iter().take(25).map(|(id, _)| id.to_string()).collect())
                .suggest("nothing is wrong; these only add more compatibility"),
        );
    }
    if !f.orphans.is_empty() {
        insights.push(
            info("orphan_config", format!("{} that match no installed mod: {}", count(f.orphans.len(), "config", "configs"), some(&f.orphans, 8)))
                .files(f.orphans.clone())
                .suggest("often left behind by removed mods"),
        );
    }
    let doubles = |kind: &'static str| g.doubles.iter().filter(move |d| d.kind == kind);
    let list = |d: &super::doubles::Double, mods: &[String]| format!("{} ({})", d.name.replace('_', " "), mods.iter().map(|m| name(m)).collect::<Vec<_>>().join(", "));
    let all_mods = |of: Vec<&super::doubles::Double>| of.iter().flat_map(|d| d.mods.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    let handled = g.doubles.iter().find_map(|d| d.handled_by.as_deref()).map(name);
    let ores: Vec<_> = doubles("material").filter(|d| d.generated_by.len() > 1).collect();
    if !ores.is_empty() {
        let text: Vec<String> = ores.iter().map(|d| list(d, &d.generated_by)).collect();
        insights.push(
            info("same_ore", format!("{} generated by more than one mod: {}", count(ores.len(), "ore", "ores"), some(&text, 6)))
                .mods(all_mods(ores))
                .suggest("turn its generation off in the config of all but one of them, or the ground is full of it"),
        );
    }
    let materials: Vec<_> = doubles("material").filter(|d| !d.forms.is_empty()).collect();
    if !materials.is_empty() {
        let text: Vec<String> = materials.iter().map(|d| list(d, &d.mods)).collect();
        let p = info("same_material", format!("{} added by more than one mod: {}", count(materials.len(), "material", "materials"), some(&text, 6))).mods(all_mods(materials));
        insights.push(match &handled {
            Some(n) => p.suggest(format!("{n} can make one of them: see its config")),
            None => p.suggest("a mod like Almost Unified makes one of them, so that they stack and fit into each other's recipes"),
        });
    }
    for d in doubles("job") {
        insights.push(info("same_job", format!("{}: {} do the same; one is enough", d.name, d.mods.iter().map(|m| name(m)).collect::<Vec<_>>().join(" and "))).mods(d.mods.clone()));
    }
    let mut patchers: Vec<(String, u32)> = Vec::new();
    for e in g.edges.iter().filter(|e| e.kind == "code") {
        let n = e.evidence.iter().filter(|x| x.what == "mixin").count() as u32;
        if n > 0 && g.owner(&e.from) != g.owner(&e.to) {
            patchers.push((format!("{} → {}", name(&e.from), name(&e.to)), n));
        }
    }
    patchers.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    if !patchers.is_empty() {
        let text: Vec<String> = patchers.iter().map(|(t, _)| t.clone()).collect();
        insights.push(
            info("patches_mods", format!("{} other mods' code with mixins: {}", if text.len() == 1 { "One mod changes" } else { "Mods that change" }, some(&text, 8)))
                .suggest("updating either side of such a pair is the most likely to break it"),
        );
    }

    let rank = |p: &Problem| match p.severity.as_str() {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    };
    issues.sort_by_key(rank);
    g.issues = issues;
    g.insights = insights;
}
