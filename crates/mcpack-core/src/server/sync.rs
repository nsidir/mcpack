//! What has to be copied where so that a pack and its server are the same again.
//!
//! Mods go one way: the pack decides. Settings can change on both sides, so both are compared with what they were
//! after the last sync: what changed on one side is taken over by the other, and only what changed on both
//! needs a person.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Path in the game's folder → SHA-1.
pub type Files = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Both,
    /// Only to the server.
    Push,
    /// Only from the server.
    Pull,
}

/// Who is right when a file changed on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Prefer {
    Pack,
    Server,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Plan {
    /// To the server.
    pub push: Vec<String>,
    /// From the server.
    pub pull: Vec<String>,
    pub delete_there: Vec<String>,
    pub delete_here: Vec<String>,
    /// Changed on both sides since the last sync.
    pub conflicts: Vec<String>,
    /// Changed on the side that is not asked this time.
    pub waiting: Vec<String>,
    /// Mods on the server that did not come from here.
    pub extra_mods: Vec<String>,
    pub same: usize,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        [&self.push, &self.pull, &self.delete_there, &self.delete_here].iter().all(|l| l.is_empty())
    }
}

pub fn is_mod(path: &str) -> bool {
    path.starts_with("mods/")
}

/// `base`: what both sides had after the last sync.
pub fn plan(here: &Files, there: &Files, base: &Files, direction: Direction, prefer: Option<Prefer>) -> Plan {
    let mut p = Plan::default();
    let all: BTreeSet<&String> = here.keys().chain(there.keys()).chain(base.keys()).collect();
    for f in all {
        let (l, r, b) = (here.get(f), there.get(f), base.get(f));
        if l == r {
            p.same += l.is_some() as usize;
            continue;
        }
        if is_mod(f) {
            match (l, r) {
                _ if direction == Direction::Pull => p.waiting.push(f.clone()),
                (Some(_), _) => p.push.push(f.clone()),
                (None, Some(_)) if b.is_some() => p.delete_there.push(f.clone()),
                _ => p.extra_mods.push(f.clone()),
            }
            continue;
        }
        let (mut from_here, mut from_there) = (l != b, r != b);
        if from_here && from_there {
            match prefer {
                Some(Prefer::Pack) => from_there = false,
                Some(Prefer::Server) => from_here = false,
                None => {
                    p.conflicts.push(f.clone());
                    continue;
                }
            }
        }
        let to = match () {
            _ if from_here && direction == Direction::Pull || from_there && direction == Direction::Push => &mut p.waiting,
            _ if from_here && l.is_some() => &mut p.push,
            _ if from_here => &mut p.delete_there,
            _ if r.is_some() => &mut p.pull,
            _ => &mut p.delete_here,
        };
        to.push(f.clone());
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(s: &str) -> Files {
        s.split_whitespace().filter_map(|w| w.split_once('=')).map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    fn show(p: &Plan) -> String {
        let list = |n: &str, v: &Vec<String>| if v.is_empty() { String::new() } else { format!("{n}:{} ", v.join(",")) };
        [("push", &p.push), ("pull", &p.pull), ("del-there", &p.delete_there), ("del-here", &p.delete_here), ("conflict", &p.conflicts), ("wait", &p.waiting), ("extra", &p.extra_mods)]
            .iter()
            .map(|(n, v)| list(n, v))
            .collect::<String>()
            .trim()
            .to_string()
    }

    #[test]
    fn settings_go_both_ways() {
        let base = files("config/a=1 config/b=1 config/c=1 config/d=1 config/e=1 config/f=1");
        // a: changed here; b: there; c: on both; d: deleted here; e: deleted there; f: the same change on both.
        let here = files("config/a=2 config/b=1 config/c=2 config/e=1 config/f=5 config/new-here=1");
        let there = files("config/a=1 config/b=2 config/c=3 config/d=1 config/f=5 config/new-there=1");
        let go = |d, p| show(&plan(&here, &there, &base, d, p));
        assert_eq!(go(Direction::Both, None), "push:config/a,config/new-here pull:config/b,config/new-there del-there:config/d del-here:config/e conflict:config/c");
        assert_eq!(go(Direction::Push, None), "push:config/a,config/new-here del-there:config/d conflict:config/c wait:config/b,config/e,config/new-there");
        assert_eq!(go(Direction::Pull, None), "pull:config/b,config/new-there del-here:config/e conflict:config/c wait:config/a,config/d,config/new-here");
        assert!(go(Direction::Both, Some(Prefer::Pack)).contains("push:config/a,config/c") && go(Direction::Both, Some(Prefer::Server)).contains("pull:config/b,config/c"));
    }

    #[test]
    fn mods_only_go_to_the_server() {
        let (here, there) = (files("mods/a-2=2 mods/b=1"), files("mods/a-1=1 mods/b=9 mods/chunky=1"));
        let base = files("mods/a-1=1 mods/b=1");
        assert_eq!(show(&plan(&here, &there, &base, Direction::Both, None)), "push:mods/a-2,mods/b del-there:mods/a-1 extra:mods/chunky");
        // Somebody put this one there: it is none of ours to delete, whatever its name is.
        assert_eq!(show(&plan(&files(""), &there, &files(""), Direction::Push, None)), "extra:mods/a-1,mods/b,mods/chunky");
        assert!(show(&plan(&here, &there, &base, Direction::Pull, None)).starts_with("wait:"));
    }

    #[test]
    fn the_first_time() {
        // Nothing is known: a file that is different on both sides could be right on either.
        assert_eq!(show(&plan(&files("config/a=1 config/b=1"), &files("config/a=2 config/c=1"), &files(""), Direction::Both, None)), "push:config/b pull:config/c conflict:config/a");
        assert!(plan(&files("config/a=1"), &files("config/a=1"), &files(""), Direction::Both, None).is_empty());
    }
}
