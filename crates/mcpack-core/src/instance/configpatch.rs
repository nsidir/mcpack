//! Apply structured key patches to config files of various formats.

use std::path::Path;

use crate::error::{Error, Result};
use crate::pack::edit::json_to_value;
use crate::util::{self, TextFile};

pub(crate) mod forgecfg;
pub(crate) mod json5;

/// Flatten a patch table into (path, value) pairs. Nested tables recurse; keys containing
/// dots are split (`"a.b" = 1` == `[a] b = 1`).
pub fn flatten(table: &toml::Table) -> Vec<(Vec<String>, toml::Value)> {
    let mut out = Vec::new();
    fn walk(prefix: &[String], t: &toml::Table, out: &mut Vec<(Vec<String>, toml::Value)>) {
        for (k, v) in t {
            let mut path = prefix.to_vec();
            path.extend(k.split('.').map(str::to_string));
            match v {
                toml::Value::Table(sub) => walk(&path, sub, out),
                other => out.push((path, other.clone())),
            }
        }
    }
    walk(&[], table, &mut out);
    out
}

pub fn toml_to_json(v: &toml::Value) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// String form for line-based formats (options.txt, .properties).
pub fn scalar_string(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        other => serde_json::to_string(&toml_to_json(other)).unwrap_or_default(),
    }
}

/// Patch `path`; returns whether a value changed. With `dry_run`, nothing is written.
pub fn patch(path: &Path, table: &toml::Table, dry_run: bool) -> Result<bool> {
    let pairs = flatten(table);
    if pairs.is_empty() {
        return Ok(false);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let existing = TextFile::read_if_exists(path)?;
    let old = existing.as_ref().map(|t| t.text.as_str()).unwrap_or("");
    let new = patch_text(&ext, old, &pairs).map_err(|e| match e {
        Error::Invalid(m) => Error::Invalid(format!("{}: {m}", path.display())),
        e => Error::Invalid(format!("{}: {e}", path.display())),
    })?;
    if existing.is_some() && new == old {
        return Ok(false);
    }
    if !dry_run {
        let bytes = existing.as_ref().map_or_else(|| new.clone().into_bytes(), |t| t.encode(&new));
        util::write_atomic(path, &bytes)?;
    }
    Ok(true)
}

fn patch_text(ext: &str, old: &str, pairs: &[(Vec<String>, toml::Value)]) -> Result<String> {
    let mut text = old.to_string();
    match ext {
        "json" | "json5" | "jsonc" | "mcmeta" => {
            for (p, v) in pairs {
                if let Some(t) = json5::set(&text, p, &toml_to_json(v))? {
                    text = t;
                }
            }
        }
        "toml" => {
            let mut doc: toml_edit::DocumentMut = old.parse()?;
            let mut changed = false;
            for (p, v) in pairs {
                changed |= set_toml(&mut doc, p, v)?;
            }
            // Writing it again can change white space, so only when there is a reason.
            if changed {
                text = doc.to_string();
            }
        }
        // Old Forge, recognised by its braces. In a file yet to be written only its entries have a category.
        "cfg" if forgecfg::is_forge_cfg(old) || (old.trim().is_empty() && pairs.iter().all(|(p, _)| p.len() > 1)) => {
            for (p, v) in pairs {
                text = forgecfg::set(&text, p, v)?;
            }
        }
        "conf" if old.lines().any(|l| l.trim_end().ends_with('{')) => {
            return Err(Error::Invalid("sections in .conf files are not supported; ship the whole file in overrides/ instead".into()));
        }
        "properties" | "cfg" | "conf" | "ini" => text = patch_lines(old, pairs, '='),
        "txt" => {
            // `options.txt` has `key:value`, `optionsshaders.txt` `key=value`.
            let first = old.lines().filter(|l| !l.trim_start().starts_with(['#', '!'])).find_map(|l| l.chars().find(|c| matches!(c, ':' | '=')));
            text = patch_lines(old, pairs, first.unwrap_or(':'));
        }
        other => {
            return Err(Error::Invalid(format!(
                "unsupported config format '.{other}' (supported: json, json5/jsonc, toml, properties, cfg, ini, txt); ship the whole file in overrides/ instead"
            )))
        }
    }
    Ok(text)
}

/// Returns whether the value was another one. Names in the file may contain dots.
fn set_toml(doc: &mut toml_edit::DocumentMut, path: &[String], v: &toml::Value) -> Result<bool> {
    let mut full: Vec<String> = Vec::new();
    let mut rest = path;
    let mut at: Option<&toml_edit::Item> = Some(doc.as_item());
    while !rest.is_empty() {
        let hit = at.and_then(|i| {
            let t = i.as_table_like()?;
            (1..=rest.len()).rev().find_map(|n| t.get(&rest[..n].join(".")).map(|i| (n, i)))
        });
        let (n, next) = hit.map_or((1, None), |(n, i)| (n, Some(i)));
        full.push(rest[..n].join("."));
        rest = &rest[n..];
        at = next;
    }
    let mut new = toml_to_json(v);
    if let Some(old) = at.and_then(|i| i.as_value()) {
        // `1.0` stays a decimal number when the patch says `2`.
        if let (Some(_), Some(i)) = (old.as_float(), new.as_i64()) {
            new = serde_json::json!(i as f64);
        }
        let old_json = toml::from_str::<toml::Table>(&format!("v = {}", old.to_string().trim())).ok().and_then(|t| t.get("v").map(toml_to_json));
        if old_json.is_some_and(|o| json5::same(&o, &new)) {
            return Ok(false);
        }
    }
    crate::pack::edit::set_path(doc.as_item_mut(), &full, toml_edit::Item::Value(json_to_value(&new)?))?;
    Ok(true)
}

fn patch_lines(text: &str, pairs: &[(Vec<String>, toml::Value)], sep: char) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (p, v) in pairs {
        let key = p.join(".");
        let val = scalar_string(v);
        let found = lines.iter_mut().filter(|l| !l.trim_start().starts_with(['#', '!'])).find_map(|l| {
            let at = l.find(sep)?;
            (l[..at].trim() == key).then_some((at, l))
        });
        match found {
            Some((at, line)) => {
                let old = &line[at + sep.len_utf8()..];
                if old.trim() != val {
                    let space = old.len() - old.trim_start().len();
                    *line = format!("{}{}{val}", &line[..at + sep.len_utf8()], &old[..space]);
                }
            }
            None => lines.push(format!("{key}{sep}{val}")),
        }
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> toml::Table {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn json_patch() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("c.json");
        std::fs::write(&f, "{\"quality\": {\"weather\": \"FANCY\", \"x\": 1}, // c\n \"keep\": true,}").unwrap();
        assert!(patch(&f, &t(r#""quality.weather" = "FAST""#), false).unwrap());
        let v = json5::parse(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["quality"]["weather"], "FAST");
        assert_eq!(v["quality"]["x"], 1);
        assert_eq!(v["keep"], true);
        // Idempotent.
        assert!(!patch(&f, &t(r#""quality.weather" = "FAST""#), false).unwrap());
        assert!(std::fs::read_to_string(&f).unwrap().contains("}, // c\n"), "comments stay");
    }

    #[test]
    fn toml_and_props_patch() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("c.toml");
        std::fs::write(&f, "# keep me\n[general]\nenabled = false\n").unwrap();
        assert!(patch(&f, &t("general = { enabled = true, level = 3 }"), false).unwrap());
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("# keep me"));
        let v: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(v["general"]["enabled"].as_bool(), Some(true));
        assert_eq!(v["general"]["level"].as_integer(), Some(3));

        let p = d.path().join("x.properties");
        std::fs::write(&p, "# c\na=1\nb=2\n").unwrap();
        assert!(patch(&p, &t("b = 5\nc = \"z\""), false).unwrap());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "# c\na=1\nb=5\nc=z\n");
    }

    /// Mods on Windows write `\r\n`. That used to count as a change of the pack at every sync, and
    /// asked for a restart each time.
    #[test]
    fn windows_line_ends_are_no_change() {
        let d = tempfile::tempdir().unwrap();
        for (name, text, same, other, want) in [
            ("a.properties", "a=1\r\nb = 2\r\n", "b = 2", "b = 3", "a=1\r\nb = 3\r\n"),
            ("a.toml", "[x]\r\n\tb = 2 # two\r\n", "x.b = 2", "x.b = 3", "[x]\r\n\tb = 3 # two\r\n"),
            ("a.cfg", "general {\r\n    I:b=2\r\n}\r\n", "general.b = 2", "general.b = 3", "general {\r\n    I:b=3\r\n}\r\n"),
            ("a.json", "{\r\n  \"b\": 2\r\n}", "b = 2", "b = 3", "{\r\n  \"b\": 3\r\n}"),
        ] {
            let f = d.path().join(name);
            std::fs::write(&f, text).unwrap();
            assert!(!patch(&f, &t(same), false).unwrap(), "{name}");
            assert_eq!(std::fs::read_to_string(&f).unwrap(), text, "{name}");
            assert!(patch(&f, &t(other), false).unwrap(), "{name}");
            assert_eq!(std::fs::read_to_string(&f).unwrap(), want, "{name}");
        }
    }

    #[test]
    fn toml_names_with_dots_and_numbers() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("c.toml");
        std::fs::write(&f, "[rules]\n\"minecraft:over.world\" = 1.0\nlist = [1, 2]\n").unwrap();
        assert!(!patch(&f, &t(r#""rules.minecraft:over.world" = 1"#), false).unwrap());
        assert!(!patch(&f, &t("rules.list = [1, 2]"), false).unwrap());
        assert!(patch(&f, &t(r#""rules.minecraft:over.world" = 3"#), false).unwrap());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "[rules]\n\"minecraft:over.world\" = 3.0\nlist = [1, 2]\n");
    }

    #[test]
    fn other_line_formats() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("optionsshaders.txt");
        std::fs::write(&f, "#x\nshaderPack=a.zip\n").unwrap();
        assert!(patch(&f, &t("shaderPack = \"BSL.zip\""), false).unwrap());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "#x\nshaderPack=BSL.zip\n");
        let f = d.path().join("plain.cfg");
        assert!(patch(&f, &t("a = 1"), false).unwrap());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "a=1\n");
        let f = d.path().join("x.yaml");
        assert!(patch(&f, &t("a = 1"), false).unwrap_err().to_string().contains("overrides/"));
    }

    #[test]
    fn dry_run_does_not_write() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("new.json");
        assert!(patch(&f, &t("a = 1"), true).unwrap());
        assert!(!f.exists());
    }
}
