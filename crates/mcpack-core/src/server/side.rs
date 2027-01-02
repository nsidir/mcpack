//! Which mods belong on a server? Those that only change what one sees or hears do not: many of them keep
//! it from starting.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;

use serde::Serialize;

use crate::check::{self, ModMeta};
use crate::graph::classfile;
use crate::meta::loader::LoaderKind;
use crate::pack::lock::LockEntry;
use crate::pack::schema::ServerSettings;
use crate::util;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Choice {
    /// What `server.include` and `server.exclude` call it.
    pub id: String,
    /// Path in `mods/`.
    pub file: String,
    pub name: String,
    pub on_server: bool,
    pub why: String,
    /// Nobody says for sure. When the server does not start, look at these first.
    pub unsure: bool,
    /// pack.toml decides this one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub set: bool,
}

/// What is known about a jar.
pub(crate) struct Jar {
    /// Path in `mods/`.
    pub file: String,
    pub sha1: String,
    pub meta: Option<ModMeta>,
    /// Its own metadata says that it is for the client only.
    pub client_only: bool,
}

pub(crate) fn read(instance: &Path, loader: LoaderKind, minecraft: &str) -> Vec<Jar> {
    let old = check::is_old_forge(loader, minecraft);
    let mods = instance.join("mods");
    let files = check::mod_files(instance, loader, minecraft);
    util::in_parallel(&files, |p| {
        let name = p.file_name()?.to_string_lossy().into_owned();
        Some(Jar {
            file: p.strip_prefix(&mods).ok()?.to_string_lossy().replace('\\', "/"),
            sha1: util::sha1_file(p).ok()?,
            meta: check::mod_meta(p, &name, loader, old),
            client_only: says_client(p, loader, old).unwrap_or(false),
        })
    })
    .into_iter()
    .flatten()
    .collect()
}

fn says_client(jar: &Path, loader: LoaderKind, old: bool) -> Option<bool> {
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(jar).ok()?)).ok()?;
    if old {
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).ok()?;
            if !f.name().ends_with(".class") || f.size() > 4 << 20 {
                continue;
            }
            let mut b = Vec::with_capacity(f.size() as usize);
            f.read_to_end(&mut b).ok()?;
            if classfile::old_forge(&b).is_some_and(|o| o.mods.iter().any(|m| m.client_only)) {
                return Some(true);
            }
        }
        return Some(false);
    }
    let mut text = |name: &str| {
        let mut b = Vec::new();
        zip.by_name(name).ok()?.take(1 << 20).read_to_end(&mut b).ok()?;
        Some(util::TextFile::decode(b).text)
    };
    let json = |t: String| crate::instance::configpatch::json5::parse(&t).ok();
    match loader {
        LoaderKind::Fabric | LoaderKind::Quilt => {
            if let Some(q) = text("quilt.mod.json").filter(|_| loader == LoaderKind::Quilt).and_then(json) {
                return Some(q["minecraft"]["environment"] == "client");
            }
            Some(json(text("fabric.mod.json")?)?["environment"] == "client")
        }
        _ => {
            let t: toml::Table = text("META-INF/neoforge.mods.toml").or_else(|| text("META-INF/mods.toml"))?.parse().ok()?;
            let on_client = |d: &toml::Value| {
                d.get("modId").and_then(|m| m.as_str()) == Some("minecraft") && d.get("side").and_then(|s| s.as_str()).is_some_and(|s| s.eq_ignore_ascii_case("CLIENT"))
            };
            let depends = t.get("dependencies").and_then(|d| d.as_table()).into_iter().flat_map(|d| d.values()).filter_map(|v| v.as_array()).flatten().any(on_client);
            Some(depends || t.get("clientSideOnly").and_then(|c| c.as_bool()) == Some(true))
        }
    }
}

/// `modrinth`: what Modrinth says about the server side of a file, by SHA-1.
pub(crate) fn choose(jars: &[Jar], entries: &[LockEntry], modrinth: &HashMap<String, String>, set: &ServerSettings) -> Vec<Choice> {
    let entry = |j: &Jar| entries.iter().find(|e| e.filename == j.file || j.file.ends_with(&format!("/{}", e.filename)));
    let named = |j: &Jar, list: &[String]| {
        list.iter().any(|w| {
            entry(j).is_some_and(|e| e.matches_ident(w)) || j.file.eq_ignore_ascii_case(w) || j.meta.as_ref().is_some_and(|m| m.id.eq_ignore_ascii_case(w))
        })
    };
    let mut out: Vec<Choice> = Vec::new();
    // Left out for a reason that a need of others does not change.
    let mut fixed: BTreeSet<usize> = BTreeSet::new();
    for (i, j) in jars.iter().enumerate() {
        let side = modrinth.get(&j.sha1).map(String::as_str);
        let set_by_hand = named(j, &set.include) || named(j, &set.exclude);
        let (on_server, why, unsure, settled) = match () {
            _ if named(j, &set.include) => (true, "pack.toml says so", false, true),
            _ if named(j, &set.exclude) => (false, "pack.toml leaves it out", false, true),
            _ if j.client_only => (false, "it says itself that it is for the client only", false, true),
            _ if side == Some("unsupported") => (false, "Modrinth says that it does not work on servers", false, false),
            _ if matches!(side, Some("required" | "optional")) => (true, "Modrinth says that it works on servers", false, false),
            _ if j.meta.is_none() => (true, "it has no metadata", true, false),
            _ => (true, "nothing says that it is for the client only", true, false),
        };
        if settled {
            fixed.insert(i);
        }
        let name = entry(j).map(|e| e.name.clone()).or_else(|| j.meta.as_ref().and_then(|m| m.name.clone())).unwrap_or_else(|| j.file.clone());
        let id = j.meta.as_ref().map(|m| m.id.clone()).filter(|i| !i.is_empty()).unwrap_or_else(|| j.file.clone());
        out.push(Choice { id, file: j.file.clone(), name, on_server, why: why.into(), unsure, set: set_by_hand });
    }
    // What something on the server needs has to be there.
    loop {
        let needed: BTreeMap<String, String> = jars
            .iter()
            .zip(&out)
            .filter(|(_, c)| c.on_server)
            .filter_map(|(j, c)| Some((j.meta.as_ref()?, c)))
            .flat_map(|(m, c)| m.depends.keys().map(|d| (d.to_lowercase(), c.name.clone())))
            .collect();
        let missing = jars.iter().enumerate().find_map(|(i, j)| {
            let m = j.meta.as_ref().filter(|_| !out[i].on_server && !fixed.contains(&i))?;
            let by = std::iter::once(&m.id).chain(&m.provides).chain(&m.also).find_map(|id| needed.get(&id.to_lowercase()))?;
            Some((i, by.clone()))
        });
        let Some((i, by)) = missing else { break };
        (out[i].on_server, out[i].why, out[i].unsure) = (true, format!("{by} needs it"), true);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn jar(dir: &Path, name: &str, files: &[(&str, Vec<u8>)]) {
        let p = dir.join("mods").join(name);
        util::ensure_parent(&p).unwrap();
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (n, b) in files {
            z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b).unwrap();
        }
        z.finish().unwrap();
    }

    fn on(c: &[Choice]) -> String {
        c.iter().map(|c| format!("{}{}{}", if c.on_server { '+' } else { '-' }, c.file.trim_end_matches(".jar"), if c.unsure { "?" } else { "" })).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn fabric() {
        let t = tempfile::tempdir().unwrap();
        let put = |id: &str, more: &str| jar(t.path(), &format!("{id}.jar"), &[("fabric.mod.json", format!(r#"{{"id": "{id}", "version": "1" {more}}}"#).into_bytes())]);
        put("a_sodium", r#", "environment": "client""#);
        put("b_content", r#", "environment": "*", "depends": {"d_library": "*"}"#);
        put("c_lib_of_clients", "");
        put("d_library", "");
        put("e_looks", "");
        let jars = read(t.path(), LoaderKind::Fabric, "1.21.1");
        let sha = |n: &str| jars.iter().find(|j| j.file == n).unwrap().sha1.clone();
        let modrinth = HashMap::from([(sha("c_lib_of_clients.jar"), "unsupported".to_string()), (sha("d_library.jar"), "unsupported".into()), (sha("b_content.jar"), "required".into())]);
        let none = ServerSettings::default();
        assert_eq!(on(&choose(&jars, &[], &modrinth, &none)), "-a_sodium +b_content -c_lib_of_clients +d_library? +e_looks?");
        let set = ServerSettings { include: vec!["c_lib_of_clients".into()], exclude: vec!["E_Looks.jar".into(), "d_library".into()], ..Default::default() };
        assert_eq!(on(&choose(&jars, &[], &modrinth, &set)), "-a_sodium +b_content +c_lib_of_clients -d_library -e_looks");
    }

    #[test]
    fn forge_old_and_new() {
        let t = tempfile::tempdir().unwrap();
        let toml = |s: &str| s.as_bytes().to_vec();
        jar(t.path(), "a.jar", &[("META-INF/mods.toml", toml("[[mods]]\nmodId = \"a\"\n[[dependencies.a]]\nmodId = \"minecraft\"\nside = \"CLIENT\"\n"))]);
        jar(t.path(), "b.jar", &[("META-INF/mods.toml", toml("[[mods]]\nmodId = \"b\"\n[[dependencies.b]]\nmodId = \"minecraft\"\nside = \"BOTH\"\n"))]);
        jar(t.path(), "c.jar", &[("META-INF/neoforge.mods.toml", toml("clientSideOnly = true\n[[mods]]\nmodId = \"c\"\n"))]);
        let none = (HashMap::new(), ServerSettings::default());
        let jars = read(t.path(), LoaderKind::NeoForge, "1.21.1");
        assert_eq!(on(&choose(&jars, &[], &none.0, &none.1)), "-a +b? -c");

        let t = tempfile::tempdir().unwrap();
        let class = |client: bool| classfile::testing::class("x/Mod", &[], &[], &[], Some(&[("modid", "x"), ("clientSideOnly", if client { "true" } else { "false" })]));
        jar(t.path(), "a.jar", &[("x/Mod.class", class(true))]);
        jar(t.path(), "b.jar", &[("x/Mod.class", class(false))]);
        let jars = read(t.path(), LoaderKind::Forge, "1.12.2");
        assert_eq!(on(&choose(&jars, &[], &none.0, &none.1)), "-a +b?");
    }
}
