//! References to mods in plain text: config files and scripts.

use std::collections::BTreeMap;

/// How a text mentions a namespace or mod id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mentions {
    /// `create:andesite_alloy` → namespace `create` → (times, examples).
    pub ids: BTreeMap<String, (usize, Vec<String>)>,
    /// Words that stand alone as a key or value (`"create"`, `create = true`, `@create`) → (times, line).
    pub words: BTreeMap<String, (usize, String)>,
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Strip a comment that takes the whole line.
fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with("//") || t.starts_with("/*") || t.starts_with("* ") || t.starts_with(';')
}

const MAX_EXAMPLES: usize = 12;

/// Scan text for ids and stand-alone words. `known` decides which names are kept.
pub fn scan(text: &str, known: &dyn Fn(&str) -> bool) -> Mentions {
    let mut m = Mentions::default();
    for line in text.lines() {
        if is_comment(line) {
            continue;
        }
        let line = if line.len() > 20_000 { &line[..line.char_indices().take_while(|(i, _)| *i < 20_000).last().map_or(0, |(i, _)| i)] } else { line };
        ids(line, known, &mut m);
        words(line, known, &mut m);
    }
    m
}

fn ids(line: &str, known: &dyn Fn(&str) -> bool, m: &mut Mentions) {
    let b = line.as_bytes();
    let mut from = 0;
    while let Some(off) = line[from..].find(':') {
        let i = from + off;
        from = i + 1;
        let mut s = i;
        while s > 0 && (word_byte(b[s - 1]) || b[s - 1] == b'.') {
            s -= 1;
        }
        let ns = &line[s..i];
        // The path must follow directly and look like one (`https://`, `key: value` do not).
        let mut e = i + 1;
        while e < b.len() && (word_byte(b[e]) || matches!(b[e], b'/' | b'.')) {
            e += 1;
        }
        let path = &line[i + 1..e];
        if ns.len() < 2 || path.is_empty() || path.starts_with('/') || path.bytes().all(|c| c.is_ascii_digit()) {
            // `*` globs: `create:*`
            if !(ns.len() >= 2 && b.get(i + 1) == Some(&b'*')) {
                continue;
            }
        }
        let key = ns.to_ascii_lowercase();
        if known(&key) {
            let e = m.ids.entry(key).or_default();
            e.0 += 1;
            let ex = format!("{ns}:{}", if path.is_empty() { "*" } else { path });
            if e.1.len() < MAX_EXAMPLES && !e.1.contains(&ex) {
                e.1.push(ex);
            }
        }
    }
}

fn words(line: &str, known: &dyn Fn(&str) -> bool, m: &mut Mentions) {
    let mut add = |w: &str| {
        let key = w.to_ascii_lowercase();
        if w.len() >= 3 && known(&key) {
            let e = m.words.entry(key).or_default();
            e.0 += 1;
            if e.1.is_empty() {
                e.1 = line.trim().chars().take(120).collect();
            }
        }
    };
    let t = line.trim().trim_end_matches(',');
    // Quoted: "create", '@create', `create`
    for q in ['"', '\'', '`'] {
        let mut parts = t.split(q);
        parts.next();
        while let Some(inner) = parts.next() {
            let w = inner.trim_start_matches('@');
            if !w.is_empty() && w.bytes().all(word_byte) {
                add(w);
            }
            if parts.next().is_none() {
                break;
            }
        }
    }
    // Bare key (`create = true`, `B:create=true`) or a list entry on its own line.
    let (key, has_value) = match t.split_once('=') {
        Some((k, _)) => (k.trim(), true),
        None => (t, false),
    };
    let key = if has_value && key.len() > 2 && key.as_bytes()[1] == b':' { &key[2..] } else { key };
    if !key.is_empty() && key.bytes().all(word_byte) {
        add(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(t: &str) -> Mentions {
        scan(t, &|n| matches!(n, "create" | "jei" | "thermal" | "https" | "key"))
    }

    #[test]
    fn finds_ids() {
        let m = run("list = [\"create:andesite_alloy\", \"create:zinc\", \"other:x\"]\nS:item=thermal:wrench:3\nurl = https://a.b\nkey: value\nall: create:*");
        assert_eq!(m.ids["create"].0, 3);
        assert_eq!(m.ids["create"].1, ["create:andesite_alloy", "create:zinc", "create:*"]);
        assert_eq!(m.ids["thermal"].1, ["thermal:wrench"]);
        assert!(!m.ids.contains_key("https") && !m.ids.contains_key("key"));
    }

    #[test]
    fn finds_words_but_not_prose_or_comments() {
        let m = run("# create is great\n// \"create\"\ntext = \"works with create well\"\n\"jei\": true,\nB:thermal=false");
        assert_eq!(m.words.keys().collect::<Vec<_>>(), ["jei", "thermal"]);
        let m = run("mods = ['@create']\nPlatform.isLoaded('jei')\n    thermal\n");
        assert_eq!(m.words.keys().collect::<Vec<_>>(), ["create", "jei", "thermal"]);
    }
}
