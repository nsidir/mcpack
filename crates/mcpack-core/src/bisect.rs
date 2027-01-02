//! Find the change that breaks the game, by trying.
//!
//! The pack is compared with a snapshot of its history that worked: every mod that came, went or got another
//! version and every file of settings is one change. They are tried in halves until it is known which one
//! it takes. Without such a snapshot, every mod counts as a change to an empty game.
//!
//! All of this happens in a throw-away copy ([`crate::scratch`]); worlds and settings of the player are not
//! touched. What was found out so far is kept in `<pack>/.mcpack/bisect.json`, so a search can go on later.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::check::{self, ModMeta};
use crate::diagnose::Diagnosis;
use crate::error::{Error, IoContext, Result};
use crate::history::{self, Content, FileRef, History, Snapshot, Tree};
use crate::launch::LaunchOptions;
use crate::pack::schema::ModKind;
use crate::pack::{Pack, DEFAULT_PROFILE, PACK_FILE};
use crate::scratch::{Job, Scratch, Setup, BACKGROUND, QUIET};
use crate::testing::{SmokeOptions, SmokeResult, WorldOptions};
use crate::worlds::blocking;
use crate::{instance, launch, paths, process, util, Launcher};

pub mod search;
use search::{Found, Outcome, Search, Set, Step};

const JOB: &str = "bisect";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BisectOptions {
    #[serde(default)]
    pub profile: Option<String>,
    /// The snapshot that worked: an id, or `none` to search among all mods. Without it, the last one that is
    /// known to have worked.
    #[serde(default)]
    pub good: Option<String>,
    /// Go into a new world as well, not only to the menu.
    #[serde(default)]
    pub enter_world: bool,
    /// Go into a copy of this world of the player.
    #[serde(default)]
    pub world: Option<String>,
    /// Stay in the world for this long.
    #[serde(default)]
    pub play_secs: u64,
    /// The player looks at every try and says how it is: for everything that is wrong but no crash.
    #[serde(default)]
    pub manual: bool,
    /// For one try.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Something that is different from the state that worked.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Change {
    pub name: String,
    /// added | updated | removed | mod (one of all mods) | settings | game
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Key in pack.lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Files without and with this change, by their path in the instance.
    #[serde(default, skip_serializing_if = "Tree::is_empty")]
    pub old: Tree,
    #[serde(default, skip_serializing_if = "Tree::is_empty")]
    pub new: Tree,
    /// Other changes that this one does not work without.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Try {
    pub changes: Vec<usize>,
    pub outcome: Outcome,
    /// What happened, in a few words.
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub took_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    /// The player has to say how the last try was.
    Waiting,
    /// Ended before it was done; it can go on.
    Stopped,
    Done,
    Failed,
}

/// What a crash looks like, to tell it from others.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Signature {
    pub outcome: String,
    /// The exception and where it was thrown, from the last cause outwards.
    pub trace: Vec<String>,
    /// Kinds of problems with the mods involved.
    pub problems: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bisect {
    pub profile: String,
    pub started_ms: u64,
    pub options: BisectOptions,
    /// The snapshot that worked; `None`: a game without mods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The state in which the search looks.
    pub target: String,
    pub changes: Vec<Change>,
    pub tries: Vec<Try>,
    pub state: State,
    /// The changes of the try that is going on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trying: Option<Vec<usize>>,
    /// Its game, when the player looks at it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// About how many tries are left.
    pub left: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<Found>,
    /// What is going on, or the result in words.
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<Signature>,
    /// The process that searches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid_started: Option<u64>,
}

impl Bisect {
    fn file(dir: &Path) -> PathBuf {
        dir.join(".mcpack/bisect.json")
    }

    fn load(dir: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(Self::file(dir)).ok()?).ok()
    }

    fn save(&self, dir: &Path) -> Result<()> {
        util::write_atomic(&Self::file(dir), &serde_json::to_vec_pretty(self)?)
    }

    fn next(&mut self) -> Step {
        let answers: BTreeMap<Vec<usize>, Outcome> = self.tries.iter().map(|t| (t.changes.clone(), t.outcome)).collect();
        let needs: Vec<Vec<usize>> = self.changes.iter().map(|c| c.needs.clone()).collect();
        let s = Search { n: self.changes.len(), needs: &needs, answers: &answers };
        self.left = s.about();
        s.next()
    }

    fn names(&self, units: &[usize]) -> String {
        let one = |c: &Change| match (c.kind.as_str(), &c.from, &c.to) {
            ("updated" | "game", Some(a), Some(b)) => format!("{} ({a} → {b})", c.name),
            ("removed", ..) => format!("{} (removed)", c.name),
            ("settings", ..) => format!("the settings in {}", c.name),
            _ => c.name.clone(),
        };
        let all: Vec<String> = units.iter().filter_map(|u| self.changes.get(*u)).map(one).collect();
        match all.as_slice() {
            [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => all.join(""),
        }
    }

    fn finish(&mut self, f: Found) {
        let wrong = if self.options.manual { "the problem is there" } else { "the game fails" };
        let (message, suggestion) = match &f {
            Found::Culprits { units, confirmed } => {
                let names = self.names(units);
                let message = match (units.len(), confirmed) {
                    (1, true) => format!("the cause is {names}: with it {wrong}, and everything else works without it"),
                    (_, true) => format!("{names} do not work together: with all of them {wrong}, and it takes each one"),
                    (1, false) => format!("one cause is {names}, but not the only one: without it there is still a problem"),
                    (_, false) => format!("{names} together break the game, but they are not the only cause: without them there is still a problem"),
                };
                let kinds: BTreeSet<&str> = units.iter().map(|u| self.changes[*u].kind.as_str()).collect();
                let mut s = match kinds.iter().next().copied() {
                    _ if units.len() > 1 => "take one of them out, or look for other versions of them",
                    Some("updated") => "go back to the version before, and wait for the next one",
                    Some("removed") => "put it back: something in the pack needs it without saying so",
                    Some("settings") => "bring back this file from the snapshot that worked",
                    Some("game") => "go back to the loader and Java settings of the snapshot that worked",
                    _ => "take it out, or try another version of it",
                }
                .to_string();
                if !confirmed {
                    s += "; then search again for the other cause";
                }
                (message, Some(s))
            }
            Found::OneOf { units } => (
                format!("it is one of these: {}. What lies between them breaks in other ways when it is tried alone", self.names(units)),
                Some("take them out one at a time".into()),
            ),
            Found::NotReproduced if self.options.manual => ("the problem did not appear with all changes in place".into(), None),
            Found::NotReproduced => (
                "the game works in a clean copy with all the same mods and settings".into(),
                Some(match self.options.enter_world || self.options.world.is_some() {
                    true => "what breaks it may be in your world, take longer, or need a person to see it: search again with a copy of that world, more time, or by looking yourself".into(),
                    false => "it may only happen in a world: search again in a new one, or in a copy of yours".to_string(),
                }),
            ),
            Found::BrokenBefore => match &self.base {
                Some(_) => (
                    "it is broken without any of these changes, too: the snapshot they were compared with does not work either".into(),
                    Some("choose an older snapshot, or search among all mods".into()),
                ),
                None => (
                    "the game does not even work without mods".into(),
                    Some("the cause is the computer, Java, the graphics driver or the settings: repair the files of the pack, and look at the diagnosis of the crash".into()),
                ),
            },
        };
        (self.message, self.suggestion) = (message, suggestion);
        (self.state, self.found, self.left, self.trying, self.session) = (State::Done, Some(f), 0, None, None);
    }
}

// ------------------------------------------------------------------ crashes

impl Signature {
    fn of(outcome: &str, d: Option<&Diagnosis>) -> Self {
        let Some(d) = d else { return Self { outcome: outcome.into(), ..Default::default() } };
        let problems = d.problems.iter().filter(|p| p.severity == "error").map(|p| {
            let mut mods = p.mods.clone();
            mods.sort();
            format!("{}:{}", p.kind, mods.join(","))
        });
        Self { outcome: outcome.into(), trace: trace(&d.excerpt), problems: problems.collect() }
    }

    /// The same failure? With fewer mods a crash never looks exactly the same, so it is enough when the
    /// innermost exception comes from the same place, or the same mods have the same problem.
    fn same(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.trace.first(), other.trace.first()) {
            if a == b {
                return true;
            }
        }
        // "crash" and the like, without a mod, only say that something happened.
        let telling = |p: &&String| !p.ends_with(':') || ["out_of_memory:", "native_crash:", "missing_class:"].contains(&p.as_str());
        if self.problems.iter().filter(telling).any(|p| other.problems.contains(p)) {
            return true;
        }
        self.trace.is_empty() && other.trace.is_empty() && self.outcome == other.outcome && self.problems == other.problems
    }
}

/// `exception@class.method` of every cause, the last one first. Numbers and generated names are left out:
/// they are different in every run.
fn trace(excerpt: &[String]) -> Vec<String> {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (exception, generated) = RE.get_or_init(|| {
        (
            Regex::new(r"^(?:Caused by: |\[.*\]: )?((?:[\w$]+\.)+[\w$]*(?:Exception|Error|Throwable|Crash|Failure)[\w$]*)\b").expect("regex"),
            Regex::new(r"\$\$?(?:Lambda|[0-9a-f]{6,})[\w$/]*|\$[a-z]{3}\d{3}|\d+").expect("regex"),
        )
    });
    let mut out: Vec<String> = Vec::new();
    let mut open = false;
    for l in excerpt.iter().map(|l| l.trim()) {
        if let Some(c) = exception.captures(l) {
            out.push(c[1].to_string());
            open = true;
        } else if let Some(step) = l.strip_prefix("at ").filter(|_| open) {
            let place = step.split('(').next().unwrap_or(step);
            // `TRANSFORMER/mod@1.2/class.method`
            let place = place.rsplit('/').next().unwrap_or(place);
            if let Some(last) = out.last_mut() {
                *last = format!("{last}@{}", generated.replace_all(place, ""));
            }
            open = false;
        }
    }
    out.reverse();
    out
}

fn words(r: &SmokeResult) -> String {
    let why = r.diagnosis.as_ref().map(|d| d.summary.clone()).or_else(|| r.error.clone()).unwrap_or_default();
    let what = match r.outcome.as_str() {
        "passed" => return "it works".into(),
        "crashed" => "crashed",
        "timeout" => "did not get that far in time",
        "load_failed" => "showed an error instead of the menu",
        "world_failed" => "did not get into the world",
        other => other,
    };
    let why: String = why.chars().take(300).collect();
    if why.is_empty() { what.into() } else { format!("{what}: {why}") }
}

// ------------------------------------------------------------------ the changes

/// Path in the instance of a file of this profile.
fn of_instance(tree: &Tree, profile: &str) -> Tree {
    let at = format!("run/{profile}/");
    tree.iter().filter(|(p, _)| !p.contains("/saves/")).filter_map(|(p, f)| Some((p.strip_prefix(&at)?.to_string(), f.clone()))).collect()
}

fn is_mod(path: &str) -> bool {
    path.starts_with("mods/") && path.ends_with(".jar")
}

/// Files that belong together: all in one folder of `config` are one change.
fn group(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["config" | "defaultconfigs" | "kubejs" | "scripts" | "groovy" | "openloader", folder, _, ..] => format!("{}/{folder}", parts[0]),
        _ => path.to_string(),
    }
}

/// What a mod file is, for its name and what it needs.
type Metas = HashMap<String, ModMeta>;

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Every difference between two instances; and what is the same in both.
fn changes(old: &Tree, new: &Tree, was: &[Content], is: &[Content], metas: &Metas) -> (Vec<Change>, Tree) {
    let mut same: Tree = new.iter().filter(|(p, f)| old.get(*p).is_some_and(|o| o.sha1 == f.sha1)).map(|(p, f)| (p.clone(), f.clone())).collect();
    let content = |all: &[Content], path: &str| all.iter().find(|c| c.file == file_name(path) && c.kind == ModKind::Mod).cloned();
    let mod_id = |f: &FileRef| metas.get(&f.sha1).map(|m| m.id.clone()).filter(|i| !i.is_empty());
    let describe = |all: &[Content], path: &str, f: &FileRef| {
        let meta = metas.get(&f.sha1);
        // What was put there by hand has only its file name in the history.
        match content(all, path).filter(|c| !c.key.starts_with("file:")) {
            Some(c) => (c.name, c.version, Some(c.key)),
            None => (meta.and_then(|m| m.name.clone()).unwrap_or_else(|| file_name(path).into()), meta.map(|m| m.version.clone()).unwrap_or_default(), None),
        }
    };
    let gone: Vec<(&String, &FileRef)> = old.iter().filter(|(p, _)| is_mod(p) && !same.contains_key(*p)).collect();
    let came: Vec<(&String, &FileRef)> = new.iter().filter(|(p, _)| is_mod(p) && !same.contains_key(*p)).collect();
    let mut out = Vec::new();
    let mut taken: BTreeSet<&String> = BTreeSet::new();
    for (path, f) in came {
        let (name, version, key) = describe(is, path, f);
        // The same project, or at least the same mod, was there in another version.
        let before = gone.iter().filter(|(p, _)| !taken.contains(p)).find(|(p, g)| {
            let other = content(was, p).map(|c| c.key);
            (key.is_some() && other == key) || (mod_id(g).is_some() && mod_id(g) == mod_id(f))
        });
        let mut c = Change {
            name,
            kind: "added".into(),
            from: None,
            to: Some(version).filter(|v| !v.is_empty()),
            key,
            old: Tree::new(),
            new: Tree::from([(path.clone(), f.clone())]),
            needs: vec![],
        };
        if let Some((p, g)) = before {
            taken.insert(p);
            (c.kind, c.from) = ("updated".into(), Some(describe(was, p, g).1).filter(|v| !v.is_empty()));
            c.old.insert(p.to_string(), (*g).clone());
        }
        out.push(c);
    }
    for (path, f) in gone.into_iter().filter(|(p, _)| !taken.contains(p)) {
        let (name, version, key) = describe(was, path, f);
        out.push(Change { name, kind: "removed".into(), from: Some(version), to: None, key, old: Tree::from([(path.clone(), f.clone())]), new: Tree::new(), needs: vec![] });
    }
    let mut groups: BTreeMap<String, (Tree, Tree)> = BTreeMap::new();
    for path in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        if is_mod(path) || same.contains_key(path) {
            continue;
        }
        let g = groups.entry(group(path)).or_default();
        old.get(path).map(|f| g.0.insert(path.clone(), f.clone()));
        new.get(path).map(|f| g.1.insert(path.clone(), f.clone()));
    }
    for (name, (old, new)) in groups {
        out.push(Change { name, kind: "settings".into(), from: None, to: None, key: None, old, new, needs: vec![] });
    }
    // Two mods of one file name can trade places.
    same.retain(|p, _| !out.iter().any(|c| c.new.contains_key(p)));
    for (i, needs) in needs_of(&out, metas).into_iter().enumerate() {
        out[i].needs = needs;
    }
    (out, same)
}

/// Ids a jar provides, with the version it has of them, also those inside it.
fn provided<'a>(m: &'a ModMeta, out: &mut Vec<(&'a str, &'a str)>) {
    out.push((&m.id, &m.version));
    out.extend(m.provides.iter().chain(&m.also).map(|id| (id.as_str(), m.version.as_str())));
    m.nested.iter().for_each(|n| provided(n, out));
}

fn needs_of(all: &[Change], metas: &Metas) -> Vec<Vec<usize>> {
    let of = |t: &Tree| -> Vec<&ModMeta> { t.values().filter_map(|f| metas.get(&f.sha1)).collect() };
    // Does one of these jars have what is asked for? Versions nobody can compare count as no.
    let has = |jars: &[&ModMeta], id: &str, versions: &[String], scheme| {
        let mut ids = Vec::new();
        jars.iter().for_each(|m| provided(m, &mut ids));
        ids.iter().any(|(i, v)| i.eq_ignore_ascii_case(id) && check::version_matches(scheme, v, versions) != Some(false))
    };
    let sides: Vec<(Vec<&ModMeta>, Vec<&ModMeta>)> = all.iter().map(|c| (of(&c.old), of(&c.new))).collect();
    let mut out: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); all.len()];
    for (u, (old, new)) in sides.iter().enumerate() {
        for (v, (v_old, v_new)) in sides.iter().enumerate().filter(|(v, _)| *v != u) {
            // The new version needs something that only came with another change.
            for m in new {
                if m.depends.iter().any(|(id, want)| has(v_new, id, want, m.scheme()) && !has(v_old, id, want, m.scheme())) {
                    out[u].insert(v);
                }
            }
            // The old version needs something that another change takes away: that has to wait for this one.
            for m in old {
                if m.depends.iter().any(|(id, want)| has(v_old, id, want, m.scheme()) && !has(v_new, id, want, m.scheme())) {
                    out[v].insert(u);
                }
            }
        }
    }
    out.into_iter().map(|s| s.into_iter().collect()).collect()
}

/// Everything that is needed to build one of the instances in between.
struct Plan {
    h: History,
    same: Tree,
    old: Option<Setup>,
    new: Setup,
}

impl Plan {
    /// The files of a try.
    fn files(&self, changes: &[Change], on: &Set) -> Tree {
        let mut all = self.same.clone();
        for (i, c) in changes.iter().enumerate() {
            all.extend(if on.contains(&i) { c.new.clone() } else { c.old.clone() });
        }
        all
    }

    fn setup(&self, changes: &[Change], on: &Set) -> &Setup {
        let old = changes.iter().enumerate().any(|(i, c)| c.kind == "game" && !on.contains(&i));
        self.old.as_ref().filter(|_| old).unwrap_or(&self.new)
    }

    /// Everything from the history anew: the game of the last try wrote to its settings.
    fn build(&self, s: &Scratch, b: &Bisect, on: &Set, real: &Path) -> Result<()> {
        let inst = s.instance();
        for d in history::FOLDERS.iter().chain(history::CONTENT).chain(&["saves", "crash-reports", "logs"]) {
            let p = inst.join(d);
            if p.exists() {
                std::fs::remove_dir_all(&p).ctx(&p)?;
            }
        }
        let files: Vec<(String, FileRef)> = self.files(&b.changes, on).into_iter().collect();
        let done = util::in_parallel(&files, |(rel, f)| {
            let (from, to) = (self.h.object(&f.sha1), inst.join(rel));
            match rel.ends_with(".jar") || rel.ends_with(".zip") {
                true => util::link_or_copy(&from, &to),
                false => util::replace_with_copy(&from, &to),
            }
        });
        done.into_iter().collect::<Result<()>>()?;
        if let Some(w) = &b.options.world {
            s.copy_world(&real.join("saves").join(w), w)?;
        }
        let mut setup = self.setup(&b.changes, on).clone();
        if !b.options.manual {
            setup.eff.options.extend(QUIET.iter().map(|(k, v)| (k.to_string(), toml::Value::String(v.to_string()))));
            setup.eff.jvm.args.push(BACKGROUND.into());
        }
        s.write_pack("bisect", &setup)
    }
}

// ------------------------------------------------------------------ on the launcher

impl Launcher {
    /// Begin a search. With `wait` it is over when this returns (or the player is asked for the first time).
    pub async fn bisect_start(&self, dir: &Path, options: BisectOptions, wait: bool) -> Result<Bisect> {
        let dir = Self::norm(dir);
        let job = self.begin_job(JOB, &dir)?;
        self.not_elsewhere(&dir)?;
        let profile = options.profile.clone().unwrap_or_else(|| DEFAULT_PROFILE.into());
        if let Some(w) = &options.world {
            launch::control::world_exists(&paths::instance_dir(&dir, &profile), w)?;
        }
        let b = {
            let _g = self.lock_pack(&dir).await?;
            let pack = Pack::load(&dir)?;
            pack.effective(&profile)?;
            // What the next launch would start, also when a mod was added since the last one.
            let (lock, _) = self.ensure_lock(&pack).await?;
            let synced = instance::sync(&self.ctx, &pack, &lock, &profile, Some(true), false).await?;
            if let Some(e) = synced.errors.first() {
                return Err(Error::Invalid(format!("the pack is not complete: {e}")));
            }
            let d = dir.clone();
            blocking(move || prepare(&d, &profile, options)).await?
        };
        self.bisect_go(dir, b, job, wait).await
    }

    /// Go on with a search that was stopped.
    pub async fn bisect_resume(&self, dir: &Path, wait: bool) -> Result<Bisect> {
        let dir = Self::norm(dir);
        let job = self.begin_job(JOB, &dir)?;
        self.not_elsewhere(&dir)?;
        let b = Bisect::load(&dir).ok_or_else(|| Error::NotFound("a search to go on with".into()))?;
        match b.state {
            State::Done => Ok(b),
            _ => self.bisect_go(dir, b, job, wait).await,
        }
    }

    /// Say how the try was that the player looked at, and go on with the next one.
    pub async fn bisect_answer(&self, dir: &Path, outcome: Outcome, wait: bool) -> Result<Bisect> {
        let dir = Self::norm(dir);
        let job = self.begin_job(JOB, &dir)?;
        let mut b = Bisect::load(&dir).ok_or_else(|| Error::NotFound("a search in this pack".into()))?;
        let changes = match b.state {
            State::Waiting => b.trying.take().unwrap_or_default(),
            _ => return Err(Error::Invalid("the search does not wait for an answer".into())),
        };
        let detail = match outcome {
            Outcome::Good => "you said: it works",
            Outcome::Bad => "you said: the problem is there",
            Outcome::Skip => "you could not tell",
        };
        let started = b.session.as_ref().and_then(|s| self.session_status(s).ok()).map_or(0, |s| util::now_millis().saturating_sub(s.started_ms));
        b.tries.push(Try { changes, outcome, detail: detail.into(), session: b.session.take(), took_ms: started });
        b.state = State::Running;
        b.save(&dir)?;
        self.bisect_go(dir, b, job, wait).await
    }

    /// How far the search of this pack is; `None` if there was none.
    pub fn bisect_status(&self, dir: &Path) -> Option<Bisect> {
        let dir = Self::norm(dir);
        let mut b = Bisect::load(&dir)?;
        if b.state == State::Running && !self.job_running(JOB, &dir) && !b.elsewhere() {
            (b.state, b.message) = (State::Stopped, "the search was interrupted; it can go on where it was".into());
        }
        Some(b)
    }

    /// Stop the search. `forget`: also what it found out.
    pub async fn bisect_stop(&self, dir: &Path, forget: bool) -> Result<Option<Bisect>> {
        let dir = Self::norm(dir);
        if self.cancel_job(JOB, &dir) {
            for _ in 0..600 {
                if !self.job_running(JOB, &dir) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } else if let Some(b) = Bisect::load(&dir).filter(|b| b.state == State::Running && b.elsewhere()) {
            return Err(Error::Invalid(format!("another mcpack (process {}) does this search; stop it there", b.pid.unwrap_or_default())));
        }
        let s = self.scratch(JOB, &dir);
        self.end_scratch(&s).await;
        if let Some(mut b) = Bisect::load(&dir).filter(|b| b.state == State::Waiting) {
            (b.state, b.session, b.trying, b.message) = (State::Stopped, None, None, "stopped; it can go on where it was".into());
            b.save(&dir)?;
        }
        if forget {
            s.delete();
            util::remove_if_exists(&Bisect::file(&dir))?;
        }
        Ok(self.bisect_status(&dir))
    }

    fn not_elsewhere(&self, dir: &Path) -> Result<()> {
        match Bisect::load(dir).filter(|b| b.state == State::Running && b.elsewhere()) {
            Some(b) => Err(Error::Invalid(format!("another mcpack (process {}) searches in this pack", b.pid.unwrap_or_default()))),
            None => Ok(()),
        }
    }

    async fn bisect_go(&self, dir: PathBuf, mut b: Bisect, job: Job, wait: bool) -> Result<Bisect> {
        let pid = std::process::id();
        (b.pid, b.pid_started) = (Some(pid), process::start_time(pid));
        (b.state, b.found, b.suggestion, b.trying, b.session) = (State::Running, None, None, None, None);
        b.message = format!("{} changes to search in", b.changes.len());
        b.save(&dir)?;
        let first = b.clone();
        let this = self.clone();
        let work = Box::pin(async move {
            let s = this.scratch(JOB, &dir);
            let r = this.run_job(&job, "the search", &s, this.bisect_steps(&dir, &s, &mut b)).await;
            if let Err(e) = &r {
                (b.state, b.trying, b.session) = (if e.code() == "cancelled" { State::Stopped } else { State::Failed }, None, None);
                b.message = if b.state == State::Stopped { "stopped; it can go on where it was".into() } else { format!("the search cannot go on: {e}") };
            }
            if b.state != State::Waiting {
                s.delete();
            }
            b.save(&dir)?;
            drop(job);
            let detail = b.message.clone();
            this.ctx.events.progress_profile(Some(&dir.display().to_string()), Some(&b.profile), None, JOB, Some(1.0), detail);
            match r {
                Err(e) if e.code() != "cancelled" => Err(e),
                _ => Ok(b),
            }
        });
        if wait {
            return work.await;
        }
        tokio::spawn(async move {
            if let Err(e) = work.await {
                tracing::warn!("bisect: {e}");
            }
        });
        Ok(first)
    }

    async fn bisect_steps(&self, dir: &Path, s: &Scratch, b: &mut Bisect) -> Result<()> {
        // The game that the player has just looked at, or one that was left behind.
        self.end_scratch(s).await;
        let real = paths::instance_dir(dir, &b.profile);
        let plan = {
            let (d, b) = (dir.to_path_buf(), b.clone());
            std::sync::Arc::new(blocking(move || plan(&d, &b)).await?)
        };
        if !s.instance().exists() {
            let (s, real) = (s.clone(), real.clone());
            // The history has the rest.
            let skip = |f: &str| history::FOLDERS.iter().chain(history::CONTENT).any(|d| f.strip_prefix(d).is_some_and(|r| r.starts_with('/')));
            blocking(move || s.copy_instance(&real, &skip)).await?;
        }
        loop {
            let set = match b.next() {
                Step::Done(f) => {
                    b.finish(f);
                    return Ok(());
                }
                Step::Try(set) => set,
            };
            let on: Vec<usize> = set.iter().copied().collect();
            let n = b.tries.len() + 1;
            b.message = match on.len() {
                0 if b.base.is_some() => format!("try {n}: everything as it was when it worked"),
                0 => format!("try {n}: no mods at all"),
                k if k == b.changes.len() => format!("try {n}: all {k} changes"),
                k => format!("try {n}: {k} of {} changes, about {} more to go", b.changes.len(), b.left),
            };
            b.trying = Some(on.clone());
            b.save(dir)?;
            let share = b.tries.len() as f64 / (b.tries.len() + b.left) as f64;
            self.ctx.events.progress_profile(Some(&dir.display().to_string()), Some(&b.profile), None, JOB, Some(share), b.message.clone());
            {
                let (plan, s, b, real) = (plan.clone(), s.clone(), b.clone(), real.clone());
                blocking(move || plan.build(&s, &b, &set, &real)).await?;
            }
            if b.options.manual {
                let l = self.launch(&s.dir, LaunchOptions { world: b.options.world.clone(), allow_missing: true, ..Default::default() }).await?;
                (b.state, b.session) = (State::Waiting, Some(l.session.id));
                b.message = format!("{}. Look whether the problem is there, and say so", b.message);
                return Ok(());
            }
            let started = util::now_millis();
            let world = b.options.world.clone().map(|name| WorldOptions { name: Some(name), ..Default::default() });
            let world = world.or_else(|| b.options.enter_world.then(WorldOptions::default));
            let smoke = SmokeOptions { timeout_secs: b.options.timeout_secs, world, play_secs: b.options.play_secs, allow_missing: true, ..Default::default() };
            let r = self.smoke_test(&s.dir, smoke).await?;
            if r.outcome == "launch_failed" {
                return Err(Error::Launch(r.error.unwrap_or_else(|| "the game cannot be started".into())));
            }
            let (outcome, mut detail) = (b.judge(&on, &r), words(&r));
            if outcome == Outcome::Skip {
                detail = format!("another problem, {detail}");
            }
            b.tries.push(Try { changes: on, outcome, detail, session: r.session, took_ms: util::now_millis().saturating_sub(started) });
            b.trying = None;
            b.save(dir)?;
        }
    }
}

impl Bisect {
    fn elsewhere(&self) -> bool {
        self.pid != Some(std::process::id()) && self.pid.is_some() && process::is_alive(self.pid, self.pid_started)
    }

    fn judge(&mut self, on: &[usize], r: &SmokeResult) -> Outcome {
        if r.passed {
            return Outcome::Good;
        }
        let now = Signature::of(&r.outcome, r.diagnosis.as_ref());
        match &self.signature {
            // The first try, with everything: this is what is looked for.
            None if on.len() == self.changes.len() => {
                self.signature = Some(now);
                Outcome::Bad
            }
            Some(s) if s.same(&now) => Outcome::Bad,
            _ => Outcome::Skip,
        }
    }
}

/// Compare the pack with the snapshot that worked.
fn prepare(dir: &Path, profile: &str, options: BisectOptions) -> Result<Bisect> {
    let h = History::open(dir);
    let target = h.commit("before the search", true, &[])?;
    let base = match options.good.as_deref() {
        Some("none") => None,
        Some(id) => Some(h.get(id)?),
        // Only one that is different can tell something.
        None => h.list().into_iter().find(|s| s.worked() && s.id != target.id && s.minecraft == target.minecraft && s.loader == target.loader),
    };
    if let Some(b) = &base {
        if b.minecraft != target.minecraft || b.loader != target.loader {
            return Err(Error::Invalid(format!(
                "that snapshot is of {} {} and the pack is on {} {} now: nothing in between can be tried. Choose another one, or good=none",
                b.loader.as_str(), b.minecraft, target.loader.as_str(), target.minecraft
            )));
        }
    }
    let changes = all_changes(&h, &target, base.as_ref(), profile)?.0;
    if changes.is_empty() {
        return Err(Error::Invalid(match base {
            Some(_) => "nothing is different from that snapshot; good=none searches among all mods".into(),
            None => "there are no mods in this profile".into(),
        }));
    }
    Ok(Bisect {
        profile: profile.into(),
        started_ms: util::now_millis(),
        options,
        base: base.map(|b| b.id),
        target: target.id,
        changes,
        tries: vec![],
        state: State::Running,
        trying: None,
        session: None,
        left: 0,
        found: None,
        message: String::new(),
        suggestion: None,
        signature: None,
        pid: None,
        pid_started: None,
    })
}

fn setup(h: &History, s: &Snapshot, profile: &str) -> Result<Setup> {
    let tree = h.tree(s)?;
    let text = |name: &str| -> Result<String> {
        let f = tree.get(name).ok_or_else(|| Error::NotFound(format!("{name} in snapshot {}", s.id)))?;
        let p = h.object(&f.sha1);
        std::fs::read_to_string(&p).ctx(&p)
    };
    Setup::read(&text(PACK_FILE)?, &text(crate::pack::lock::LOCK_FILE)?, profile)
}

/// The changes, what is the same in both, and how the game is set up before and after.
fn all_changes(h: &History, target: &Snapshot, base: Option<&Snapshot>, profile: &str) -> Result<(Vec<Change>, Tree, Option<Setup>, Setup)> {
    let new = of_instance(&h.tree(target)?, profile);
    let old = match base {
        Some(b) => of_instance(&h.tree(b)?, profile),
        None => new.iter().filter(|(p, _)| !is_mod(p)).map(|(p, f)| (p.clone(), f.clone())).collect(),
    };
    let old_forge = check::is_old_forge(target.loader, &target.minecraft);
    let jars: BTreeMap<&String, &String> = old.iter().chain(&new).filter(|(p, _)| is_mod(p)).map(|(p, f)| (&f.sha1, p)).collect();
    let jars: Vec<(&String, &String)> = jars.into_iter().collect();
    let metas: Metas = util::in_parallel(&jars, |(sha, path)| Some((sha.to_string(), check::mod_meta(&h.object(sha), file_name(path), target.loader, old_forge)?)))
        .into_iter()
        .flatten()
        .collect();
    let none = Vec::new();
    let (mut changes, same) = changes(&old, &new, base.map_or(&none, |b| &b.content), &target.content, &metas);
    let after = setup(h, target, profile)?;
    let before = base.map(|b| setup(h, b, profile)).transpose()?;
    match &before {
        None => changes.iter_mut().for_each(|c| c.kind = "mod".into()),
        Some(b) if !b.same_game(&after) => {
            let of = |s: &Setup| format!("{} {}{}", s.loader.as_str(), s.loader_version, s.eff.jvm.memory.as_ref().map(|m| format!(", {m}")).unwrap_or_default());
            let c = Change { name: "loader and Java settings".into(), kind: "game".into(), from: Some(of(b)), to: Some(of(&after)), key: None, old: Tree::new(), new: Tree::new(), needs: vec![] };
            changes.push(c);
            // New versions of mods can need the new loader, and nobody checks that here; the other way round it
            // is rare. So it comes first.
            let game = changes.len() - 1;
            changes[..game].iter_mut().filter(|c| c.kind != "settings" && c.kind != "removed").for_each(|c| c.needs.push(game));
        }
        _ => {}
    }
    Ok((changes, same, before, after))
}

fn plan(dir: &Path, b: &Bisect) -> Result<Plan> {
    let h = History::open(dir);
    let base = b.base.as_ref().map(|id| h.get(id)).transpose()?;
    let (found, same, old, new) = all_changes(&h, &h.get(&b.target)?, base.as_ref(), &b.profile)?;
    if found != b.changes {
        return Err(Error::Invalid("the history has changed since this search began; begin a new one".into()));
    }
    Ok(Plan { h, same, old, new })
}

/// A hint for a crash: is there something to compare with?
pub fn possible(dir: &Path) -> Option<Snapshot> {
    History::open(dir).list().into_iter().find(Snapshot::worked)
}

#[cfg(test)]
mod tests;
