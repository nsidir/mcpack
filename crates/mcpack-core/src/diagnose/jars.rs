//! What a log cannot tell: whether a class is really missing, and whose code crashed.

use std::io::Read;
use std::path::{Path, PathBuf};

use super::{Findings, Problem};

type Zip = zip::ZipArchive<std::io::BufReader<std::fs::File>>;

/// The mods of an instance, opened for looking up classes.
struct Jars(Vec<(String, Zip)>);

impl Jars {
    fn open(instance: &Path) -> Self {
        let mods = instance.join("mods");
        let mut dirs: Vec<PathBuf> = vec![mods.clone()];
        // Forge up to 1.12 also loads `mods/<minecraft version>`.
        dirs.extend(std::fs::read_dir(&mods).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()));
        let mut files: Vec<PathBuf> = dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path()).collect();
        files.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip")));
        files.sort();
        let open = |p: PathBuf| {
            let zip = Zip::new(std::io::BufReader::new(std::fs::File::open(&p).ok()?)).ok()?;
            Some((p.file_name()?.to_string_lossy().into_owned(), zip))
        };
        Jars(files.into_iter().filter_map(open).collect())
    }

    /// The jar that has a class, by its name with dots.
    fn with(&self, class: &str) -> Option<&str> {
        // `a.B$1` is in the same jar as `a.B`; generated classes only have the outer name there.
        let outer = class.split('$').next().unwrap_or(class);
        let names = [class, outer].map(|c| format!("{}.class", c.replace('.', "/")));
        names.iter().find_map(|n| self.0.iter().find(|(_, z)| z.index_for_name(n).is_some())).map(|(file, _)| file.as_str())
    }

    /// The jar that has a class in one of the jars inside of it.
    fn with_inside(&mut self, class: &str) -> Option<String> {
        let name = format!("{}.class", class.replace('.', "/"));
        for (file, zip) in &mut self.0 {
            let inner: Vec<String> = zip.file_names().filter(|n| n.starts_with("META-INF/") && n.ends_with(".jar")).map(str::to_string).collect();
            for n in inner {
                let mut bytes = Vec::new();
                let read = zip.by_name(&n).is_ok_and(|mut e| e.read_to_end(&mut bytes).is_ok());
                if read && zip::ZipArchive::new(std::io::Cursor::new(bytes)).is_ok_and(|z| z.index_for_name(&name).is_some()) {
                    return Some(file.clone());
                }
            }
        }
        None
    }
}

pub(super) fn explain(f: &mut Findings, instance: &Path) {
    if !f.failed || (f.missing.is_empty() && f.stack.is_empty()) {
        return;
    }
    let mut jars = Jars::open(instance);
    for (message, class) in std::mem::take(&mut f.missing) {
        let Some(file) = jars.with(&class).map(str::to_string).or_else(|| jars.with_inside(&class)) else { continue };
        let Some(p) = f.d.problems.iter_mut().find(|p| p.kind == "missing_class" && p.message == message) else { continue };
        p.kind = "class_not_loaded".into();
        p.mods.clear();
        (p.message, p.suggestion) = if f.starting_coremods {
            (
                format!("{class} is in {file}, but another mod needed it before that file was loaded"),
                Some("Forge for 1.12 and older loads such mods in the order of their file names: give the files the names their authors gave them (`sync` does it for mods of the pack)".into()),
            )
        } else {
            (
                format!("{class} is in {file}, but could not be loaded"),
                Some("the first error in the log about this class says why; often the mod is made for another version of Minecraft, of its loader or of the mod that needs it".into()),
            )
        };
        p.files = vec![file];
    }
    let blamed = |p: &Problem| p.severity == "error" && matches!(p.kind.as_str(), "suspected_mods" | "mod_crash" | "class_not_loaded" | "mixin_failure");
    if f.d.problems.iter().any(blamed) {
        return;
    }
    let (mut files, mut mods): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for class in &f.stack {
        match class.strip_prefix("mixin:") {
            Some(id) if !mods.iter().any(|m| m == id) => mods.push(id.to_string()),
            Some(_) => {}
            None => {
                if let Some(file) = jars.with(class).filter(|file| !files.iter().any(|f| f == file)) {
                    files.push(file.to_string());
                }
            }
        }
    }
    files.truncate(3);
    mods.truncate(3);
    if files.is_empty() && mods.is_empty() {
        return;
    }
    let who: Vec<&str> = files.iter().chain(&mods).map(String::as_str).collect();
    let message = format!("the error came out of the code of {}", who.join(", then "));
    f.push(Problem::error("suspected_mods", message).mods(mods).files(files).suggest("update the first of them, or remove it to see whether the rest works"));
}
