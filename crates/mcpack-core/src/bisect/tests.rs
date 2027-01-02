use super::*;
use crate::diagnose::Problem;

fn jar(files: &[(&str, &str)]) -> Vec<u8> {
    use std::io::Write;
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in files {
        z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(text.as_bytes()).unwrap();
    }
    z.finish().unwrap().into_inner()
}

fn fabric(id: &str, version: &str, depends: &str) -> Vec<u8> {
    jar(&[("fabric.mod.json", &format!(r#"{{"schemaVersion": 1, "id": "{id}", "version": "{version}", "name": "{id}", "depends": {{{depends}}}}}"#))])
}

struct Rig {
    tmp: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let r = Self { tmp: tempfile::tempdir().unwrap() };
        r.pack("0.16.0");
        r
    }
    fn dir(&self) -> PathBuf {
        self.tmp.path().join("pack")
    }
    fn pack(&self, loader: &str) {
        self.put("pack.toml", format!("[pack]\nname = \"t\"\nminecraft = \"1.20.1\"\nloader = {{ kind = \"fabric\", version = \"{loader}\" }}\n").as_bytes());
        self.put("pack.lock", format!("lock_version = 2\ninputs = \"\"\nminecraft = \"1.20.1\"\nloader = \"fabric\"\nloader_version = \"{loader}\"\n").as_bytes());
    }
    fn put(&self, rel: &str, b: &[u8]) {
        util::write_atomic(&self.dir().join(rel), b).unwrap();
    }
    fn inst(&self, rel: &str, b: &[u8]) {
        self.put(&format!("run/default/{rel}"), b);
    }
    fn gone(&self, rel: &str) {
        std::fs::remove_file(self.dir().join("run/default").join(rel)).unwrap();
    }
    fn worked(&self) -> String {
        let h = History::open(&self.dir());
        let s = h.commit("launch", true, &[]).unwrap();
        h.played(&s.id, history::Played { at_ms: 1, profile: "default".into(), session: "s".into(), outcome: "ok".into() }).unwrap();
        s.id
    }
}

#[test]
fn changes_since_it_worked() {
    let r = Rig::new();
    r.inst("mods/api-1.jar", &fabric("api", "1.0", ""));
    r.inst("mods/old-1.jar", &fabric("old", "1.0", r#""api": "<2""#));
    r.inst("mods/gone.jar", &fabric("gone", "1.0", ""));
    r.inst("mods/stays.jar", &fabric("stays", "1.0", ""));
    r.inst("config/stays.toml", b"x = 1");
    r.inst("config/big/a.json", b"{}");
    let good = r.worked();
    r.gone("mods/api-1.jar");
    r.gone("mods/old-1.jar");
    r.gone("mods/gone.jar");
    r.inst("mods/api-2.jar", &fabric("api", "2.0", ""));
    r.inst("mods/old-2.jar", &fabric("old", "2.0", r#""api": ">=2""#));
    r.inst("mods/new.jar", &fabric("new", "1.0", r#""api": "*""#));
    r.inst("config/big/a.json", b"{\"x\": 1}");
    r.inst("config/big/b.json", b"{}");
    r.inst("config/c.toml", b"y = 1");

    let b = prepare(&r.dir(), "default", BisectOptions::default()).unwrap();
    assert_eq!(b.base.as_deref(), Some(good.as_str()));
    let line = |c: &Change| format!("{} {} {:?}", c.kind, c.name, c.needs);
    let all: Vec<String> = b.changes.iter().map(line).collect();
    // The new `old` needs the new `api`, and the old `old` does not work with it: they can only change together.
    assert_eq!(all, ["updated api [2]", "added new []", "updated old [0]", "removed gone []", "settings config/big []", "settings config/c.toml []"]);
    assert_eq!((b.changes[0].from.as_deref(), b.changes[0].to.as_deref()), (Some("1.0"), Some("2.0")));

    let p = plan(&r.dir(), &b).unwrap();
    let names = |on: &[usize]| p.files(&b.changes, &on.iter().copied().collect()).into_keys().collect::<Vec<_>>().join(" ");
    assert_eq!(names(&[]), "config/big/a.json config/stays.toml mods/api-1.jar mods/gone.jar mods/old-1.jar mods/stays.jar");
    assert_eq!(names(&[0, 2, 3, 4]), "config/big/a.json config/big/b.json config/stays.toml mods/api-2.jar mods/old-2.jar mods/stays.jar");

    // An instance for a try has exactly these files, and the game can do with them what it likes.
    let s = Scratch { dir: r.tmp.path().join("scratch") };
    util::write_atomic(&s.instance().join("config/left-over.toml"), b"z").unwrap();
    p.build(&s, &b, &Set::from([0, 2]), &r.dir().join("run/default")).unwrap();
    let mut have = util::walk_files(&s.instance()).unwrap();
    have.sort();
    assert_eq!(have, ["config/big/a.json", "config/stays.toml", "mods/api-2.jar", "mods/gone.jar", "mods/old-2.jar", "mods/stays.jar"]);
    std::fs::write(s.instance().join("config/stays.toml"), "x = 7").unwrap();
    assert_eq!(std::fs::read_to_string(r.dir().join("run/default/config/stays.toml")).unwrap(), "x = 1");
    assert!(std::fs::read_to_string(s.dir.join("pack.toml")).unwrap().contains(BACKGROUND));
}

#[test]
fn all_mods_and_another_loader() {
    let r = Rig::new();
    r.inst("mods/a.jar", &fabric("a", "1.0", r#""b": "*", "minecraft": "1.20.1""#));
    r.inst("mods/b.jar", &fabric("b", "1.0", ""));
    r.inst("config/a.toml", b"x = 1");
    // Nothing is known to have worked.
    let b = prepare(&r.dir(), "default", BisectOptions::default()).unwrap();
    assert_eq!((b.base.clone(), b.changes.len()), (None, 2));
    assert!(b.changes.iter().all(|c| c.kind == "mod") && b.changes[0].needs == [1]);

    r.worked();
    assert_eq!(prepare(&r.dir(), "default", BisectOptions { good: Some("latest".into()), ..Default::default() }).unwrap_err().code(), "invalid");
    r.pack("0.17.0");
    r.inst("mods/c.jar", &fabric("c", "1.0", ""));
    let b = prepare(&r.dir(), "default", BisectOptions::default()).unwrap();
    assert_eq!(b.changes.iter().map(|c| (c.kind.as_str(), c.needs.len())).collect::<Vec<_>>(), [("added", 1), ("game", 0)]);
    let p = plan(&r.dir(), &b).unwrap();
    let version = |on: &[usize]| p.setup(&b.changes, &on.iter().copied().collect()).loader_version.clone();
    assert_eq!((version(&[]), version(&[1]), version(&[0, 1])), ("0.16.0".into(), "0.17.0".into(), "0.17.0".into()));
}

fn crash(lines: &[&str], problems: Vec<Problem>) -> SmokeResult {
    let d = Diagnosis { summary: "x".into(), excerpt: lines.iter().map(|l| l.to_string()).collect(), problems, ..Default::default() };
    SmokeResult { outcome: "crashed".into(), diagnosis: Some(d), ..Default::default() }
}

#[test]
fn the_same_crash_or_another_one() {
    let r = Rig::new();
    r.inst("mods/a.jar", &fabric("a", "1.0", ""));
    r.inst("mods/b.jar", &fabric("b", "1.0", ""));
    let mut b = prepare(&r.dir(), "default", BisectOptions::default()).unwrap();
    let npe = ["java.lang.RuntimeException: loading", "at net.minecraft.class_310.method_1(class_310.java:5)", "Caused by: java.lang.NullPointerException: x", "at knot//a.Thing.handler$zbc000$tick(Thing.java:12)"];
    assert_eq!(b.judge(&[0, 1], &crash(&npe, vec![])), Outcome::Bad);
    assert_eq!(b.signature.as_ref().unwrap().trace, ["java.lang.NullPointerException@a.Thing.handler$tick", "java.lang.RuntimeException@net.minecraft.class_.method_"]);
    // Other lines, another wrapper and other generated names: still the same.
    let again = ["java.lang.IllegalStateException: y", "at x.Y.z(Y.java:1)", "Caused by: java.lang.NullPointerException: x", "at knot//a.Thing.handler$zfd001$tick(Thing.java:99)"];
    assert_eq!(b.judge(&[0], &crash(&again, vec![])), Outcome::Bad);
    let other = ["java.lang.NoClassDefFoundError: b/B", "at a.Main.<clinit>(Main.java:1)"];
    assert_eq!(b.judge(&[0], &crash(&other, vec![])), Outcome::Skip);
    assert_eq!(b.judge(&[0], &SmokeResult { outcome: "timeout".into(), ..Default::default() }), Outcome::Skip);
    assert_eq!(b.judge(&[1], &SmokeResult { passed: true, ..Default::default() }), Outcome::Good);

    // Errors of the loader have no stack trace, but name the mods.
    let missing = |m: &str| crash(&[], vec![Problem::error("incompatible_mods", "x").mods(vec![m.into(), "b".into()])]);
    b.signature = None;
    assert_eq!(b.judge(&[0, 1], &missing("a")), Outcome::Bad);
    assert_eq!((b.judge(&[0], &missing("a")), b.judge(&[0], &missing("c"))), (Outcome::Bad, Outcome::Skip));
}

#[test]
fn results_in_words() {
    let r = Rig::new();
    r.inst("mods/a.jar", &fabric("a", "1.0", ""));
    r.worked();
    r.gone("mods/a.jar");
    r.inst("mods/a2.jar", &fabric("a", "2.0", ""));
    r.inst("mods/b.jar", &fabric("b", "1.0", ""));
    let b = prepare(&r.dir(), "default", BisectOptions::default()).unwrap();
    let say = |f: Found| {
        let mut b = b.clone();
        b.finish(f);
        assert_eq!(b.state, State::Done);
        (b.message, b.suggestion.unwrap_or_default())
    };
    let (m, s) = say(Found::Culprits { units: vec![0], confirmed: true });
    assert!(m.starts_with("the cause is a (1.0 → 2.0): with it") && s.starts_with("go back to the version before"), "{m} / {s}");
    let (m, _) = say(Found::Culprits { units: vec![0, 1], confirmed: true });
    assert!(m.contains(" and b do not work together"), "{m}");
    assert!(say(Found::Culprits { units: vec![1], confirmed: false }).1.contains("search again"));
    assert!(say(Found::BrokenBefore).1.contains("older snapshot") && say(Found::NotReproduced).1.contains("in a world"));
}

/// Another process may stop in the middle of a search, and the player may come back to it days later.
#[tokio::test]
async fn interrupted_searches() {
    let r = Rig::new();
    r.inst("mods/a.jar", &fabric("a", "1.0", ""));
    let l = Launcher::with_home(r.tmp.path().join("home")).unwrap();
    assert!(l.bisect_status(&r.dir()).is_none());
    assert_eq!(l.bisect_resume(&r.dir(), true).await.unwrap_err().code(), "not_found");
    let mut b = prepare(&r.dir(), "default", BisectOptions { manual: true, ..Default::default() }).unwrap();
    b.save(&r.dir()).unwrap();
    assert_eq!(l.bisect_status(&r.dir()).unwrap().state, State::Stopped);
    assert_eq!(l.bisect_answer(&r.dir(), Outcome::Good, true).await.unwrap_err().code(), "invalid");
    // With the answers that are there, it can come to its end without a game.
    b.state = State::Waiting;
    b.trying = Some(vec![0]);
    b.save(&r.dir()).unwrap();
    let done = l.bisect_answer(&r.dir(), Outcome::Good, true).await.unwrap();
    assert_eq!((done.state, done.found.clone()), (State::Done, Some(Found::NotReproduced)));
    assert_eq!(l.bisect_resume(&r.dir(), true).await.unwrap().state, State::Done);
    assert!(l.bisect_stop(&r.dir(), true).await.unwrap().is_none());
    assert!(!r.dir().join(".mcpack/bisect.json").exists());
}
