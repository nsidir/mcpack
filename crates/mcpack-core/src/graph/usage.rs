//! "Is this mod used by anything?" — one mod's place in the graph.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::{Edge, Evidence, Graph, Node};

#[derive(Debug, Clone, Serialize)]
pub struct Relation {
    pub kind: &'static str,
    pub weight: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<String>,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Related {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub relations: Vec<Relation>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Usage {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
    pub library: bool,
    /// required | used | optional | unused
    pub verdict: &'static str,
    /// The verdict in a sentence.
    pub reason: String,
    pub used_by: Vec<Related>,
    pub uses: Vec<Related>,
    /// Would stop loading without it (directly or through each other).
    pub breaks: Vec<String>,
    /// Libraries nothing else needs once this is gone.
    pub frees: Vec<String>,
}

/// Relations that mean content of the user depends on the other mod being there.
const CONTENT: &[&str] = &["materials", "makes", "machines", "script"];

/// Edges between mods as the player sees them: a mod carried by exactly one other counts as part of it.
fn flat<'a>(g: &'a Graph) -> Vec<(&'a str, &'a str, &'a Edge)> {
    let owner: std::collections::HashMap<&str, &str> = g.nodes.iter().map(|n| (n.id.as_str(), g.owner(&n.id))).collect();
    g.edges
        .iter()
        .filter(|e| e.kind != "bundles")
        .map(|e| (owner[e.from.as_str()], owner[e.to.as_str()], e))
        .filter(|(a, b, _)| a != b)
        .collect()
}

fn related<'a>(g: &Graph, edges: impl Iterator<Item = (&'a str, &'a Edge)>, evidence: usize) -> Vec<Related> {
    let mut by: BTreeMap<&str, Vec<Relation>> = BTreeMap::new();
    for (other, e) in edges {
        let list = by.entry(other).or_default();
        match list.iter_mut().find(|r| r.kind == e.kind) {
            Some(r) => {
                r.weight += e.weight;
                r.evidence.extend(e.evidence.iter().take(evidence.saturating_sub(r.evidence.len())).cloned());
            }
            None => list.push(Relation {
                kind: e.kind,
                weight: e.weight,
                versions: e.versions.clone(),
                evidence: e.evidence.iter().take(evidence).cloned().collect(),
            }),
        }
    }
    let rank = |k: &str| super::RELATIONS.iter().position(|r| r.0 == k).unwrap_or(99);
    let mut v: Vec<Related> = by
        .into_iter()
        .filter_map(|(id, mut relations)| {
            relations.sort_by_key(|r| rank(r.kind));
            let n = g.node(id)?;
            Some(Related { id: id.to_string(), name: n.name.clone(), kind: n.kind.clone(), relations })
        })
        .collect();
    v.sort_by_key(|r| (rank(r.relations[0].kind), std::cmp::Reverse(r.relations.iter().map(|x| x.weight).sum::<u32>())));
    v
}

/// Everything that directly or indirectly requires one of `gone`.
fn dependents<'a>(edges: &[(&'a str, &'a str, &'a Edge)], gone: &str) -> BTreeSet<&'a str> {
    let mut out: BTreeSet<&str> = BTreeSet::new();
    let mut todo = vec![gone.to_string()];
    while let Some(x) = todo.pop() {
        for (from, to, e) in edges {
            if e.kind == "requires" && *to == x && *from != gone && out.insert(from) {
                todo.push(from.to_string());
            }
        }
    }
    out
}

fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [a] => a.to_string(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// `evidence`: how many pieces to keep per relation.
pub fn of(g: &Graph, node: &Node, evidence: usize) -> Usage {
    let edges = flat(g);
    compute(g, node, &edges, evidence)
}

fn compute(g: &Graph, node: &Node, edges: &[(&str, &str, &Edge)], evidence: usize) -> Usage {
    let id = g.owner(&node.id);
    // A mod bundled in several others is asked about as itself.
    let used_by = related(g, edges.iter().filter(|(_, to, _)| *to == id).map(|(from, _, e)| (*from, *e)), evidence);
    let uses = related(g, edges.iter().filter(|(from, to, _)| *from == id && *to != "minecraft").map(|(_, to, e)| (*to, *e)), evidence);
    let who = |f: &dyn Fn(&str) -> bool| -> Vec<&str> {
        used_by.iter().filter(|r| r.relations.iter().any(|x| f(x.kind))).map(|r| r.name.as_str()).collect()
    };
    let requires = who(&|k| k == "requires");
    let content = who(&|k| CONTENT.contains(&k));
    let compat = who(&|k| !matches!(k, "requires" | "incompatible" | "overrides") && !CONTENT.contains(&k));
    let (verdict, reason) = if !requires.is_empty() {
        ("required", format!("{} will not load without it", list(&requires)))
    } else if !content.is_empty() {
        ("used", format!("no mod requires it, but recipes or scripts of {} use it", list(&content)))
    } else if !compat.is_empty() {
        ("optional", format!("only optional support or config mentions in {}; they work without it", list(&compat)))
    } else if node.library {
        ("unused", "it looks like a library and nothing in this pack uses it".into())
    } else {
        ("unused", "no other mod uses it; it only adds its own content".into())
    };
    let gone = dependents(edges, id);
    let mut frees = Vec::new();
    for lib in g.nodes.iter().filter(|n| n.library && n.kind == "mod" && n.id != id) {
        let users: BTreeSet<&str> = edges.iter().filter(|(_, to, e)| *to == lib.id && !matches!(e.kind, "incompatible" | "overrides")).map(|(f, _, _)| *f).collect();
        if !users.is_empty() && users.iter().all(|u| *u == id || gone.contains(u)) && edges.iter().any(|(f, t, e)| *f == id && *t == lib.id && e.kind == "requires") {
            frees.push(lib.id.clone());
        }
    }
    Usage {
        id: node.id.clone(),
        name: node.name.clone(),
        kind: node.kind.clone(),
        file: node.file.clone(),
        library: node.library,
        verdict,
        reason,
        used_by,
        uses,
        breaks: gone.into_iter().map(str::to_string).collect(),
        frees,
    }
}

/// A mod's own content, for looking inside it.
pub fn content(node: &Node, max: usize) -> serde_json::Value {
    let d = &node.data;
    let recipes: Vec<_> = d
        .recipes
        .iter()
        .take(max)
        .map(|r| serde_json::json!({"file": r.file, "type": r.kind, "inputs": r.inputs, "outputs": r.outputs}))
        .collect();
    let tags: Vec<_> = d.tags.iter().take(max).map(|t| serde_json::json!({"id": t.id, "entries": t.values.len()})).collect();
    serde_json::json!({
        "items": d.items.iter().take(max).collect::<Vec<_>>(),
        "recipes": recipes,
        "tags": tags,
        "configs": node.configs,
        "totals": node.counts,
    })
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Hit {
    /// item | recipe | tag | config
    pub what: &'static str,
    pub id: String,
    /// Mod, script or data pack it belongs to.
    pub owner: String,
    pub owner_name: String,
    /// Recipes: makes | uses | (nothing: its name matches).
    #[serde(skip_serializing_if = "str::is_empty")]
    pub how: &'static str,
}

/// Find items, recipes (by name, ingredient or result), tags and configs. Exact matches come first.
pub fn search(g: &Graph, query: &str, max: usize) -> Vec<Hit> {
    let q = query.trim().to_ascii_lowercase();
    if q.len() < 2 {
        return vec![];
    }
    let rank = |id: &str| {
        let id = id.trim_start_matches('#').to_ascii_lowercase();
        let path = id.split_once(':').map_or(id.as_str(), |(_, p)| p);
        if id == q || path == q {
            0
        } else if path.starts_with(&q) || id.starts_with(&q) {
            1
        } else if id.contains(&q) {
            2
        } else {
            9
        }
    };
    let mut hits: Vec<(u8, u8, Hit)> = Vec::new();
    for n in &g.nodes {
        let mut add = |r: u8, group: u8, what: &'static str, id: &str, how: &'static str| {
            if r < 9 {
                hits.push((r, group, Hit { what, id: id.to_string(), owner: n.id.clone(), owner_name: n.name.clone(), how }));
            }
        };
        for i in &n.data.items {
            add(rank(i), 0, "item", i, "");
        }
        for r in &n.data.recipes {
            let short = r.file.splitn(4, '/').nth(3).unwrap_or(&r.file).trim_end_matches(".json");
            let best = |v: &[String]| v.iter().map(|i| rank(i)).min().unwrap_or(9);
            let (out, inp) = (best(&r.outputs), best(&r.inputs));
            if out < 9 {
                add(out, 1, "recipe", short, "makes");
            } else if inp < 9 {
                add(inp, 2, "recipe", short, "uses");
            } else {
                add(rank(short), 3, "recipe", short, "");
            }
        }
        for t in &n.data.tags {
            add(rank(&t.id), 4, "tag", &t.id, "");
        }
        for c in &n.configs {
            add(rank(c), 5, "config", c, "");
        }
    }
    hits.sort_by(|a, b| (a.0, a.1, a.2.id.len(), &a.2.id, &a.2.owner).cmp(&(b.0, b.1, b.2.id.len(), &b.2.id, &b.2.owner)));
    hits.dedup_by(|a, b| a.2 == b.2);
    // Keep some of each kind rather than a page of one.
    let mut per: BTreeMap<u8, usize> = BTreeMap::new();
    hits.retain(|(_, group, _)| {
        let c = per.entry(*group).or_default();
        *c += 1;
        *c <= max.div_ceil(4)
    });
    hits.truncate(max);
    hits.into_iter().map(|(_, _, h)| h).collect()
}

/// Every top-level mod, least used first.
pub fn all(g: &Graph) -> Vec<Usage> {
    let edges = flat(g);
    let rank = |v: &str| ["unused", "optional", "used", "required"].iter().position(|x| *x == v).unwrap_or(9);
    let mut v: Vec<Usage> =
        g.nodes.iter().filter(|n| matches!(n.kind.as_str(), "mod" | "library")).map(|n| compute(g, n, &edges, 0)).collect();
    v.sort_by(|a, b| rank(a.verdict).cmp(&rank(b.verdict)).then(b.library.cmp(&a.library)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}
