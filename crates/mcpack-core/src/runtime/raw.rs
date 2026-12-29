//! The recording as the agent writes it (`Recorder.java`).

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Recording {
    pub java: String,
    pub cores: usize,
    pub started_ms: u64,
    pub saved_ms: u64,
    pub closed: bool,
    pub memory: Memory,
    pub marks: Vec<Mark>,
    pub points: Vec<Point>,
    pub phases: Vec<Phase>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Memory {
    pub heap_used: i64,
    pub heap_max: i64,
    pub non_heap: i64,
    pub direct: i64,
    pub gc_count: u64,
    pub gc_ms: u64,
    pub classes: u64,
    pub threads: u64,
    pub uptime_ms: u64,
    pub collectors: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Mark {
    pub t: u64,
    pub phase: String,
    pub place: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Point {
    pub t: u64,
    pub heap: i64,
    pub floor: i64,
    pub gc: u64,
    pub gc_ms: u64,
    /// Thread id → CPU ms since the previous point.
    pub cpu: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Phase {
    pub name: String,
    pub ms: u64,
    pub ticks: u64,
    pub cpu_time: bool,
    /// CPU of the whole process, the JVM's own threads included.
    pub process_us: u64,
    pub threads: Vec<Thread>,
    /// thread id, CPU µs, allocated KB, samples, frames (innermost first)
    pub stacks: Vec<(u64, u64, u64, u64, Vec<usize>)>,
    /// class, method, source, module: indices into `strings` (-1 = unknown)
    pub frames: Vec<(i64, i64, i64, i64)>,
    pub strings: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Thread {
    pub id: u64,
    pub name: String,
    pub cpu_us: u64,
    pub alloc_kb: u64,
    pub samples: u64,
    pub busy: u64,
    pub waits: BTreeMap<String, u64>,
}

pub struct Frame<'a> {
    pub class: &'a str,
    pub method: &'a str,
    pub source: Option<&'a str>,
    pub module: Option<&'a str>,
}

impl Phase {
    pub fn frame(&self, i: usize) -> Option<Frame<'_>> {
        let f = self.frames.get(i)?;
        let s = |k: i64| usize::try_from(k).ok().and_then(|k| self.strings.get(k)).map(String::as_str);
        Some(Frame { class: s(f.0)?, method: s(f.1)?, source: s(f.2), module: s(f.3) })
    }
}
