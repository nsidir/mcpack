//! Settings of the player that are the same in all packs: keys, sound, language, the way it is controlled.
//!
//! Only what somebody changes in a game is taken over, by comparing `options.txt` of the main menu with the
//! one the game leaves behind. So the defaults of one pack never replace the choices of another, and what
//! a pack sets in `pack.toml` stays with that pack. Graphics stay with the pack, too: what runs well in a
//! small one does not in a big one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::instance::options;
use crate::meta::{self, loader::LoaderKind};
use crate::pack::Pack;
use crate::{paths, util, Launcher};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shared {
    pub at_ms: u64,
    /// Name of the pack the last change came from.
    pub from: String,
    /// As versions since 1.13 write them.
    pub options: BTreeMap<String, String>,
}

/// What is shared besides `key_*` and `soundCategory_*`, as long as the value makes sense.
const PLAIN: &[&str] = &[
    "lang", "mouseSensitivity", "mouseWheelSensitivity", "discrete_mouse_scroll", "invertYMouse", "invertXMouse", "autoJump", "toggleCrouch", "toggleSprint", "toggleAttack", "toggleUse", "fov", "fovEffectScale", "screenEffectScale", "gamma",
    "guiScale", "fullscreen", "bobView", "showSubtitles", "directionalAudio", "chatScale", "chatWidth", "chatOpacity", "chatHeightFocused", "chatHeightUnfocused", "textBackgroundOpacity", "chatLineSpacing", "darkMojangStudiosBackground",
    "hideLightningFlashes", "damageTiltStrength", "glintSpeed", "glintStrength", "narrator", "operatorItemsTab", "sprintWindow", "rotateWithMinecart",
];

/// Key numbers before 1.13 (LWJGL 2) and their names since.
const KEYS: &[(i32, &str)] = &[
    (0, "unknown"), (2, "1"), (3, "2"), (4, "3"), (5, "4"), (6, "5"), (7, "6"), (8, "7"), (9, "8"), (10, "9"), (11, "0"), (12, "minus"), (13, "equal"), (14, "backspace"), (15, "tab"),
    (16, "q"), (17, "w"), (18, "e"), (19, "r"), (20, "t"), (21, "y"), (22, "u"), (23, "i"), (24, "o"), (25, "p"), (26, "left.bracket"), (27, "right.bracket"), (28, "enter"), (29, "left.control"),
    (30, "a"), (31, "s"), (32, "d"), (33, "f"), (34, "g"), (35, "h"), (36, "j"), (37, "k"), (38, "l"), (39, "semicolon"), (40, "apostrophe"), (41, "grave.accent"), (42, "left.shift"), (43, "backslash"),
    (44, "z"), (45, "x"), (46, "c"), (47, "v"), (48, "b"), (49, "n"), (50, "m"), (51, "comma"), (52, "period"), (53, "slash"), (54, "right.shift"), (55, "keypad.multiply"), (56, "left.alt"), (57, "space"), (58, "caps.lock"),
    (59, "f1"), (60, "f2"), (61, "f3"), (62, "f4"), (63, "f5"), (64, "f6"), (65, "f7"), (66, "f8"), (67, "f9"), (68, "f10"), (69, "num.lock"), (70, "scroll.lock"), (71, "keypad.7"), (72, "keypad.8"), (73, "keypad.9"), (74, "keypad.subtract"),
    (75, "keypad.4"), (76, "keypad.5"), (77, "keypad.6"), (78, "keypad.add"), (79, "keypad.1"), (80, "keypad.2"), (81, "keypad.3"), (82, "keypad.0"), (83, "keypad.decimal"), (87, "f11"), (88, "f12"), (100, "f13"), (101, "f14"), (102, "f15"),
    (156, "keypad.enter"), (157, "right.control"), (181, "keypad.divide"), (184, "right.alt"), (197, "pause"), (199, "home"), (200, "up"), (201, "page.up"), (203, "left"), (205, "right"), (207, "end"), (208, "down"), (209, "page.down"), (210, "insert"), (211, "delete"),
    (219, "left.win"), (220, "right.win"),
];
const MODIFIERS: &[&str] = &["CONTROL", "SHIFT", "ALT", "NONE"];

/// What a version and its loader can read.
#[derive(Debug, Clone, Copy)]
struct Game {
    /// Keys have names.
    named_keys: bool,
    /// `:CONTROL` after a key. Without Forge the game would not read the rest of the file either.
    modifiers: bool,
    /// `en_us` and not `en_US`.
    small_lang: bool,
}

impl Game {
    fn of(mc: &str, loader: LoaderKind) -> Self {
        Self { named_keys: meta::mc_at_least(mc, "1.13"), modifiers: loader.is_forge_like() && meta::mc_at_least(mc, "1.9"), small_lang: meta::mc_at_least(mc, "1.11") }
    }
}

fn number(v: &str, from: f64, to: f64) -> bool {
    v.parse::<f64>().is_ok_and(|n| (from..=to).contains(&n))
}

/// The value in the shared form; `None` for what is not shared or makes no sense.
fn read(k: &str, v: &str, game: Game) -> Option<String> {
    if k.starts_with("key_") {
        let (key, modifier) = v.split_once(':').map_or((v, None), |(a, b)| (a, Some(b)));
        if modifier.is_some_and(|m| !MODIFIERS.contains(&m)) {
            return None;
        }
        let name = match game.named_keys {
            true => key.to_string(),
            false => {
                let n: i32 = key.parse().ok()?;
                match n {
                    -100 => "key.mouse.left".into(),
                    -99 => "key.mouse.right".into(),
                    -98 => "key.mouse.middle".into(),
                    -97..=-85 => format!("key.mouse.{}", n + 101),
                    _ => format!("key.keyboard.{}", KEYS.iter().find(|(c, _)| *c == n)?.1),
                }
            }
        };
        let good = ["key.keyboard.", "key.mouse.", "scancode."].iter().any(|p| name.starts_with(p));
        return good.then(|| modifier.filter(|m| *m != "NONE").map_or(name.clone(), |m| format!("{name}:{m}")));
    }
    if k.starts_with("soundCategory_") {
        return number(v, 0.0, 1.0).then(|| v.to_string());
    }
    if !PLAIN.contains(&k) || v.is_empty() {
        return None;
    }
    match k {
        "lang" => Some(v.to_lowercase()),
        // Mods for bright nights write values the game itself cannot have.
        "gamma" => number(v, 0.0, 1.0).then(|| v.to_string()),
        _ => Some(v.to_string()),
    }
}

/// The other way round, for one version.
fn write(k: &str, v: &str, game: Game) -> Option<String> {
    if k.starts_with("key_") {
        let (name, modifier) = v.split_once(':').map_or((v, None), |(a, b)| (a, Some(b)));
        let key = match game.named_keys {
            true => name.to_string(),
            false => match name.strip_prefix("key.mouse.") {
                Some("left") => "-100".into(),
                Some("right") => "-99".into(),
                Some("middle") => "-98".into(),
                Some(n) => (n.parse::<i32>().ok().filter(|n| (4..=16).contains(n))? - 101).to_string(),
                None => {
                    let n = name.strip_prefix("key.keyboard.")?;
                    KEYS.iter().find(|(_, x)| *x == n)?.0.to_string()
                }
            },
        };
        return match modifier {
            Some(_) if !game.modifiers => None,
            Some(m) => Some(format!("{key}:{m}")),
            None => Some(key),
        };
    }
    match k {
        "lang" if !game.small_lang => Some(match v.split_once('_') {
            Some((a, b)) => format!("{a}_{}", b.to_uppercase()),
            None => v.to_string(),
        }),
        _ => Some(v.to_string()),
    }
}

/// The shared settings of an `options.txt`.
fn of_file(path: &Path, game: Game) -> BTreeMap<String, String> {
    options::read(path).into_iter().filter_map(|(k, v)| Some((k.clone(), read(&k, &v, game)?))).collect()
}

/// Write them into an `options.txt`, except those the pack decides itself. `data_version`: of the game, for
/// a file that does not say which version wrote it: the game takes it for a very old one and fails to
/// read names of keys.
fn apply(path: &Path, shared: &Shared, own: &[String], game: Game, data_version: Option<i64>) -> Result<usize> {
    let mut lines = options::read(path);
    let versioned = lines.iter().any(|(k, _)| k == "version");
    let before = of_file(path, game);
    let wanted: Vec<(String, String)> = shared
        .options
        .iter()
        .filter(|(k, v)| !own.contains(k) && before.get(*k) != Some(*v))
        .filter(|(k, _)| !game.named_keys || versioned || data_version.is_some() || !k.starts_with("key_"))
        .filter_map(|(k, v)| Some((k.clone(), write(k, v, game)?)))
        .collect();
    if wanted.is_empty() {
        return Ok(0);
    }
    if let (true, false, Some(v)) = (game.named_keys, versioned, data_version) {
        lines.insert(0, ("version".into(), v.to_string()));
    }
    let n = wanted.len();
    for (k, v) in wanted {
        options::set(&mut lines, &k, v);
    }
    let text: String = lines.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let bytes = util::TextFile::read_if_exists(path)?.map_or_else(|| text.clone().into_bytes(), |t| t.encode(&text));
    util::write_atomic(path, &bytes)?;
    Ok(n)
}

/// What a new game starts with, in all versions. A file that the game has not written yet has none of it.
fn is_default(k: &str, v: &str) -> Option<bool> {
    let key = match k.strip_prefix("key_key.") {
        Some("attack") => "key.mouse.left",
        Some("use") => "key.mouse.right",
        Some("pickItem") => "key.mouse.middle",
        Some("forward") => "key.keyboard.w",
        Some("left") => "key.keyboard.a",
        Some("back") => "key.keyboard.s",
        Some("right") => "key.keyboard.d",
        Some("jump") => "key.keyboard.space",
        Some("sneak") => "key.keyboard.left.shift",
        Some("sprint") => "key.keyboard.left.control",
        Some("drop") => "key.keyboard.q",
        Some("inventory") => "key.keyboard.e",
        Some("chat") => "key.keyboard.t",
        Some("playerlist") => "key.keyboard.tab",
        Some("command") => "key.keyboard.slash",
        Some("swapOffhand" | "swapHands") => "key.keyboard.f",
        Some("screenshot") => "key.keyboard.f2",
        Some("togglePerspective") => "key.keyboard.f5",
        Some("fullscreen") => "key.keyboard.f11",
        Some(n) => return n.strip_prefix("hotbar.").map(|n| v.strip_prefix("key.keyboard.") == Some(n)),
        None => "",
    };
    if !key.is_empty() {
        return Some(v == key);
    }
    let number = |d: f64| Some(v.parse() == Ok(d));
    match k {
        _ if k.starts_with("soundCategory_") => number(1.0),
        "mouseSensitivity" => number(0.5),
        "fov" | "guiScale" => number(0.0),
        "lang" => Some(v == "en_us"),
        "invertYMouse" | "toggleCrouch" | "toggleSprint" | "fullscreen" | "showSubtitles" => Some(v == "false"),
        "bobView" => Some(v == "true"),
        _ => None,
    }
}

/// What the player changed while the game ran. Settings that were not there before are mostly defaults that
/// the game or a mod wrote.
fn changes(menu: &BTreeMap<String, String>, end: &BTreeMap<String, String>, own: &[String]) -> BTreeMap<String, String> {
    let changed = |k: &str, v: &str| menu.get(k).map_or_else(|| is_default(k, v) == Some(false), |m| m != v);
    end.iter().filter(|(k, v)| !own.contains(k) && changed(k, v)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// One game and the settings it started with.
pub(crate) struct Watched {
    path: PathBuf,
    game: Game,
    own: Vec<String>,
    name: String,
    menu: Option<BTreeMap<String, String>>,
}

impl Watched {
    /// The game is at its menu: from now on, it is the player who changes something.
    pub fn menu(&mut self) {
        self.menu = Some(of_file(&self.path, self.game));
    }
}

impl Launcher {
    fn shared_file(&self) -> PathBuf {
        self.ctx.paths.home.join("shared-settings.json")
    }

    pub fn shared_settings(&self) -> Shared {
        std::fs::read(self.shared_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Forget all of them. The packs keep what they have.
    pub fn forget_shared_settings(&self) -> Result<()> {
        util::remove_if_exists(&self.shared_file())
    }

    fn watched(&self, dir: &Path, profile: &str) -> Result<Watched> {
        let pack = Pack::load(dir)?;
        let eff = pack.effective(profile)?;
        Ok(Watched {
            path: paths::instance_dir(dir, profile).join("options.txt"),
            game: Game::of(&eff.minecraft, pack.file.pack.loader.kind),
            own: eff.options.keys().cloned().collect(),
            name: pack.file.pack.name.clone(),
            menu: None,
        })
    }

    /// Take all shared settings from one pack, as it is now.
    pub fn take_shared_settings(&self, dir: &Path, profile: &str) -> Result<Shared> {
        let w = self.watched(&Self::norm(dir), profile)?;
        let options: BTreeMap<String, String> = of_file(&w.path, w.game).into_iter().filter(|(k, _)| !w.own.contains(k)).collect();
        if options.is_empty() {
            return Err(Error::NotFound(format!("settings of {}: it was never played", w.name)));
        }
        self.share(options, &w.name)
    }

    fn share(&self, options: BTreeMap<String, String>, from: &str) -> Result<Shared> {
        let mut all = self.shared_settings();
        all.options.extend(options);
        (all.at_ms, all.from) = (util::now_millis(), from.to_string());
        util::write_atomic(&self.shared_file(), &serde_json::to_vec_pretty(&all)?)?;
        Ok(all)
    }

    /// Before a launch: give the pack the player's settings. Returns how many were different.
    pub(crate) fn apply_shared_settings(&self, dir: &Path, profile: &str) -> Result<usize> {
        if !self.ctx.cfg().share_settings || self.is_scratch(dir) {
            return Ok(0);
        }
        let w = self.watched(dir, profile)?;
        let mc = Pack::load(dir)?.effective(profile)?.minecraft;
        apply(&w.path, &self.shared_settings(), &w.own, w.game, crate::worlds::data_version(&self.ctx.paths.versions(), &mc))
    }

    pub(crate) fn watch_settings(&self, dir: &Path, profile: &str) -> Option<Watched> {
        if !self.ctx.cfg().share_settings || self.is_scratch(dir) {
            return None;
        }
        self.watched(dir, profile).map_err(|e| tracing::warn!("settings of {} are not shared: {e}", dir.display())).ok()
    }

    /// After a game: what the player changed in it is for all packs.
    pub(crate) fn keep_settings(&self, w: Watched) {
        let Some(menu) = &w.menu else { return };
        let new = changes(menu, &of_file(&w.path, w.game), &w.own);
        if !new.is_empty() {
            tracing::info!("{} settings changed in {} are now for all packs", new.len(), w.name);
            if let Err(e) = self.share(new, &w.name) {
                tracing::warn!("cannot keep the settings: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: Game = Game { named_keys: false, modifiers: true, small_lang: true };
    const NEW: Game = Game { named_keys: true, modifiers: false, small_lang: true };

    fn map(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn old_and_new_keys() {
        for (old, new) in [("17", "key.keyboard.w"), ("-100", "key.mouse.left"), ("-97", "key.mouse.4"), ("42", "key.keyboard.left.shift"), ("0", "key.keyboard.unknown"), ("29", "key.keyboard.left.control")] {
            assert_eq!(read("key_key.x", old, OLD).as_deref(), Some(new));
            assert_eq!(write("key_key.x", new, OLD).as_deref(), Some(old));
            assert_eq!(write("key_key.x", new, NEW).as_deref(), Some(new));
        }
        assert_eq!(read("key_key.jei.recipe", "19:CONTROL", OLD).as_deref(), Some("key.keyboard.r:CONTROL"));
        assert_eq!(read("key_key.x", "19:NONE", OLD).as_deref(), Some("key.keyboard.r"));
        // Without Forge, one such line would make the game forget the whole file.
        assert_eq!(write("key_key.x", "key.keyboard.r:CONTROL", NEW), None);
        assert_eq!(write("key_key.x", "key.keyboard.world.1", OLD), None);
        assert!(read("key_key.x", "nonsense", NEW).is_none() && read("key_key.x", "99999", OLD).is_none());
        let numbers: std::collections::BTreeSet<i32> = KEYS.iter().map(|k| k.0).collect();
        let names: std::collections::BTreeSet<&str> = KEYS.iter().map(|k| k.1).collect();
        assert!(numbers.len() == KEYS.len() && names.len() == KEYS.len());
    }

    #[test]
    fn only_settings_of_the_player() {
        assert_eq!(read("lang", "de_DE", OLD).as_deref(), Some("de_de"));
        assert_eq!(write("lang", "de_de", Game { small_lang: false, ..OLD }).as_deref(), Some("de_DE"));
        assert_eq!(read("gamma", "0.5", NEW).as_deref(), Some("0.5"));
        assert!(read("gamma", "100.0", NEW).is_none() && read("soundCategory_master", "x", NEW).is_none());
        for k in ["renderDistance", "resourcePacks", "graphicsMode", "maxFps", "version", "lastServer"] {
            assert!(read(k, "1", NEW).is_none(), "{k}");
        }
    }

    #[test]
    fn a_change_goes_to_the_other_pack() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a.txt"), t.path().join("b.txt"));
        std::fs::write(&a, "version:1343\nkey_key.forward:17\nkey_key.jump:57\nsoundCategory_master:1.0\nfov:0.0\n").unwrap();
        let menu = of_file(&a, OLD);
        // The player moves one key, and a mod writes a new line.
        std::fs::write(&a, "version:1343\nkey_key.forward:18\nkey_key.jump:57\nsoundCategory_master:0.25\nfov:0.5\nkey_key.mod:30\n").unwrap();
        let new = changes(&menu, &of_file(&a, OLD), &["fov".into()]);
        assert_eq!(new, map(&[("key_key.forward", "key.keyboard.e"), ("soundCategory_master", "0.25")]));

        // The first game of a pack: there was no file yet that could be compared.
        let first = map(&[("key_key.forward", "key.keyboard.w"), ("key_key.jump", "key.keyboard.j"), ("key_key.mod", "key.keyboard.k"), ("key_key.hotbar.3", "key.keyboard.3"), ("soundCategory_music", "0.0"), ("soundCategory_master", "1.0"), ("lang", "en_us")]);
        assert_eq!(changes(&map(&[]), &first, &[]), map(&[("key_key.jump", "key.keyboard.j"), ("soundCategory_music", "0.0")]));

        let shared = Shared { options: new, ..Default::default() };
        std::fs::write(&b, "version:3955\r\nkey_key.forward:key.keyboard.w\r\nrenderDistance:12\r\n").unwrap();
        // This pack decides about the sound itself.
        assert_eq!(apply(&b, &shared, &["soundCategory_master".into()], NEW, None).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "version:3955\r\nkey_key.forward:key.keyboard.e\r\nrenderDistance:12\r\n");
        assert_eq!(apply(&b, &shared, &["soundCategory_master".into()], NEW, None).unwrap(), 0);
    }

    #[test]
    fn a_file_without_a_version() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("options.txt");
        let shared = Shared { options: map(&[("key_key.jump", "key.keyboard.j"), ("lang", "de_de")]), ..Default::default() };
        std::fs::write(&f, "tutorialStep:none\n").unwrap();
        // Not known which version it is: the game would read names of keys as numbers and fail.
        assert_eq!(apply(&f, &shared, &[], NEW, None).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "tutorialStep:none\nlang:de_de\n");
        assert_eq!(apply(&f, &shared, &[], NEW, Some(3955)).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "version:3955\ntutorialStep:none\nlang:de_de\nkey_key.jump:key.keyboard.j\n");
    }

    #[test]
    fn from_pack_to_pack() {
        let t = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(t.path().join("home")).unwrap();
        for (p, mc) in [("a", "1.12.2"), ("b", "1.21.1")] {
            util::write_atomic(&t.path().join(p).join("pack.toml"), format!("[pack]\nname = \"{p}\"\nminecraft = \"{mc}\"\n").as_bytes()).unwrap();
        }
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        let (fa, fb) = (a.join("run/default/options.txt"), b.join("run/default/options.txt"));
        util::write_atomic(&fa, b"version:1343\nkey_key.jump:57\n").unwrap();
        util::write_atomic(&fb, b"version:3955\nkey_key.jump:key.keyboard.space\n").unwrap();
        // Nobody asked for it.
        assert!(l.watch_settings(&a, "default").is_none());
        l.config_set("share_settings", "true").unwrap();
        let mut w = l.watch_settings(&a, "default").unwrap();
        w.menu();
        util::write_atomic(&fa, b"version:1343\nkey_key.jump:36\n").unwrap();
        l.keep_settings(w);
        assert_eq!((l.shared_settings().from.as_str(), l.shared_settings().options.len()), ("a", 1));
        assert_eq!(l.apply_shared_settings(&b, "default").unwrap(), 1);
        assert!(std::fs::read_to_string(&fb).unwrap().contains("key_key.jump:key.keyboard.j\n"));
        // A game that did not come to its menu changed nothing that counts.
        let w = l.watch_settings(&b, "default").unwrap();
        util::write_atomic(&fb, b"version:3955\nkey_key.jump:key.keyboard.x\n").unwrap();
        l.keep_settings(w);
        assert_eq!(l.shared_settings().options["key_key.jump"], "key.keyboard.j");
        l.take_shared_settings(&b, "default").unwrap();
        assert_eq!(l.shared_settings().options["key_key.jump"], "key.keyboard.x");
    }
}
