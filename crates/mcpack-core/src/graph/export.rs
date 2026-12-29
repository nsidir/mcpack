//! The graph in formats other tools read.

use std::fmt::Write;

use serde_json::json;

use super::{Graph, Run};

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Graphviz.
pub fn dot(g: &Graph) -> String {
    let mut o = String::from("digraph mods {\n  rankdir=LR;\n  node [shape=box, style=rounded];\n");
    for n in &g.nodes {
        let _ = writeln!(o, "  {} [label={}];", quote(&n.id), quote(&n.name));
    }
    for e in &g.edges {
        let _ = writeln!(o, "  {} -> {} [label={}, weight={}];", quote(&e.from), quote(&e.to), quote(e.kind), e.weight);
    }
    o + "}\n"
}

/// GraphML (Gephi, yEd, Cytoscape).
pub fn graphml(g: &Graph) -> String {
    let mut o = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\n  <key id=\"name\" for=\"node\" attr.name=\"name\" attr.type=\"string\"/>\n  <key id=\"kind\" for=\"node\" attr.name=\"kind\" attr.type=\"string\"/>\n  <key id=\"cluster\" for=\"node\" attr.name=\"cluster\" attr.type=\"int\"/>\n  <key id=\"rel\" for=\"edge\" attr.name=\"relation\" attr.type=\"string\"/>\n  <key id=\"weight\" for=\"edge\" attr.name=\"weight\" attr.type=\"int\"/>\n  <graph edgedefault=\"directed\">\n",
    );
    for n in &g.nodes {
        let _ = writeln!(o, "    <node id=\"{}\"><data key=\"name\">{}</data><data key=\"kind\">{}</data><data key=\"cluster\">{}</data></node>", xml(&n.id), xml(&n.name), n.kind, n.cluster);
    }
    for e in &g.edges {
        let _ = writeln!(o, "    <edge source=\"{}\" target=\"{}\"><data key=\"rel\">{}</data><data key=\"weight\">{}</data></edge>", xml(&e.from), xml(&e.to), e.kind, e.weight);
    }
    o + "  </graph>\n</graphml>\n"
}

/// One row per relation.
pub fn csv(g: &Graph) -> String {
    let cell = |s: &str| if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
    let mut o = String::from("from,to,relation,count,versions,example\n");
    for e in &g.edges {
        let ex = e.evidence.first().map(|x| x.text.clone()).unwrap_or_default();
        let _ = writeln!(o, "{},{},{},{},{},{}", cell(&e.from), cell(&e.to), e.kind, e.weight, cell(e.versions.as_deref().unwrap_or("")), cell(&ex));
    }
    o
}

/// The scan as a Chrome trace (chrome://tracing, Perfetto): one row per worker.
pub fn trace(run: &Run) -> String {
    let mut ev = vec![json!({"ph": "M", "pid": 1, "tid": 0, "name": "thread_name", "args": {"name": "stages"}})];
    for s in &run.stages {
        ev.push(json!({"ph": "X", "pid": 1, "tid": 0, "name": s.name, "ts": s.start_ms * 1e3, "dur": s.ms * 1e3}));
    }
    for j in &run.jars {
        ev.push(json!({"ph": "X", "pid": 1, "tid": j.worker + 1, "name": j.file, "ts": j.start_ms * 1e3, "dur": j.ms * 1e3, "args": {"bytes": j.size, "entries": j.entries}}));
    }
    json!({"traceEvents": ev}).to_string()
}
