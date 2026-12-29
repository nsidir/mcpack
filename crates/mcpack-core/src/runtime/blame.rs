//! Which mod is behind a stack?

use std::collections::HashMap;

use super::raw::{Frame, Phase};
use crate::graph::Graph;

pub const MINECRAFT: &str = "minecraft";
pub const LOADER: &str = "loader";
pub const JAVA: &str = "java";
pub const LIBRARY: &str = "library";
/// OpenGL / window calls: the time goes to the graphics driver, whoever makes the call.
pub const GRAPHICS: &str = "graphics";

#[derive(Debug, Clone, PartialEq)]
struct Frm {
    who: String,
    /// `com.foo.Bar.tick`
    label: String,
    /// A mixin that wraps a call of the game: what runs below it is still the game's doing.
    wrapper: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Blame {
    pub who: String,
    /// The mod's own code was running (rather than something it called).
    pub own: bool,
    pub method: String,
    /// In whose code the thread started.
    pub thread_owner: String,
}

pub struct Blamer<'a> {
    names: HashMap<&'a str, &'a str>,
    /// Lower-case mod id → mod to charge.
    ids: HashMap<String, &'a str>,
    /// Jar file name → mod to charge.
    files: HashMap<String, &'a str>,
    packages: HashMap<&'a str, &'a str>,
    frames: Vec<Option<Frm>>,
}

fn is_java(c: &str) -> bool {
    ["java.", "javax.", "jdk.", "sun.", "com.sun."].iter().any(|p| c.starts_with(p))
}

fn is_graphics(c: &str) -> bool {
    c.starts_with("org.lwjgl.opengl.") || c.starts_with("org.lwjgl.glfw.") || c.starts_with("org.lwjgl.vulkan.")
}

fn is_minecraft(c: &str) -> bool {
    c.starts_with("net.minecraft.") || c.starts_with("com.mojang.")
}

fn is_loader(c: &str) -> bool {
    ["net.neoforged.", "net.minecraftforge.", "cpw.mods.", "net.fabricmc.loader.", "org.quiltmc.loader.", "org.spongepowered.asm.", "com.llamalad7.mixinextras."]
        .iter()
        .any(|p| c.starts_with(p))
}

impl<'a> Blamer<'a> {
    pub fn new(g: &'a Graph) -> Self {
        let mut b = Self { names: HashMap::new(), ids: HashMap::new(), files: HashMap::new(), packages: HashMap::new(), frames: vec![] };
        for n in &g.nodes {
            b.names.insert(&n.id, &n.name);
            if !matches!(n.kind.as_str(), "mod" | "bundled" | "library") {
                continue;
            }
            let owner = g.owner(&n.id);
            for a in std::iter::once(&n.id).chain(&n.aliases) {
                b.ids.entry(a.to_ascii_lowercase()).or_insert(owner);
            }
            if let Some(f) = n.file.rsplit('/').next().filter(|f| !f.is_empty()) {
                b.files.entry(f.to_string()).or_insert(owner);
            }
        }
        for (p, id) in &g.packages {
            b.packages.insert(p, g.owner(id));
        }
        b
    }

    pub fn is_platform(id: &str) -> bool {
        matches!(id, MINECRAFT | LOADER | JAVA | LIBRARY | GRAPHICS)
    }

    pub fn name(&self, id: &str) -> String {
        match id {
            MINECRAFT => "Minecraft".into(),
            LOADER => "Mod loader".into(),
            JAVA => "Java".into(),
            LIBRARY => "Libraries".into(),
            GRAPHICS => "Graphics driver".into(),
            _ => self.names.get(id).map_or(id, |n| n).to_string(),
        }
    }

    /// Mixins put a mod's method into a game class and name it `handler$abc000$modid$method`.
    fn mixin(&self, method: &str) -> Option<&'a str> {
        if !method.contains('$') {
            return None;
        }
        method.split('$').skip(1).take(3).find_map(|s| self.ids.get(&s.to_ascii_lowercase()).copied())
    }

    fn jar(&self, source: &str) -> Option<&'a str> {
        // `union:/C:/pack/mods/create-1.jar%23123!/`, `file:/…/my%20mod.jar`, `jar:file:/a.jar!/META-INF/jarjar/b.jar!/`
        let plain = source.replace("%20", " ").replace("%5B", "[").replace("%5D", "]").replace("%2B", "+").replace("%27", "'");
        let mut found = None;
        for part in plain.split(['/', '\\', '!']) {
            if let Some(i) = part.rfind(".jar") {
                found = self.files.get(&part[..i + 4]).copied().or(found);
            }
        }
        found
    }

    fn package(&self, class: &str) -> Option<&'a str> {
        let path = class.replace('.', "/");
        let mut p = path.rsplit_once('/')?.0;
        loop {
            if let Some(o) = self.packages.get(p) {
                return Some(o);
            }
            let (up, _) = p.rsplit_once('/')?;
            // `com` or `net` alone says nothing.
            if !up.contains('/') {
                return None;
            }
            p = up;
        }
    }

    /// Whose class is this?
    pub fn class(&self, class: &str, source: Option<&str>, module: Option<&str>) -> String {
        let c = class.trim_start_matches(['[', 'L']).trim_end_matches(';');
        if is_java(c) || c.len() <= 1 {
            return JAVA.into();
        }
        if is_minecraft(c) || (!c.contains('.') && !class.starts_with('[')) {
            return MINECRAFT.into();
        }
        if is_graphics(c) {
            return GRAPHICS.into();
        }
        if let Some(m) = source.and_then(|s| self.jar(s)) {
            return m.into();
        }
        if let Some(m) = module.and_then(|m| self.ids.get(&m.to_ascii_lowercase())) {
            return m.to_string();
        }
        if is_loader(c) {
            return LOADER.into();
        }
        self.package(c).unwrap_or(LIBRARY).into()
    }

    fn classify(&self, f: &Frame) -> Frm {
        let label = format!("{}.{}", f.class, f.method);
        let platform = is_minecraft(f.class) || !f.class.contains('.');
        if platform {
            if let Some(m) = self.mixin(f.method) {
                let wrapper = ["wrapOperation$", "wrapMethod$", "wrapWithCondition$", "redirect$"].iter().any(|p| f.method.starts_with(p)) || f.method.starts_with("mixinextras$");
                return Frm { who: m.into(), label, wrapper };
            }
        }
        Frm { who: self.class(f.class, f.source, f.module), label, wrapper: false }
    }

    /// Prepare for the stacks of a phase (frame numbers are per phase).
    pub fn enter(&mut self, p: &Phase) {
        self.frames = (0..p.frames.len()).map(|i| p.frame(i).map(|f| self.classify(&f))).collect();
    }

    /// `frames`: innermost first.
    pub fn stack(&self, frames: &[usize]) -> Blame {
        let mut inner: Option<&Frm> = None; // the first frame that is not plumbing
        let mut called: Option<&Frm> = None; // the first mod below it
        let mut outer = JAVA;
        for f in frames.iter().filter_map(|i| self.frames.get(*i).and_then(Option::as_ref)) {
            let plumbing = matches!(f.who.as_str(), JAVA | LIBRARY);
            if inner.is_none() && !plumbing {
                inner = Some(f);
            }
            if called.is_none() && !Self::is_platform(&f.who) && !(f.wrapper && inner.is_some_and(|i| i != f)) {
                called = Some(f);
            }
            if f.who != JAVA {
                outer = &f.who;
            }
        }
        // In the driver: name the call and who made it, but blame neither the wrapper nor the game.
        if let Some(gl) = inner.filter(|i| i.who == GRAPHICS) {
            let caller = frames.iter().filter_map(|i| self.frames.get(*i).and_then(Option::as_ref)).find(|f| !matches!(f.who.as_str(), GRAPHICS | JAVA | LIBRARY));
            let call = gl.label.rsplit('.').next().unwrap_or("");
            let method = caller.map_or_else(|| gl.label.clone(), |c| format!("{} → {}", c.label, call.trim_start_matches('n')));
            return Blame { who: GRAPHICS.into(), own: true, method, thread_owner: outer.to_string() };
        }
        let first = frames.first().and_then(|i| self.frames.get(*i)).and_then(Option::as_ref);
        let (f, own) = match (inner, called) {
            (Some(i), Some(c)) => (c, i == c),
            (Some(i), None) => (i, true),
            (None, _) => match first {
                Some(f) => (f, true),
                None => return Blame { who: JAVA.into(), own: true, method: "?".into(), thread_owner: JAVA.into() },
            },
        };
        Blame { who: f.who.clone(), own, method: f.label.clone(), thread_owner: outer.to_string() }
    }

    /// Put a wait of a main thread into words.
    pub fn describe_wait(&self, at: &str) -> String {
        let (call, lock) = at.split_once(" (lock held by ").map_or((at, None), |(c, l)| (c, Some(l.trim_end_matches(')'))));
        if let Some(l) = lock {
            return format!("a lock held by {l}");
        }
        let m = call.rsplit('.').next().unwrap_or(call);
        match () {
            _ if m.contains("wapBuffers") => "vsync or the graphics card (swap buffers)".into(),
            _ if call.starts_with("org.lwjgl.opengl.") => format!("the graphics card ({})", m.trim_start_matches('n')),
            _ if m.contains("limitDisplayFPS") || m.contains("waitEvents") || m.contains("glfwWait") => "the frame limit".into(),
            _ if m.contains("waitLongerForTasks") || m.contains("waitUntilNextTick") || m.contains("managedBlock") || m.contains("waitForTasks") => "the next tick (idle)".into(),
            _ => call.to_string(),
        }
    }
}
