//! Change single values in JSON, JSON with comments or JSON5, and leave every other byte as it is:
//! these files are full of comments that explain the settings.

use serde_json::Value;

use crate::error::{Error, Result};

struct Node {
    start: usize,
    end: usize,
    kind: Kind,
}

enum Kind {
    /// Members (name, where the name starts, value) and whether the last one is followed by a comma.
    Object(Vec<(String, usize, Node)>, bool),
    Array(Vec<Node>, bool),
    Scalar(Value),
}

/// Parse leniently: comments, trailing commas, unquoted and single-quoted names, raw line breaks in strings.
pub fn parse(text: &str) -> Result<Value> {
    Ok(to_value(&Parser::document(text)?))
}

fn to_value(n: &Node) -> Value {
    match &n.kind {
        Kind::Object(m, _) => Value::Object(m.iter().map(|(k, _, v)| (k.clone(), to_value(v))).collect()),
        Kind::Array(a, _) => Value::Array(a.iter().map(to_value).collect()),
        Kind::Scalar(v) => v.clone(),
    }
}

/// Set one value; `None` when it already has it. Members that are missing on the way are added.
/// A name in the file may contain the dots that separate the parts of `path`.
pub fn set(text: &str, path: &[String], new: &Value) -> Result<Option<String>> {
    if text.trim().is_empty() {
        return Ok(Some(pretty(&nest(path, new), "") + "\n"));
    }
    let root = Parser::document(text)?;
    let mut at = &root;
    let mut rest = path;
    let mut indent = String::new();
    while !rest.is_empty() {
        match &at.kind {
            Kind::Object(members, comma) => {
                let known = (1..=rest.len()).rev().find_map(|n| {
                    let name = rest[..n].join(".");
                    members.iter().find(|m| m.0 == name).map(|m| (n, m))
                });
                let Some((n, member)) = known else {
                    let (name, tail) = rest.split_first().expect("not empty");
                    let inner = members.first().map_or_else(|| format!("{indent}  "), |m| indent_at(text, m.1));
                    let item = format!("{}: {}", Value::String(name.clone()), pretty(&nest(tail, new), &inner));
                    return Ok(Some(insert(text, at, members.last().map(|m| m.2.end), *comma, &item, &inner, &indent)));
                };
                indent = indent_at(text, member.1);
                at = &member.2;
                rest = &rest[n..];
            }
            Kind::Array(items, comma) => {
                let Ok(i) = rest[0].parse::<usize>() else {
                    return Err(Error::Invalid(format!("'{}' is a list: give the position in it (0 = first), not '{}'", path[..path.len() - rest.len()].join("."), rest[0])));
                };
                if i == items.len() {
                    let inner = items.first().map_or_else(|| format!("{indent}  "), |n| indent_at(text, n.start));
                    let item = pretty(&nest(&rest[1..], new), &inner);
                    return Ok(Some(insert(text, at, items.last().map(|n| n.end), *comma, &item, &inner, &indent)));
                }
                at = items.get(i).ok_or_else(|| Error::Invalid(format!("position {i} is past the end of the list (it has {})", items.len())))?;
                rest = &rest[1..];
            }
            // A plain value where the patch expects an object.
            Kind::Scalar(_) => return Ok(Some(splice(text, at, &pretty(&nest(rest, new), &indent)))),
        }
    }
    let old = to_value(at);
    if same(&old, new) {
        return Ok(None);
    }
    // `1.0` stays a decimal number when the patch says `2`.
    let new = match (&old, new.as_i64()) {
        (Value::Number(n), Some(i)) if n.is_f64() => serde_json::json!(i as f64),
        _ => new.clone(),
    };
    Ok(Some(splice(text, at, &pretty(&new, &indent))))
}

pub(super) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y)),
        _ => a == b,
    }
}

fn splice(text: &str, n: &Node, new: &str) -> String {
    format!("{}{new}{}", &text[..n.start], &text[n.end..])
}

/// Add `item` after the last one of `parent`, on a line of its own.
fn insert(text: &str, parent: &Node, last: Option<usize>, comma: bool, item: &str, inner: &str, outer: &str) -> String {
    match last {
        // Right behind the last value, so that comments after it stay where they are.
        Some(end) if !comma => format!("{},\n{inner}{item}{}", &text[..end], &text[end..]),
        _ => {
            // Before the closing bracket: of an empty object, or behind a trailing comma.
            let close = parent.end - 1;
            let head = text[..close].trim_end_matches([' ', '\t', '\n']);
            format!("{head}\n{inner}{item}\n{outer}{}", &text[close..])
        }
    }
}

fn nest(path: &[String], v: &Value) -> Value {
    path.iter().rev().fold(v.clone(), |v, k| Value::Object([(k.clone(), v)].into_iter().collect()))
}

/// JSON text, with the lines after the first indented.
fn pretty(v: &Value, indent: &str) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default().replace('\n', &format!("\n{indent}"))
}

/// White space at the start of the line that `pos` is on.
fn indent_at(text: &str, pos: usize) -> String {
    let line = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    text[line..pos].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

struct Parser<'a> {
    text: &'a str,
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn document(text: &'a str) -> Result<Node> {
        let mut p = Parser { text, b: text.as_bytes(), i: 0, depth: 0 };
        p.space();
        let n = p.value()?;
        p.space();
        if p.i < p.b.len() {
            return Err(p.error("the end of the file"));
        }
        Ok(n)
    }

    fn error(&self, expected: &str) -> Error {
        let line = self.text.as_bytes()[..self.i.min(self.b.len())].iter().filter(|b| **b == b'\n').count() + 1;
        Error::Invalid(format!("not valid JSON at line {line}: expected {expected}"))
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    /// White space and comments.
    fn space(&mut self) {
        loop {
            match self.peek() {
                Some(b) if b.is_ascii_whitespace() => self.i += 1,
                Some(b'/') if self.b.get(self.i + 1) == Some(&b'/') => {
                    while self.peek().is_some_and(|b| b != b'\n') {
                        self.i += 1;
                    }
                }
                Some(b'/') if self.b.get(self.i + 1) == Some(&b'*') => {
                    self.i = self.text[self.i + 2..].find("*/").map_or(self.b.len(), |n| self.i + 2 + n + 2);
                }
                _ => return,
            }
        }
    }

    fn value(&mut self) -> Result<Node> {
        let start = self.i;
        self.depth += 1;
        if self.depth > 200 {
            return Err(Error::Invalid("JSON is nested too deeply".into()));
        }
        let kind = match self.peek() {
            Some(b'{') => {
                let mut members = Vec::new();
                let comma = self.items(b'}', |p| {
                    let at = p.i;
                    let name = match p.peek() {
                        Some(q @ (b'"' | b'\'')) => p.string(q)?,
                        _ => p.word(),
                    };
                    p.space();
                    if p.peek() != Some(b':') {
                        return Err(p.error("':' after a name"));
                    }
                    p.i += 1;
                    p.space();
                    members.push((name, at, p.value()?));
                    Ok(())
                })?;
                Kind::Object(members, comma)
            }
            Some(b'[') => {
                let mut items = Vec::new();
                let comma = self.items(b']', |p| {
                    items.push(p.value()?);
                    Ok(())
                })?;
                Kind::Array(items, comma)
            }
            Some(q @ (b'"' | b'\'')) => Kind::Scalar(Value::String(self.string(q)?)),
            _ => {
                let w = self.word();
                Kind::Scalar(scalar(&w).ok_or_else(|| self.error("a value"))?)
            }
        };
        self.depth -= 1;
        Ok(Node { start, end: self.i, kind })
    }

    /// Everything up to the bracket `close`; returns whether there was a comma before it.
    fn items(&mut self, close: u8, mut item: impl FnMut(&mut Self) -> Result<()>) -> Result<bool> {
        self.i += 1;
        let mut comma = false;
        loop {
            self.space();
            if self.peek() == Some(close) {
                self.i += 1;
                return Ok(comma);
            }
            item(self)?;
            self.space();
            comma = self.peek() == Some(b',');
            if comma {
                self.i += 1;
            } else if self.peek() != Some(close) {
                return Err(self.error(&format!("',' or '{}'", close as char)));
            }
        }
    }

    /// An unquoted name, number or literal.
    fn word(&mut self) -> String {
        let start = self.i;
        while self.peek().is_some_and(|b| !b.is_ascii_whitespace() && !b",:{}[]\"'".contains(&b)) {
            if self.peek() == Some(b'/') && matches!(self.b.get(self.i + 1), Some(b'/' | b'*')) {
                break;
            }
            self.i += 1;
        }
        self.text[start..self.i].to_string()
    }

    fn string(&mut self, quote: u8) -> Result<String> {
        self.i += 1;
        let mut out = String::new();
        let mut units: Vec<u16> = Vec::new();
        loop {
            let rest = &self.text[self.i..];
            let Some(c) = rest.chars().next() else { return Err(self.error("the end of a text")) };
            self.i += c.len_utf8();
            if c == '\\' {
                let Some(e) = self.text[self.i..].chars().next() else { return Err(self.error("the end of a text")) };
                self.i += e.len_utf8();
                if e == 'u' {
                    // Characters outside the basic plane are written as two escapes.
                    let hex = self.text.get(self.i..self.i + 4).and_then(|h| u16::from_str_radix(h, 16).ok());
                    units.push(hex.ok_or_else(|| self.error("four hex digits"))?);
                    self.i += 4;
                    continue;
                }
                flush(&mut units, &mut out);
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    '\n' => {}
                    other => out.push(other),
                }
                continue;
            }
            flush(&mut units, &mut out);
            if c as u32 == quote as u32 {
                return Ok(out);
            }
            out.push(c);
        }
    }
}

fn flush(units: &mut Vec<u16>, out: &mut String) {
    if !units.is_empty() {
        out.push_str(&String::from_utf16_lossy(units));
        units.clear();
    }
}

fn scalar(w: &str) -> Option<Value> {
    Some(match w {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" => Value::Null,
        "" => return None,
        // JSON has no such numbers; the text itself is enough to compare.
        "NaN" | "Infinity" | "-Infinity" | "+Infinity" => Value::String(w.to_string()),
        _ => {
            if let Ok(n) = serde_json::from_str::<serde_json::Number>(w) {
                return Some(Value::Number(n));
            }
            let t = w.strip_prefix('+').unwrap_or(w);
            let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"));
            match hex {
                Some(h) => serde_json::json!(i64::from_str_radix(h, 16).ok()?),
                // `.5`, `5.`
                None if t.starts_with(['-', '.']) || t.as_bytes()[0].is_ascii_digit() => serde_json::json!(t.parse::<f64>().ok()?),
                None => return None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(s: &str) -> Vec<String> {
        s.split('.').map(str::to_string).collect()
    }

    #[test]
    fn changes_only_the_value() {
        let text = "{\n  // How far to see.\n  \"distance\": 12, /* chunks */\n  \"quality\": {\"weather\": \"FANCY\", \"x\": 1.0},\n  \"keep\": [1, 2,],\n}\n";
        let out = set(text, &p("quality.weather"), &json!("FAST")).unwrap().unwrap();
        assert_eq!(out, text.replace("FANCY", "FAST"));
        assert_eq!(set(text, &p("quality.weather"), &json!("FANCY")).unwrap(), None);
        // 1 and 1.0 are the same number; a decimal stays one.
        assert_eq!(set(text, &p("quality.x"), &json!(1)).unwrap(), None);
        assert_eq!(set(text, &p("quality.x"), &json!(2)).unwrap().unwrap(), text.replace("1.0", "2.0"));
        assert_eq!(set(text, &p("keep.1"), &json!(5)).unwrap().unwrap(), text.replace("2,]", "5,]"));
        assert!(set(text, &p("keep.9"), &json!(5)).is_err());
        assert!(set(text, &p("keep.name"), &json!(5)).is_err());
    }

    #[test]
    fn adds_what_is_missing() {
        let out = set("{\n  \"a\": 1 // one\n}\n", &p("b"), &json!(true)).unwrap().unwrap();
        assert_eq!(out, "{\n  \"a\": 1,\n  \"b\": true // one\n}\n");
        assert_eq!(parse(&out).unwrap(), json!({"a": 1, "b": true}));
        // Behind a trailing comma, into an empty object, and several levels at once.
        let out = set("{\n    \"a\": {},\n}", &p("b.c"), &json!("x")).unwrap().unwrap();
        assert_eq!(out, "{\n    \"a\": {},\n    \"b\": {\n      \"c\": \"x\"\n    }\n}");
        let out = set(&out, &p("a.z"), &json!([1, 2])).unwrap().unwrap();
        assert_eq!(parse(&out).unwrap(), json!({"a": {"z": [1, 2]}, "b": {"c": "x"}}));
        assert_eq!(parse(&set("", &p("a.b"), &json!(1)).unwrap().unwrap()).unwrap(), json!({"a": {"b": 1}}));
        assert_eq!(parse(&set("{}", &p("a"), &json!(1)).unwrap().unwrap()).unwrap(), json!({"a": 1}));
        assert_eq!(parse(&set("{\"a\": [1]}", &p("a.1"), &json!(2)).unwrap().unwrap()).unwrap(), json!({"a": [1, 2]}));
        assert_eq!(parse(&set("{\"a\": 5}", &p("a.b"), &json!(2)).unwrap().unwrap()).unwrap(), json!({"a": {"b": 2}}));
    }

    #[test]
    fn names_with_dots() {
        let text = r#"{"mixin.core": {"fast.path": false}, "mixin": {"other": 1}}"#;
        let out = set(text, &p("mixin.core.fast.path"), &json!(true)).unwrap().unwrap();
        assert_eq!(out, text.replace("false", "true"));
        assert_eq!(set(text, &p("mixin.other"), &json!(1)).unwrap(), None);
    }

    #[test]
    fn json5() {
        let text = "{\n\tunquoted: 'single', hex: 0xFF, half: .5, plus: +3,\n\ttext: \"a\\u00e4\\ud83d\\ude00\\n\",\n}";
        assert_eq!(parse(text).unwrap(), json!({"unquoted": "single", "hex": 255, "half": 0.5, "plus": 3.0, "text": "aä😀\n"}));
        assert_eq!(set(text, &p("hex"), &json!(255)).unwrap(), None);
        assert!(set(text, &p("unquoted"), &json!("x")).unwrap().unwrap().contains("unquoted: \"x\", hex"));
        for bad in ["{", "{\"a\" 1}", "{\"a\": }", "[1 2]", "{} x", "\"open", "{\"a\": nope}"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse(&"[".repeat(5000)).is_err(), "must not overflow the stack");
    }
}
