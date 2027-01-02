//! Reading NBT, the format of Minecraft's saves, and the region files that hold a world's chunks.
//!
//! A world has millions of tags, so nothing is copied: a [`Tag`] points into the unpacked bytes.

use std::borrow::Cow;
use std::io::Read;
use std::path::Path;

use crate::error::{Error, IoContext, Result};

/// The game itself stops here, too.
const MAX_DEPTH: usize = 512;
/// A chunk is some hundred kilobytes, a `level.dat` of a big modpack a few megabytes.
const MAX_UNPACKED: u64 = 256 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Tag<'a> {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Bytes(&'a [u8]),
    /// Text in Java's own kind of UTF-8.
    Str(&'a [u8]),
    List(Vec<Tag<'a>>),
    Compound(Vec<(&'a [u8], Tag<'a>)>),
    /// Four bytes each.
    Ints(&'a [u8]),
    /// Eight bytes each.
    Longs(&'a [u8]),
}

impl<'a> Tag<'a> {
    pub fn get(&self, name: &str) -> Option<&Tag<'a>> {
        match self {
            Tag::Compound(c) => c.iter().find(|(k, _)| *k == name.as_bytes()).map(|(_, v)| v),
            _ => None,
        }
    }

    /// `a/b/c`, one compound in the other.
    pub fn at(&self, path: &str) -> Option<&Tag<'a>> {
        path.split('/').try_fold(self, |t, name| t.get(name))
    }

    pub fn text(&self) -> Option<Cow<'a, str>> {
        match self {
            Tag::Str(b) => Some(text(b)),
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i64> {
        Some(match self {
            Tag::Byte(v) => *v as i64,
            Tag::Short(v) => *v as i64,
            Tag::Int(v) => *v as i64,
            Tag::Long(v) => *v,
            _ => return None,
        })
    }

    pub fn items(&self) -> &[Tag<'a>] {
        match self {
            Tag::List(v) => v,
            _ => &[],
        }
    }

    pub fn entries(&self) -> &[(&'a [u8], Tag<'a>)] {
        match self {
            Tag::Compound(v) => v,
            _ => &[],
        }
    }
}

/// Java writes characters beyond U+FFFF as two halves of three bytes each, and zero as two bytes.
pub fn text(b: &[u8]) -> Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(b) {
        return Cow::Borrowed(s);
    }
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut i = 0;
    let next = |i: usize| b.get(i).map_or(0, |x| (x & 0x3F) as u16);
    while i < b.len() {
        let c = b[i] as u16;
        let (unit, n) = match b[i] {
            0..=0x7F => (c, 1),
            0xC0..=0xDF => ((c & 0x1F) << 6 | next(i + 1), 2),
            0xE0..=0xEF => ((c & 0x0F) << 12 | next(i + 1) << 6 | next(i + 2), 3),
            _ => (0xFFFD, 1),
        };
        units.push(unit);
        i += n;
    }
    Cow::Owned(String::from_utf16_lossy(&units))
}

struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, rest) = self.b.split_at_checked(n)?;
        self.b = rest;
        Some(a)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn len(&mut self) -> Option<usize> {
        usize::try_from(i32::from_be_bytes(self.array()?)).ok()
    }
    fn str(&mut self) -> Option<&'a [u8]> {
        let n = u16::from_be_bytes(self.array()?) as usize;
        self.take(n)
    }

    fn tag(&mut self, id: u8, depth: usize) -> Option<Tag<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match id {
            1 => Tag::Byte(self.array::<1>()?[0] as i8),
            2 => Tag::Short(i16::from_be_bytes(self.array()?)),
            3 => Tag::Int(i32::from_be_bytes(self.array()?)),
            4 => Tag::Long(i64::from_be_bytes(self.array()?)),
            5 => Tag::Float(f32::from_be_bytes(self.array()?)),
            6 => Tag::Double(f64::from_be_bytes(self.array()?)),
            7 => {
                let n = self.len()?;
                Tag::Bytes(self.take(n)?)
            }
            8 => Tag::Str(self.str()?),
            9 => {
                let id = self.array::<1>()?[0];
                // Old versions write -1 for nothing.
                let n = i32::from_be_bytes(self.array()?).max(0) as usize;
                if id == 0 {
                    return Some(Tag::List(vec![]));
                }
                // Not what the file claims: it could be damaged.
                let mut v = Vec::with_capacity(n.min(self.b.len()).min(4096));
                for _ in 0..n {
                    v.push(self.tag(id, depth + 1)?);
                }
                Tag::List(v)
            }
            10 => {
                let mut v = Vec::new();
                loop {
                    let id = self.array::<1>()?[0];
                    if id == 0 {
                        break Tag::Compound(v);
                    }
                    let name = self.str()?;
                    v.push((name, self.tag(id, depth + 1)?));
                }
            }
            11 => {
                let n = self.len()?.checked_mul(4)?;
                Tag::Ints(self.take(n)?)
            }
            12 => {
                let n = self.len()?.checked_mul(8)?;
                Tag::Longs(self.take(n)?)
            }
            _ => return None,
        })
    }
}

/// The root compound of unpacked NBT.
pub fn parse(bytes: &[u8]) -> Option<Tag<'_>> {
    let mut r = Reader { b: bytes };
    let id = r.array::<1>()?[0];
    if id != 10 {
        return None;
    }
    r.str()?;
    r.tag(10, 0)
}

fn unpack(r: impl Read, out: &mut Vec<u8>) -> std::io::Result<()> {
    out.clear();
    r.take(MAX_UNPACKED).read_to_end(out).map(|_| ())
}

/// The bytes of a `.dat` file, unpacked. Parse them with [`parse`].
pub fn read_dat(path: &Path) -> Result<Vec<u8>> {
    let raw = std::fs::read(path).ctx(path)?;
    let mut out = Vec::new();
    match raw.get(..2) {
        Some([0x1F, 0x8B]) => unpack(flate2::read::GzDecoder::new(&raw[..]), &mut out).ctx(path)?,
        Some([0x78, _]) => unpack(flate2::read::ZlibDecoder::new(&raw[..]), &mut out).ctx(path)?,
        _ => out = raw,
    }
    if out.first() != Some(&10) {
        return Err(Error::Invalid(format!("{} is not a save file of the game", path.display())));
    }
    Ok(out)
}

const SECTOR: usize = 4096;

/// Call `f` with every chunk of a region file. Returns how many there were and how many of them could not be read.
pub fn each_chunk(path: &Path, mut f: impl FnMut(&Tag)) -> Result<(usize, usize)> {
    let file = std::fs::read(path).ctx(path)?;
    let (mut all, mut bad) = (0, 0);
    let mut out = Vec::new();
    for entry in file.get(..SECTOR).unwrap_or_default().chunks_exact(4) {
        let at = u32::from_be_bytes([0, entry[0], entry[1], entry[2]]) as usize * SECTOR;
        if at == 0 {
            continue;
        }
        all += 1;
        let found = (|| {
            let head = file.get(at..at + 5)?;
            let n = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            // Too big for the region file: in a file of its own.
            let outside = head[4] & 0x80 != 0;
            let data = match outside {
                true => &[][..],
                false => file.get(at + 5..(at + 4).checked_add(n)?)?,
            };
            if outside {
                return None;
            }
            match head[4] {
                1 => unpack(flate2::read::GzDecoder::new(data), &mut out).ok()?,
                2 => unpack(flate2::read::ZlibDecoder::new(data), &mut out).ok()?,
                3 => unpack(data, &mut out).ok()?,
                _ => return None,
            }
            f(&parse(&out)?);
            Some(())
        })();
        bad += found.is_none() as usize;
    }
    Ok((all, bad))
}

#[cfg(test)]
pub(crate) mod testing {
    //! Just enough to write test worlds.
    use std::io::Write;

    pub enum Out {
        Byte(i8),
        Short(i16),
        Int(i32),
        Long(i64),
        Str(String),
        Bytes(Vec<u8>),
        Longs(Vec<i64>),
        List(Vec<Out>),
        Map(Vec<(&'static str, Out)>),
    }

    pub fn s(v: &str) -> Out {
        Out::Str(v.into())
    }

    impl Out {
        fn id(&self) -> u8 {
            match self {
                Out::Byte(_) => 1,
                Out::Short(_) => 2,
                Out::Int(_) => 3,
                Out::Long(_) => 4,
                Out::Bytes(_) => 7,
                Out::Str(_) => 8,
                Out::List(_) => 9,
                Out::Map(_) => 10,
                Out::Longs(_) => 12,
            }
        }
        fn write(&self, o: &mut Vec<u8>) {
            let str = |o: &mut Vec<u8>, s: &str| {
                o.extend((s.len() as u16).to_be_bytes());
                o.extend(s.as_bytes());
            };
            match self {
                Out::Byte(v) => o.push(*v as u8),
                Out::Short(v) => o.extend(v.to_be_bytes()),
                Out::Int(v) => o.extend(v.to_be_bytes()),
                Out::Long(v) => o.extend(v.to_be_bytes()),
                Out::Str(v) => str(o, v),
                Out::Bytes(v) => {
                    o.extend((v.len() as i32).to_be_bytes());
                    o.extend(v);
                }
                Out::Longs(v) => {
                    o.extend((v.len() as i32).to_be_bytes());
                    v.iter().for_each(|x| o.extend(x.to_be_bytes()));
                }
                Out::List(v) => {
                    o.push(v.first().map_or(0, Out::id));
                    o.extend((v.len() as i32).to_be_bytes());
                    v.iter().for_each(|x| x.write(o));
                }
                Out::Map(v) => {
                    for (k, x) in v {
                        o.push(x.id());
                        str(o, k);
                        x.write(o);
                    }
                    o.push(0);
                }
            }
        }
        pub fn bytes(&self) -> Vec<u8> {
            let mut o = vec![10, 0, 0];
            self.write(&mut o);
            o
        }
        pub fn gz(&self) -> Vec<u8> {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(&self.bytes()).unwrap();
            e.finish().unwrap()
        }
    }

    /// A region file with these chunks.
    pub fn region(chunks: &[Out]) -> Vec<u8> {
        let mut head = vec![0u8; 8192];
        let mut body = Vec::new();
        for (i, c) in chunks.iter().enumerate() {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(&c.bytes()).unwrap();
            let data = e.finish().unwrap();
            let sector = 2 + body.len() / 4096;
            let mut one = ((data.len() + 1) as u32).to_be_bytes().to_vec();
            one.push(2);
            one.extend(data);
            one.resize(one.len().next_multiple_of(4096), 0);
            head[i * 4..i * 4 + 3].copy_from_slice(&(sector as u32).to_be_bytes()[1..]);
            head[i * 4 + 3] = (one.len() / 4096) as u8;
            body.extend(one);
        }
        head.extend(body);
        head
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn reads_what_the_launcher_writes() {
        let d = tempfile::tempdir().unwrap();
        let w = crate::world::NewWorld { level_id: "a".into(), name: "Welt 🌍 ä".into(), seed: Some(-5), game_mode: "creative".into(), flat: false, cheats: true };
        let dir = crate::world::create(d.path(), &w).unwrap();
        let b = read_dat(&dir.join("level.dat")).unwrap();
        let t = parse(&b).unwrap();
        assert_eq!(t.at("Data/LevelName").unwrap().text().unwrap(), "Welt 🌍 ä");
        assert_eq!(t.at("Data/RandomSeed").unwrap().int(), Some(-5));
        assert_eq!(t.at("Data/nope/x"), None);
    }

    #[test]
    fn damaged_files_do_no_harm() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("r.0.0.mca");
        let mut b = region(&[Out::Map(vec![("a", Out::Int(1))]), Out::Map(vec![("a", Out::List(vec![Out::Long(2)]))])]);
        std::fs::write(&p, &b).unwrap();
        let mut seen = Vec::new();
        assert_eq!(each_chunk(&p, |c| seen.push(format!("{c:?}"))).unwrap(), (2, 0));
        assert_eq!(seen.len(), 2);
        // The second chunk is cut off, and a third one claims to be far outside of the file.
        b.truncate(8192 + 4096 + 10);
        b[9] = 0xFF;
        b[11] = 1;
        std::fs::write(&p, &b).unwrap();
        assert_eq!(each_chunk(&p, |_| ()).unwrap(), (3, 2));
        std::fs::write(&p, b"").unwrap();
        assert_eq!(each_chunk(&p, |_| ()).unwrap(), (0, 0));
        // A list that claims two billion entries, and endless nesting.
        assert!(parse(&[10, 0, 0, 9, 0, 1, b'a', 10, 0x7F, 0xFF, 0xFF, 0xFF]).is_none());
        let mut deep = vec![10, 0, 0];
        deep.extend([9, 0, 1, b'a'].iter().chain(std::iter::repeat_n(&[9u8, 0, 0, 0, 1], 100_000).flatten()));
        assert!(parse(&deep).is_none());
    }
}
