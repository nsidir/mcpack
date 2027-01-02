//! What changed between two versions of a text: which settings, and which lines.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::instance::configpatch::{forgecfg, json5, toml_to_json};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeyChange {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// Lines that changed, with some around them.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Hunk {
    /// First line in the old and in the new text, from 1.
    pub old: usize,
    pub new: usize,
    /// Each begins with ` ` (same), `-` (old) or `+` (new).
    pub lines: Vec<String>,
}

/// Unchanged lines shown around a change.
const AROUND: usize = 3;
/// A table of this many cells at most; beyond, a changed part counts as replaced as a whole.
const MAX_CELLS: usize = 4_000_000;
const MAX_LINE: usize = 400;

// ------------------------------------------------------------------ settings

/// The settings of a config file: `general.enabled` → `true`. `None` when it is of no known kind.
pub fn settings(name: &str, text: &str) -> Option<BTreeMap<String, String>> {
    let file = name.rsplit('/').next().unwrap_or(name).to_lowercase();
    let ext = file.rsplit_once('.').map_or("", |(_, e)| e);
    let mut out = BTreeMap::new();
    match ext {
        "txt" if file.starts_with("options") => pairs(text, &[':'], &mut out),
        "toml" => flat("", &toml_to_json(&toml::Value::Table(text.parse().ok()?)), &mut out),
        "json" | "json5" | "jsonc" | "mcmeta" => flat("", &serde_json::from_str(text).ok().or_else(|| json5::parse(text).ok())?, &mut out),
        "properties" => pairs(text, &['=', ':'], &mut out),
        "cfg" if forgecfg::is_forge_cfg(text) => forge(text, &mut out),
        "cfg" | "conf" | "ini" | "txt" => pairs(text, &['='], &mut out),
        _ => return None,
    }
    (!out.is_empty()).then_some(out)
}

fn pairs(text: &str, split: &[char], out: &mut BTreeMap<String, String>) {
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with(['#', '!', ';'])) {
        if let Some((k, v)) = l.split_once(split) {
            out.insert(k.trim().into(), v.trim().into());
        }
    }
}

fn flat(at: &str, v: &Value, out: &mut BTreeMap<String, String>) {
    let below = |k: &str| if at.is_empty() { k.to_string() } else { format!("{at}.{k}") };
    match v {
        Value::Object(o) if !o.is_empty() => o.iter().for_each(|(k, x)| flat(&below(k), x, out)),
        // Lists of simple values read best in one piece.
        Value::Array(a) if a.iter().any(|x| x.is_object() || x.is_array()) => a.iter().enumerate().for_each(|(i, x)| flat(&format!("{at}[{i}]"), x, out)),
        Value::String(s) => drop(out.insert(at.into(), s.clone())),
        other => drop(out.insert(at.into(), other.to_string())),
    }
}

/// Forge up to 1.12.2: `general { B:enabled=true, S:list < … > }`.
fn forge(text: &str, out: &mut BTreeMap<String, String>) {
    let mut at: Vec<String> = Vec::new();
    let mut list: Option<(String, Vec<String>)> = None;
    let clean = |s: &str| s.trim().trim_matches('"').to_string();
    for l in text.lines().map(str::trim) {
        if let Some((key, mut items)) = list.take() {
            match l {
                ">" => drop(out.insert(key, items.join(", "))),
                _ => {
                    items.push(l.into());
                    list = Some((key, items));
                }
            }
            continue;
        }
        if l.is_empty() || l.starts_with(['#', '~']) {
            continue;
        }
        let key = |name: &str| at.iter().cloned().chain([clean(name)]).collect::<Vec<_>>().join(".");
        if l == "}" {
            at.pop();
        } else if let Some(name) = l.strip_suffix('{') {
            at.push(clean(name));
        } else if let Some(rest) = l.get(2..).filter(|_| l.as_bytes()[1] == b':') {
            if let Some(name) = rest.strip_suffix('<') {
                list = Some((key(name), vec![]));
            } else if let Some((name, v)) = rest.split_once('=') {
                out.insert(key(name), v.into());
            }
        }
    }
}

/// Settings that are different, then those that are gone, then new ones: of these, a game adds hundreds at once.
pub fn keys(name: &str, old: &str, new: &str) -> Option<Vec<KeyChange>> {
    let (a, b) = (settings(name, old)?, settings(name, new)?);
    let mut out: Vec<KeyChange> = Vec::new();
    for (k, v) in &a {
        if b.get(k) != Some(v) {
            out.push(KeyChange { key: k.clone(), from: Some(v.clone()), to: b.get(k).cloned() });
        }
    }
    out.sort_by_key(|c| c.to.is_none());
    out.extend(b.iter().filter(|(k, _)| !a.contains_key(*k)).map(|(k, v)| KeyChange { key: k.clone(), from: None, to: Some(v.clone()) }));
    Some(out)
}

/// `#Sat Jan 02 05:33:20 CET 2027`, as Java writes it on top of every properties file.
fn is_date(line: &str) -> bool {
    let w: Vec<&str> = line.trim_start_matches('#').split_whitespace().collect();
    line.starts_with('#') && w.len() == 6 && w[0].len() == 3 && w[1].len() == 3 && w[3].split(':').filter(|n| n.len() == 2 && n.parse::<u8>().is_ok()).count() == 3 && w[5].parse::<u16>().is_ok()
}

/// Nobody changed this: a program wrote the same again, with another date on top or in another order.
pub fn only_dates(name: &str, old: &str, new: &str) -> bool {
    let lines = |t: &'_ str| -> Vec<String> { t.lines().filter(|l| !is_date(l)).map(|l| l.trim_end().trim_end_matches(',').to_string()).collect() };
    let (mut a, mut b) = (lines(old), lines(new));
    a == b || (a.len() == b.len() && keys(name, old, new).is_some_and(|k| k.is_empty()) && {
        a.sort_unstable();
        b.sort_unstable();
        a == b
    })
}

// ------------------------------------------------------------------ lines

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Same,
    Old,
    New,
}

/// The shortest way from one list of lines to the other.
fn steps(a: &[&str], b: &[&str]) -> Vec<Op> {
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let mut out = vec![Op::Same; start];
    if ma.len().saturating_mul(mb.len()) > MAX_CELLS {
        out.extend(std::iter::repeat_n(Op::Old, ma.len()));
        out.extend(std::iter::repeat_n(Op::New, mb.len()));
    } else {
        // Length of the longest common part of what follows.
        let w = mb.len() + 1;
        let mut t = vec![0u32; (ma.len() + 1) * w];
        for i in (0..ma.len()).rev() {
            for j in (0..mb.len()).rev() {
                t[i * w + j] = if ma[i] == mb[j] { t[(i + 1) * w + j + 1] + 1 } else { t[(i + 1) * w + j].max(t[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < ma.len() || j < mb.len() {
            if i < ma.len() && j < mb.len() && ma[i] == mb[j] {
                (i, j) = (i + 1, j + 1);
                out.push(Op::Same);
            } else if i < ma.len() && (j == mb.len() || t[(i + 1) * w + j] >= t[i * w + j + 1]) {
                i += 1;
                out.push(Op::Old);
            } else {
                j += 1;
                out.push(Op::New);
            }
        }
    }
    out.extend(std::iter::repeat_n(Op::Same, end));
    out
}

pub fn hunks(old: &str, new: &str) -> Vec<Hunk> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let ops = steps(&a, &b);
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| **o != Op::Same).map(|(i, _)| i).collect();
    let mut out: Vec<Hunk> = Vec::new();
    // Ranges of steps to show; those that touch become one.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for c in changed {
        let (from, to) = (c.saturating_sub(AROUND), (c + AROUND + 1).min(ops.len()));
        match ranges.last_mut() {
            Some(r) if from <= r.1 => r.1 = to,
            _ => ranges.push((from, to)),
        }
    }
    let (mut i, mut j, mut at) = (0, 0, 0);
    for (from, to) in ranges {
        for op in &ops[at..from] {
            i += (*op != Op::New) as usize;
            j += (*op != Op::Old) as usize;
        }
        let mut h = Hunk { old: i + 1, new: j + 1, lines: Vec::new() };
        for op in &ops[from..to] {
            let (sign, line) = match op {
                Op::Same => (' ', a[i]),
                Op::Old => ('-', a[i]),
                Op::New => ('+', b[j]),
            };
            h.lines.push(std::iter::once(sign).chain(line.chars().take(MAX_LINE)).collect());
            i += (*op != Op::New) as usize;
            j += (*op != Op::Old) as usize;
        }
        out.push(h);
        at = to;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl";
        let new = "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm";
        let h = hunks(old, new);
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].old, h[0].lines.join("|")), (1, " a|-b|+B| c| d| e".into()));
        assert_eq!((h[1].old, h[1].new, h[1].lines.join("|")), (10, 10, " j| k| l|+m".into()));
        assert!(hunks(old, old).is_empty() && hunks("", "").is_empty());
        assert_eq!(hunks("", "x")[0].lines, ["+x"]);
        // Too long to compare line by line, but never too long for an answer.
        let many = |p: &str| (0..3000).map(|i| format!("{p}{i}\n")).collect::<String>();
        assert_eq!(hunks(&many("a"), &many("b"))[0].lines.len(), 6000);
    }

    #[test]
    fn written_again_is_not_changed() {
        let p = |date: &str, x: &str| format!("#Iris\n#{date}\n{x}\n");
        let (monday, tuesday) = ("Mon Jan 04 05:33:20 CET 2027", "Tue Jan 05 15:03:02 GMT+01:00 2027");
        assert!(only_dates("a.properties", &p(monday, "x=1\ny=2"), &p(tuesday, "x=1\ny=2")));
        assert!(only_dates("a.properties", &p(monday, "x=1\ny=2"), &p(tuesday, "y=2\nx=1")));
        assert!(only_dates("a.json", "{\n \"a\": 1,\n \"b\": 2\n}", "{\n \"b\": 2,\n \"a\": 1\n}"));
        assert!(!only_dates("a.properties", &p(monday, "x=1"), &p(monday, "x=2")));
        // A comment of a person is worth keeping, and the order of a list can matter.
        assert!(!only_dates("a.properties", &p(monday, "x=1"), &p("my notes", "x=1")));
        assert!(!only_dates("a.json", "{\"l\": [\n1,\n2\n]}", "{\"l\": [\n2,\n1\n]}"));
        assert!(!only_dates("a.txt2", "b\na", "a\nb"));
        assert!(!is_date("#Sat Jan 02 is a good day") && !is_date("# a b c d e f") && is_date("#Sat Jan 02 05:33:20 CET 2027"));
    }

    #[test]
    fn settings_by_name() {
        let change = |name: &str, a: &str, b: &str| keys(name, a, b).unwrap().into_iter().map(|k| format!("{}: {:?} -> {:?}", k.key, k.from, k.to)).collect::<Vec<_>>();
        let o = |a: &str, b: &str| format!("{}: {:?} -> {:?}", a, b.split_once('>').map(|x| x.0), b.split_once('>').map(|x| x.1));
        // Another order is no change.
        assert_eq!(change("run/default/options.txt", "key_key.jump:key.keyboard.space\nfov:0.0\n", "fov:0.0\nkey_key.jump:key.keyboard.j"), [o("key_key.jump", "key.keyboard.space>key.keyboard.j")]);
        assert_eq!(change("a.toml", "[a]\nb = 1\nc = [1, 2]", "[a]\nb = 2\nc = [1, 2]\n"), [o("a.b", "1>2")]);
        assert_eq!(change("a.json", r#"{"x": {"y": true}, "l": [{"z": 1}]}"#, "{ // new\n\"x\": {\"y\": true}, \"l\": [{\"z\": 3}]}"), [o("l[0].z", "1>3")]);
        assert_eq!(change("a.properties", "#Mon\nx=1", "#Tue\nx=1"), Vec::<String>::new());
        let cfg = |v: &str| format!("# c\ngeneral {{\n    sub {{\n        B:on={v}\n    }}\n    S:\"my list\" <\n        {v}\n        b\n     >\n}}\n");
        assert_eq!(change("a.cfg", &cfg("true"), &cfg("false")), [o("general.my list", "true, b>false, b"), o("general.sub.on", "true>false")]);
        let order: Vec<String> = keys("options.txt", "b:1\nc:1\nd:1", "a:1\nc:2\nd:1").unwrap().into_iter().map(|k| k.key).collect();
        assert_eq!(order, ["c", "b", "a"]);
        assert!(keys("a.bin", "", "").is_none() && keys("a.json", "{", "{}").is_none());
    }
}
