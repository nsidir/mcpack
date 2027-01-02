//! `.cfg` files of Forge up to 1.12.2: categories in braces that hold typed entries.
//!
//! ```text
//! general {
//!     # Comment
//!     B:enabled=true
//!     S:"with spaces" <
//!         one
//!         two
//!      >
//! }
//! ```
//!
//! Forge gives up on a file with a line it cannot read: it renames it and starts again with the
//! defaults. So everything here has to fit exactly.

use crate::error::{Error, Result};

/// Does this text look like one?
pub fn is_forge_cfg(text: &str) -> bool {
    text.lines().map(str::trim).any(|l| !l.starts_with('#') && (l.ends_with('{') || entry(l).is_some()))
}

/// `B:name=value`, `S:"a name" <`: the type, the name, and where the value starts (`None`: a list).
fn entry(line: &str) -> Option<(char, String, Option<usize>)> {
    let l = line.trim_start();
    let lead = line.len() - l.len();
    let ty = l.chars().next().filter(|c| c.is_ascii_uppercase())?;
    let rest = l[1..].strip_prefix(':')?;
    let (name, after) = match rest.strip_prefix('"') {
        Some(q) => {
            let end = q.find('"')?;
            (q[..end].to_string(), end + 2)
        }
        None => {
            let end = rest.find(['=', '<', ' '])?;
            (rest[..end].to_string(), end)
        }
    };
    let tail = &rest[after..];
    match tail.trim_start().chars().next()? {
        '=' => Some((ty, name, Some(lead + 2 + after + tail.find('=')? + 1))),
        '<' => Some((ty, name, None)),
        _ => None,
    }
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

/// Names with other characters are quoted.
fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "._-".contains(c)) {
        s.to_string()
    } else {
        format!("\"{s}\"")
    }
}

fn type_of(v: &toml::Value) -> char {
    match v {
        toml::Value::Boolean(_) => 'B',
        toml::Value::Integer(_) => 'I',
        toml::Value::Float(_) => 'D',
        toml::Value::Array(a) => a.first().map_or('S', type_of),
        _ => 'S',
    }
}

fn items(v: &toml::Value) -> Option<Vec<String>> {
    v.as_array().map(|a| a.iter().map(super::scalar_string).collect())
}

/// Set one value. `path`: the categories and the name.
pub fn set(text: &str, path: &[String], v: &toml::Value) -> Result<String> {
    let wanted = path.join(".");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    // Open categories, as (full name, line of the opening brace).
    let mut open: Vec<(String, usize)> = Vec::new();
    // Where the entry would go: the innermost existing category that is a start of `wanted`.
    let mut best: Option<(String, usize, usize)> = None;
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim().to_string();
        if t.is_empty() || t.starts_with('#') || t.starts_with('~') {
            i += 1;
            continue;
        }
        if let Some(name) = t.strip_suffix('{') {
            let name = unquote(name);
            let full = open.last().map_or_else(|| name.clone(), |(p, _)| format!("{p}.{name}"));
            open.push((full, i));
        } else if t == "}" {
            if let Some((full, at)) = open.pop() {
                let fits = wanted.strip_prefix(&full).is_some_and(|r| r.starts_with('.'));
                if fits && best.as_ref().is_none_or(|(b, _, _)| b.len() < full.len()) {
                    best = Some((full, at, i));
                }
            }
        } else if let Some((ty, name, value_at)) = entry(&lines[i]) {
            let full = open.last().map_or_else(|| name.clone(), |(p, _)| format!("{p}.{name}"));
            // A list goes on until the line with `>`.
            let end = match value_at {
                Some(_) => i,
                None => (i..lines.len()).find(|n| lines[*n].trim() == ">" || (*n == i && lines[i].trim_end().ends_with('>'))).unwrap_or(i),
            };
            if full.eq_ignore_ascii_case(&wanted) {
                let indent: String = lines[i].chars().take_while(|c| c.is_whitespace()).collect();
                let new = match (value_at, items(v)) {
                    (Some(at), None) => vec![format!("{}{}", &lines[i][..at], super::scalar_string(v))],
                    (_, list) => list_lines(&indent, ty, &name, &list.unwrap_or_else(|| vec![super::scalar_string(v)])),
                };
                lines.splice(i..=end, new);
                return Ok(lines.join("\n") + "\n");
            }
            i = end;
        }
        i += 1;
    }

    let (name, cats) = path.split_last().ok_or_else(|| Error::Invalid("empty path".into()))?;
    if cats.is_empty() {
        return Err(Error::Invalid(format!("'{name}' needs its category in front, like \"general.{name}\"")));
    }
    let new = |indent: &str, name: &str| match items(v) {
        Some(list) => list_lines(indent, type_of(v), name, &list),
        None => vec![format!("{indent}{}:{}={}", type_of(v), quote(name), super::scalar_string(v))],
    };
    match best {
        Some((full, at, close)) => {
            let indent = lines[at].chars().take_while(|c| c.is_whitespace()).collect::<String>();
            let rest: Vec<String> = wanted[full.len() + 1..].split('.').map(str::to_string).collect();
            let block = nested(&format!("{indent}    "), &rest, &new);
            lines.splice(close..close, block);
        }
        None => {
            if lines.is_empty() {
                lines.push("# Configuration file".into());
            }
            lines.push(String::new());
            lines.extend(nested("", path, &new));
        }
    }
    Ok(lines.join("\n") + "\n")
}

/// The entry inside new categories.
fn nested(indent: &str, path: &[String], entry: &dyn Fn(&str, &str) -> Vec<String>) -> Vec<String> {
    match path {
        [] => vec![],
        [name] => entry(indent, name),
        [cat, rest @ ..] => {
            let mut v = vec![format!("{indent}{} {{", quote(cat))];
            v.extend(nested(&format!("{indent}    "), rest, entry));
            v.push(format!("{indent}}}"));
            v
        }
    }
}

fn list_lines(indent: &str, ty: char, name: &str, list: &[String]) -> Vec<String> {
    let mut v = vec![format!("{indent}{ty}:{} <", quote(name))];
    v.extend(list.iter().map(|x| format!("{indent}    {x}")));
    v.push(format!("{indent} >"));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# Configuration file\n\nclient {\n    # Some = { comment\n    B:zoom=false\n    I:range <\n        2\n        4\n     >\n    S:\"a name\"=x\n\n    sub {\n        D:factor=1.0\n    }\n\n}\n\n\ngeneral {\n    B:zoom=true\n    B:a.b=true\n}\n\n\n";

    fn set_s(text: &str, path: &str, v: impl Into<toml::Value>) -> String {
        set(text, &path.split('.').map(str::to_string).collect::<Vec<_>>(), &v.into()).unwrap()
    }

    #[test]
    fn replaces_values_in_their_category() {
        assert!(is_forge_cfg(FILE));
        assert!(!is_forge_cfg("a=1\nb=2\n"));
        let trim = |s: String| s.trim_end().to_string();
        let old = FILE.trim_end();
        assert_eq!(trim(set_s(FILE, "client.zoom", true)), old.replace("zoom=false", "zoom=true"));
        assert_eq!(trim(set_s(FILE, "general.zoom", false)), old.replace("zoom=true", "zoom=false"));
        assert_eq!(trim(set_s(FILE, "client.sub.factor", 2.5)), old.replace("factor=1.0", "factor=2.5"));
        assert_eq!(trim(set_s(FILE, "client.a name", "y")), old.replace("name\"=x", "name\"=y"));
        assert_eq!(trim(set_s(FILE, "general.a.b", false)), old.replace("a.b=true", "a.b=false"));
        let list = toml::Value::Array(vec![7.into(), 8.into(), 9.into()]);
        assert_eq!(trim(set_s(FILE, "client.range", list)), old.replace("        2\n        4\n", "        7\n        8\n        9\n"));
    }

    #[test]
    fn adds_entries_where_forge_expects_them() {
        let out = set_s(FILE, "general.new one", 5);
        assert!(out.contains("    B:a.b=true\n    I:\"new one\"=5\n}\n"), "{out}");
        let out = set_s(FILE, "client.sub.deep.x", true);
        assert!(out.contains("        D:factor=1.0\n        deep {\n            B:x=true\n        }\n    }\n"), "{out}");
        let out = set_s("", "general.x", "text");
        assert_eq!(out, "# Configuration file\n\ngeneral {\n    S:x=text\n}\n");
        assert!(set("", &["x".to_string()], &1.into()).is_err());
    }
}
