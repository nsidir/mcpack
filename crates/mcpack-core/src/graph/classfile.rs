//! Just enough of the class file format to see what a mod's code refers to: the constant pool
//! (classes, descriptors, strings) and old Forge's `@Mod` annotation.

/// What one class refers to.
#[derive(Debug, Default)]
pub struct ClassInfo {
    /// Internal name (`com/foo/Bar`).
    pub name: String,
    /// Classes it mentions (internal names, itself excluded), including those in descriptors and
    /// class names written as strings (`Class.forName`, mixin targets).
    pub refs: Vec<String>,
    /// String constants.
    pub strings: Vec<String>,
    /// Asks the loader whether some mod is present (`ModList.isLoaded`, `isModLoaded`, …).
    pub checks_mods: bool,
    pub mixin: bool,
    pub forge: OldForge,
}

/// What Forge up to 1.12 finds in classes rather than in files.
#[derive(Debug, Default, Clone)]
pub struct OldForge {
    /// `@Mod(modid = …, name = …, version = …, dependencies = …)` (or just the id).
    pub mods: Vec<ForgeMod>,
    /// Ids that count as present besides: `@API(provides = …)`, and what may be the id of a mod that a
    /// core mod declares in its code.
    pub provides: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ForgeMod {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub dependencies: Option<String>,
    /// `acceptedMinecraftVersions`
    pub minecraft: Option<String>,
    /// `clientSideOnly`: a server does not load it.
    pub client_only: bool,
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn u1(&mut self) -> Option<u8> {
        let v = *self.b.get(self.i)?;
        self.i += 1;
        Some(v)
    }
    fn u2(&mut self) -> Option<usize> {
        Some(((self.u1()? as usize) << 8) | self.u1()? as usize)
    }
    fn u4(&mut self) -> Option<usize> {
        Some((self.u2()? << 16) | self.u2()?)
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }
}

/// Classes nobody needs to hear about: the JDK, the game and the libraries it ships with.
pub fn is_platform_class(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "java/", "javax/", "jdk/", "sun/", "com/sun/", "net/minecraft/", "com/mojang/", "org/lwjgl/", "it/unimi/dsi/", "org/apache/",
        "com/google/", "io/netty/", "org/slf4j/", "org/joml/", "net/minecraftforge/", "net/neoforged/", "cpw/mods/", "net/fabricmc/loader/",
        "net/fabricmc/api/", "org/quiltmc/loader/", "org/objectweb/asm/", "org/spongepowered/asm/", "com/llamalad7/mixinextras/", "org/jetbrains/annotations/",
        "org/intellij/", "scala/", "org/w3c/", "org/xml/", "com/ibm/icu/", "org/jspecify/", "paulscode/", "org/antlr/",
    ];
    // Vanilla classes without a package only exist obfuscated (`abc`); mods always have a package.
    !name.contains('/') || PREFIXES.iter().any(|p| name.starts_with(p))
}

fn descriptor_classes(d: &str, out: &mut Vec<String>) {
    let mut rest = d;
    while let Some(i) = rest.find('L') {
        let tail = &rest[i + 1..];
        // Generic signatures use `<` inside a class name; stop at whichever comes first.
        let Some(end) = tail.find([';', '<', '(', ' ']) else { return };
        let name = &tail[..end];
        if name.contains('/') && !is_platform_class(name) {
            out.push(name.to_string());
        }
        rest = &tail[end..];
    }
}

/// `com.foo.Bar` / `com.foo.Bar$Baz` written as text.
fn dotted_class(s: &str) -> Option<String> {
    if s.len() < 7 || s.len() > 200 || s.bytes().filter(|b| *b == b'.').count() < 2 {
        return None;
    }
    if !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'$')) {
        return None;
    }
    let last = s.rsplit('.').next()?;
    if !last.starts_with(|c: char| c.is_ascii_uppercase()) || !s.starts_with(|c: char| c.is_ascii_lowercase()) {
        return None;
    }
    let n = s.replace('.', "/");
    (!is_platform_class(&n)).then_some(n)
}

struct Pool<'a> {
    utf: Vec<Option<&'a [u8]>>,
    /// Where the name of each class is.
    classes: Vec<usize>,
    strings: Vec<usize>,
    numbers: std::collections::HashMap<usize, usize>,
}

impl<'a> Pool<'a> {
    /// The constant pool; afterwards the reader stands at the access flags.
    fn read(r: &mut Reader<'a>) -> Option<Self> {
        if r.u4()? != 0xCAFE_BABE {
            return None;
        }
        r.take(4)?;
        let count = r.u2()?;
        let mut p = Pool { utf: vec![None; count.max(1)], classes: vec![0; count.max(1)], strings: vec![], numbers: Default::default() };
        let mut i = 1;
        while i < count {
            match r.u1()? {
                1 => {
                    let n = r.u2()?;
                    p.utf[i] = Some(r.take(n)?);
                }
                3 => drop(p.numbers.insert(i, r.u4()?)),
                4 | 9 | 10 | 11 | 12 | 17 | 18 => {
                    r.take(4)?;
                }
                5 | 6 => {
                    r.take(8)?;
                    i += 1;
                }
                7 => p.classes[i] = r.u2()?,
                8 => p.strings.push(r.u2()?),
                16 | 19 | 20 => {
                    r.take(2)?;
                }
                15 => {
                    r.take(3)?;
                }
                _ => return None,
            }
            i += 1;
        }
        Some(p)
    }

    fn text(&self, i: usize) -> Option<std::borrow::Cow<'a, str>> {
        self.utf.get(i).copied().flatten().map(String::from_utf8_lossy)
    }

    fn class(&self, i: usize) -> Option<String> {
        self.text(*self.classes.get(i)?).map(|c| c.into_owned())
    }

    fn string(&self, i: usize) -> Option<String> {
        self.text(i).map(|s| s.into_owned())
    }
}

/// The superclass and the interfaces of a class.
pub fn supertypes(bytes: &[u8]) -> Option<Vec<String>> {
    let mut r = Reader { b: bytes, i: 0 };
    let pool = Pool::read(&mut r)?;
    r.take(4)?; // access flags, this class
    let mut out = Vec::from_iter(pool.class(r.u2()?));
    for _ in 0..r.u2()? {
        out.extend(pool.class(r.u2()?));
    }
    Some(out)
}

/// What old Forge finds in a class, without everything else [`parse`] reads.
pub fn old_forge(bytes: &[u8]) -> Option<OldForge> {
    let mut r = Reader { b: bytes, i: 0 };
    let pool = Pool::read(&mut r)?;
    r.take(4)?;
    Some(forge_things(&mut r, &pool))
}

pub fn parse(bytes: &[u8]) -> Option<ClassInfo> {
    let mut r = Reader { b: bytes, i: 0 };
    let pool = Pool::read(&mut r)?;
    r.take(2)?; // access flags
    let this = r.u2()?;
    let mut info = ClassInfo { name: pool.class(this)?, ..Default::default() };

    let mut is_loader_api = false;
    let (mut asks, mut asks_loaded) = (false, false);
    for c in pool.classes.iter().filter(|c| **c != 0) {
        let Some(n) = pool.text(*c) else { continue };
        if n.starts_with('[') {
            descriptor_classes(&n, &mut info.refs);
        } else {
            is_loader_api |= matches!(
                n.as_ref(),
                "net/neoforged/fml/ModList" | "net/neoforged/fml/loading/LoadingModList" | "net/minecraftforge/fml/ModList"
                    | "net/minecraftforge/fml/loading/LoadingModList" | "net/minecraftforge/fml/common/Loader" | "cpw/mods/fml/common/Loader"
                    | "net/fabricmc/loader/api/FabricLoader" | "org/quiltmc/loader/api/QuiltLoader"
            );
            if !is_platform_class(&n) {
                info.refs.push(n.into_owned());
            }
        }
    }
    for u in pool.utf.iter().flatten() {
        match *u {
            b"isModLoaded" => asks = true,
            b"isLoaded" | b"getModFileById" | b"getModContainerById" | b"getModContainer" | b"getIndexedModList" => asks_loaded = true,
            b"Lorg/spongepowered/asm/mixin/Mixin;" => info.mixin = true,
            _ => {}
        }
        if u.len() > 4000 {
            continue;
        }
        let Ok(s) = std::str::from_utf8(u) else { continue };
        if (s.starts_with('(') || s.starts_with('L') || s.starts_with('[') || s.starts_with('<')) && s.contains('/') {
            descriptor_classes(s, &mut info.refs);
        } else if let Some(n) = dotted_class(s) {
            info.refs.push(n);
        }
    }
    info.checks_mods = asks || (asks_loaded && is_loader_api);
    for s in &pool.strings {
        if let Some(t) = pool.text(*s) {
            if t.len() >= 2 && t.len() <= 200 {
                info.strings.push(t.into_owned());
            }
        }
    }
    info.refs.sort();
    info.refs.dedup();
    let me = info.name.clone();
    info.refs.retain(|n| *n != me);
    info.strings.sort();
    info.strings.dedup();
    info.forge = forge_things(&mut r, &pool);
    Some(info)
}

/// The reader stands right after `this_class`.
fn forge_things(r: &mut Reader, pool: &Pool) -> OldForge {
    let mut out = OldForge::default();
    let (mut annotated, mut container) = (false, false);
    for u in pool.utf.iter().flatten() {
        match *u {
            b"Lnet/minecraftforge/fml/common/Mod;" | b"Lcpw/mods/fml/common/Mod;" | b"Lnet/minecraftforge/fml/common/API;" | b"Lcpw/mods/fml/common/API;" => annotated = true,
            b"net/minecraftforge/fml/common/DummyModContainer" | b"cpw/mods/fml/common/DummyModContainer" => container = true,
            _ => {}
        }
    }
    if annotated {
        for (ty, values) in annotations(r, pool).unwrap_or_default() {
            if ty.ends_with("/fml/common/Mod;") {
                let mut m = ForgeMod::default();
                for (key, v) in values {
                    match key.as_str() {
                        "modid" | "value" => m.id = v,
                        "name" => m.name = Some(v),
                        "version" => m.version = Some(v),
                        "dependencies" => m.dependencies = Some(v),
                        "acceptedMinecraftVersions" => m.minecraft = Some(v),
                        "clientSideOnly" => m.client_only = v == "true",
                        _ => {}
                    }
                }
                if !m.id.is_empty() {
                    out.mods.push(m);
                }
            } else if ty.ends_with("/fml/common/API;") {
                out.provides.extend(values.into_iter().filter(|(k, v)| k == "provides" && !v.is_empty()).map(|(_, v)| v));
            }
        }
    }
    if container {
        // One of these is the id, which is only put together when the code runs.
        let id = |s: &String| (2..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'|')) && s.bytes().any(|b| b.is_ascii_alphabetic());
        out.provides.extend(pool.strings.iter().filter_map(|s| pool.string(*s)).filter(id));
    }
    out
}

/// The type of an annotation, and the texts in it by their names.
type Annotation = (String, Vec<(String, String)>);

/// Annotations of a class; the reader stands right after `this_class`.
fn annotations(r: &mut Reader, pool: &Pool) -> Option<Vec<Annotation>> {
    r.u2()?; // super
    let interfaces = r.u2()?;
    r.take(interfaces * 2)?;
    for _ in 0..2 {
        // fields, then methods
        for _ in 0..r.u2()? {
            r.take(6)?;
            for _ in 0..r.u2()? {
                r.u2()?;
                let n = r.u4()?;
                r.take(n)?;
            }
        }
    }
    let mut out = Vec::new();
    for _ in 0..r.u2()? {
        let name = pool.text(r.u2()?);
        let n = r.u4()?;
        let body = r.take(n)?;
        if name.as_deref() != Some("RuntimeVisibleAnnotations") {
            continue;
        }
        let mut a = Reader { b: body, i: 0 };
        for _ in 0..a.u2()? {
            let ty = pool.string(a.u2()?)?;
            let mut values = Vec::new();
            for _ in 0..a.u2()? {
                let key = pool.string(a.u2()?)?;
                if let Some(v) = element(&mut a, pool, 0)? {
                    values.push((key, v));
                }
            }
            out.push((ty, values));
        }
    }
    Some(out)
}

/// Skip one annotation value; a text is returned, and yes or no as one.
fn element(a: &mut Reader, pool: &Pool, depth: u32) -> Option<Option<String>> {
    // Real ones are two or three levels deep; a made-up one must not use up the stack.
    if depth > 32 {
        return None;
    }
    match a.u1()? {
        b's' => {
            let i = a.u2()?;
            return Some(pool.string(i));
        }
        b'Z' => {
            let i = a.u2()?;
            return Some(pool.numbers.get(&i).map(|n| (*n != 0).to_string()));
        }
        b'e' => {
            a.take(4)?;
        }
        b'@' => {
            a.u2()?;
            for _ in 0..a.u2()? {
                a.u2()?;
                element(a, pool, depth + 1)?;
            }
        }
        b'[' => {
            for _ in 0..a.u2()? {
                element(a, pool, depth + 1)?;
            }
        }
        _ => {
            a.take(2)?;
        }
    }
    Some(None)
}

/// Old Forge's dependency string: `required-after:foo@[1.0,);after:bar` → (id, range, required).
/// What only concerns servers is left out.
pub fn forge_dependencies(s: &str) -> Vec<(String, String, bool)> {
    s.split(';')
        .filter_map(|part| {
            let (how, what) = part.trim().split_once(':')?;
            let (id, range) = what.split_once('@').unwrap_or((what, "*"));
            let id = id.trim();
            let words: Vec<&str> = how.split('-').map(str::trim).collect();
            if id.is_empty() || id == "*" || words.contains(&"server") {
                return None;
            }
            Some((id.to_string(), range.trim().to_string(), words.contains(&"required")))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod testing {
    /// A minimal class file: `name` refers to `classes`, holds `strings`, and mentions `utf8` entries.
    /// `forge` adds an `@Mod` annotation with these members (texts, or `true` and `false`).
    pub fn class(name: &str, classes: &[&str], strings: &[&str], utf8: &[&str], forge: Option<&[(&str, &str)]>) -> Vec<u8> {
        let mut pool: Vec<u8> = Vec::new();
        let mut n: u16 = 0;
        let utf = |pool: &mut Vec<u8>, n: &mut u16, s: &str| -> u16 {
            pool.push(1);
            pool.extend((s.len() as u16).to_be_bytes());
            pool.extend(s.as_bytes());
            *n += 1;
            *n
        };
        let r = |pool: &mut Vec<u8>, n: &mut u16, tag: u8, i: u16| -> u16 {
            pool.push(tag);
            pool.extend(i.to_be_bytes());
            *n += 1;
            *n
        };
        let u = utf(&mut pool, &mut n, name);
        let this = r(&mut pool, &mut n, 7, u);
        for c in classes {
            let u = utf(&mut pool, &mut n, c);
            r(&mut pool, &mut n, 7, u);
        }
        for s in strings {
            let u = utf(&mut pool, &mut n, s);
            r(&mut pool, &mut n, 8, u);
        }
        for s in utf8 {
            utf(&mut pool, &mut n, s);
        }
        let mut attrs: Vec<u8> = vec![0, 0];
        if let Some(members) = forge {
            let attr = utf(&mut pool, &mut n, "RuntimeVisibleAnnotations");
            let ty = utf(&mut pool, &mut n, "Lnet/minecraftforge/fml/common/Mod;");
            let mut body: Vec<u8> = vec![0, 1];
            body.extend(ty.to_be_bytes());
            body.extend((members.len() as u16).to_be_bytes());
            for (k, v) in members {
                let k = utf(&mut pool, &mut n, k);
                let (kind, v) = match *v {
                    "true" | "false" => {
                        pool.push(3);
                        pool.extend(((*v == "true") as u32).to_be_bytes());
                        n += 1;
                        (b'Z', n)
                    }
                    v => (b's', utf(&mut pool, &mut n, v)),
                };
                body.extend(k.to_be_bytes());
                body.push(kind);
                body.extend(v.to_be_bytes());
            }
            attrs = vec![0, 1];
            attrs.extend(attr.to_be_bytes());
            attrs.extend((body.len() as u32).to_be_bytes());
            attrs.extend(body);
        }
        let mut out = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52];
        out.extend((n + 1).to_be_bytes());
        out.extend(pool);
        out.extend([0, 0x21]);
        out.extend(this.to_be_bytes());
        out.extend([0, 0, 0, 0, 0, 0, 0, 0]); // super, interfaces, fields, methods
        out.extend(attrs);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_references_and_strings() {
        let b = testing::class(
            "com/a/Main",
            &["com/b/Api", "java/lang/Object", "net/fabricmc/loader/api/FabricLoader"],
            &["jei", "create:andesite_alloy"],
            &["isModLoaded", "(Lcom/c/Thing;I)Lcom/b/Api;", "com.d.Late", "Ljava/util/List<Lcom/e/Generic;>;"],
            None,
        );
        let c = parse(&b).unwrap();
        assert_eq!(c.name, "com/a/Main");
        assert_eq!(c.refs, ["com/b/Api", "com/c/Thing", "com/d/Late", "com/e/Generic"]);
        assert_eq!(c.strings, ["create:andesite_alloy", "jei"]);
        assert!(c.checks_mods && !c.mixin && c.forge.mods.is_empty() && c.forge.provides.is_empty());
    }

    #[test]
    fn reads_the_old_forge_mod_annotation() {
        let deps = "required-after:baubles@[1.5,);after:jei;required-client:x;required-server-after:y;after:*";
        let b = testing::class("com/a/Old", &[], &[], &[], Some(&[("modid", "oldmod"), ("dependencies", deps), ("acceptedMinecraftVersions", "[1.12]")]));
        for forge in [parse(&b).unwrap().forge, old_forge(&b).unwrap()] {
            let m = &forge.mods[0];
            assert_eq!((m.id.as_str(), m.minecraft.as_deref()), ("oldmod", Some("[1.12]")));
            let deps = forge_dependencies(m.dependencies.as_deref().unwrap());
            let deps: Vec<(&str, &str, bool)> = deps.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), *c)).collect();
            assert_eq!(deps, [("baubles", "[1.5,)", true), ("jei", "*", false), ("x", "*", true)]);
        }
    }

    #[test]
    fn supertypes_and_mods_declared_in_code() {
        // The testing class has no superclass; `this` is the first class entry.
        let b = testing::class("com/a/Core", &["net/minecraftforge/fml/common/DummyModContainer"], &["mymod", "A Mod", "1.0", "x"], &[], None);
        assert_eq!(old_forge(&b).unwrap().provides, ["mymod"]);
        assert_eq!(supertypes(&b).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn broken_classes_are_ignored() {
        assert!(parse(b"nope").is_none());
        assert!(parse(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52, 0, 9, 1]).is_none());
    }
}
