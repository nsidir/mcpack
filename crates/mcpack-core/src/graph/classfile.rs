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
    /// `@Mod(modid = …, name = …, version = …, dependencies = …)` of old Forge (or just the id).
    pub forge_mod: Option<ForgeMod>,
}

#[derive(Debug, Default, Clone)]
pub struct ForgeMod {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub dependencies: Option<String>,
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

pub fn parse(bytes: &[u8]) -> Option<ClassInfo> {
    let mut r = Reader { b: bytes, i: 0 };
    if r.u4()? != 0xCAFE_BABE {
        return None;
    }
    r.take(4)?;
    let count = r.u2()?;
    let mut utf: Vec<Option<&[u8]>> = vec![None; count.max(1)];
    let mut classes: Vec<usize> = vec![0; count.max(1)];
    let mut strings: Vec<usize> = Vec::new();
    let mut i = 1;
    while i < count {
        match r.u1()? {
            1 => {
                let n = r.u2()?;
                utf[i] = Some(r.take(n)?);
            }
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => {
                r.take(4)?;
            }
            5 | 6 => {
                r.take(8)?;
                i += 1;
            }
            7 => classes[i] = r.u2()?,
            8 => strings.push(r.u2()?),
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
    let text = |i: usize| utf.get(i).copied().flatten().map(String::from_utf8_lossy);
    r.take(2)?; // access flags
    let this = r.u2()?;
    let mut info = ClassInfo { name: text(*classes.get(this)?)?.into_owned(), ..Default::default() };

    let mut is_loader_api = false;
    let (mut asks, mut asks_loaded) = (false, false);
    let mut annotated_mod = false;
    for c in classes.iter().filter(|c| **c != 0) {
        let Some(n) = text(*c) else { continue };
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
    for u in utf.iter().flatten() {
        match *u {
            b"isModLoaded" => asks = true,
            b"isLoaded" | b"getModFileById" | b"getModContainerById" | b"getModContainer" | b"getIndexedModList" => asks_loaded = true,
            b"Lorg/spongepowered/asm/mixin/Mixin;" => info.mixin = true,
            b"Lnet/minecraftforge/fml/common/Mod;" | b"Lcpw/mods/fml/common/Mod;" => annotated_mod = true,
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
    for s in strings {
        if let Some(t) = text(s) {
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
    if annotated_mod {
        info.forge_mod = forge_mod(&mut r, &utf);
    }
    Some(info)
}

/// Read `@Mod` from the class attributes; the reader stands right after `this_class`.
fn forge_mod(r: &mut Reader, utf: &[Option<&[u8]>]) -> Option<ForgeMod> {
    let text = |i: usize| utf.get(i).copied().flatten().map(|b| String::from_utf8_lossy(b).into_owned());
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
    for _ in 0..r.u2()? {
        let name = text(r.u2()?);
        let n = r.u4()?;
        let body = r.take(n)?;
        if name.as_deref() != Some("RuntimeVisibleAnnotations") {
            continue;
        }
        let mut a = Reader { b: body, i: 0 };
        for _ in 0..a.u2()? {
            let ty = text(a.u2()?)?;
            let is_mod = ty.ends_with("/fml/common/Mod;");
            let mut m = ForgeMod::default();
            for _ in 0..a.u2()? {
                let key = text(a.u2()?)?;
                let v = element(&mut a, utf)?;
                match key.as_str() {
                    "modid" | "value" => m.id = v.unwrap_or_default(),
                    "name" => m.name = v,
                    "version" => m.version = v,
                    "dependencies" => m.dependencies = v,
                    _ => {}
                }
            }
            if is_mod && !m.id.is_empty() {
                return Some(m);
            }
        }
    }
    None
}

/// Skip one annotation value; strings are returned.
fn element(a: &mut Reader, utf: &[Option<&[u8]>]) -> Option<Option<String>> {
    match a.u1()? {
        b's' => {
            let i = a.u2()?;
            Some(utf.get(i).copied().flatten().map(|b| String::from_utf8_lossy(b).into_owned()))
        }
        b'e' => {
            a.take(4)?;
            Some(None)
        }
        b'@' => {
            a.u2()?;
            for _ in 0..a.u2()? {
                a.u2()?;
                element(a, utf)?;
            }
            Some(None)
        }
        b'[' => {
            for _ in 0..a.u2()? {
                element(a, utf)?;
            }
            Some(None)
        }
        _ => {
            a.take(2)?;
            Some(None)
        }
    }
}

/// Old Forge's dependency string: `required-after:foo@[1.0,);after:bar` → (id, range, required).
pub fn forge_dependencies(s: &str) -> Vec<(String, String, bool)> {
    s.split(';')
        .filter_map(|part| {
            let (how, what) = part.trim().split_once(':')?;
            let (id, range) = what.split_once('@').unwrap_or((what, "*"));
            let id = id.trim();
            if id.is_empty() || id == "*" {
                return None;
            }
            Some((id.to_string(), range.trim().to_string(), how.starts_with("required")))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod testing {
    /// A minimal class file: `name` refers to `classes`, holds `strings`, and mentions `utf8` entries.
    /// `forge` adds an `@Mod` annotation with these string members.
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
                let v = utf(&mut pool, &mut n, v);
                body.extend(k.to_be_bytes());
                body.push(b's');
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
        assert!(c.checks_mods && !c.mixin && c.forge_mod.is_none());
    }

    #[test]
    fn reads_the_old_forge_mod_annotation() {
        let b = testing::class("com/a/Old", &[], &[], &[], Some(&[("modid", "oldmod"), ("dependencies", "required-after:baubles@[1.5,);after:jei")]));
        let m = parse(&b).unwrap().forge_mod.unwrap();
        assert_eq!(m.id, "oldmod");
        assert_eq!(
            forge_dependencies(m.dependencies.as_deref().unwrap()),
            [("baubles".to_string(), "[1.5,)".to_string(), true), ("jei".to_string(), "*".to_string(), false)]
        );
    }

    #[test]
    fn broken_classes_are_ignored() {
        assert!(parse(b"nope").is_none());
        assert!(parse(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52, 0, 9, 1]).is_none());
    }
}
