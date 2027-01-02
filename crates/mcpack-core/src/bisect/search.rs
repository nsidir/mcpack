//! Which of many changes breaks the game? Asks for one set of changes after the other to be tried.
//!
//! The changes are put in a row, each after those it needs. Somewhere in the row is the first one with which
//! the game breaks; halving finds it in about log2(n) tries. When it does not break the game alone, it takes
//! others as well: those are looked for among the changes before it, in the same way.
//!
//! Nothing is remembered here: the next step follows from the answers so far. So a search can be stopped and
//! go on later, and tested without a game.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub type Set = BTreeSet<usize>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It works.
    Good,
    /// The problem is there.
    Bad,
    /// Something else is wrong with this selection, so it tells nothing.
    Skip,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Try(Set),
    Done(Found),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Found {
    /// Together, these break the game; each of them is needed for that.
    Culprits {
        units: Vec<usize>,
        /// Without them, everything else was seen to work.
        confirmed: bool,
    },
    /// One of these; what lies between could not be tried, because it breaks in other ways.
    OneOf { units: Vec<usize> },
    /// All changes together work.
    NotReproduced,
    /// It is broken without any of the changes.
    BrokenBefore,
}

/// Ends the search when an answer is not known yet.
struct Need(Set);

pub struct Search<'a> {
    pub n: usize,
    /// For every change, those that it does not work without.
    pub needs: &'a [Vec<usize>],
    pub answers: &'a BTreeMap<Vec<usize>, Outcome>,
}

impl Search<'_> {
    pub fn next(&self) -> Step {
        match self.run() {
            Ok(f) => Step::Done(f),
            Err(Need(s)) => Step::Try(s),
        }
    }

    /// How many more tries it takes at least, roughly.
    pub fn about(&self) -> usize {
        let per = (usize::BITS - self.n.saturating_sub(1).leading_zeros()) as usize;
        (per + 4).saturating_sub(self.answers.len()).max(1)
    }

    /// With everything that these need.
    pub fn closed(&self, units: impl IntoIterator<Item = usize>) -> Set {
        let mut out = Set::new();
        let mut todo: Vec<usize> = units.into_iter().collect();
        while let Some(u) = todo.pop() {
            if out.insert(u) {
                todo.extend(self.needs.get(u).into_iter().flatten().copied().filter(|d| *d < self.n));
            }
        }
        out
    }

    /// Every change after those it needs.
    fn row(&self) -> Vec<usize> {
        fn visit(s: &Search, u: usize, seen: &mut Set, out: &mut Vec<usize>) {
            if seen.insert(u) {
                s.needs.get(u).into_iter().flatten().filter(|d| **d < s.n).for_each(|d| visit(s, *d, seen, out));
                out.push(u);
            }
        }
        let (mut seen, mut out) = (Set::new(), Vec::new());
        (0..self.n).for_each(|u| visit(self, u, &mut seen, &mut out));
        out
    }

    fn ask(&self, s: Set) -> Result<Outcome, Need> {
        let key: Vec<usize> = s.iter().copied().collect();
        self.answers.get(&key).copied().ok_or(Need(s))
    }

    fn run(&self) -> Result<Found, Need> {
        let all: Set = (0..self.n).collect();
        if self.ask(all.clone())? != Outcome::Bad {
            return Ok(Found::NotReproduced);
        }
        if self.ask(Set::new())? != Outcome::Good {
            return Ok(Found::BrokenBefore);
        }
        let mut pool = self.row();
        let mut found: Vec<usize> = Vec::new();
        loop {
            let with = |k: usize| self.closed(found.iter().copied().chain(pool[..k].iter().copied()));
            let (mut lo, mut hi) = (0, pool.len());
            while hi - lo > 1 {
                // From the middle outwards, past those that tell nothing.
                let mut between: Vec<usize> = (lo + 1..hi).collect();
                between.sort_by_key(|k| (2 * k).abs_diff(lo + hi));
                let mut answer = None;
                for k in between {
                    match self.ask(with(k))? {
                        Outcome::Skip => continue,
                        o => answer = Some((k, o)),
                    }
                    break;
                }
                match answer {
                    Some((k, Outcome::Bad)) => hi = k,
                    Some((k, _)) => lo = k,
                    None => {
                        let units = pool[lo..hi].to_vec();
                        return Ok(Found::OneOf { units: found.into_iter().chain(units).collect() });
                    }
                }
            }
            let culprit = pool[hi - 1];
            found.push(culprit);
            let alone = self.closed(found.iter().copied());
            pool.truncate(hi - 1);
            pool.retain(|u| !alone.contains(u));
            if pool.is_empty() || self.ask(alone)? == Outcome::Bad {
                break;
            }
        }
        // Without one of them, and what needs it, everything else should work.
        let last = found[0];
        let rest: Set = all.iter().copied().filter(|u| !self.closed([*u]).contains(&last)).collect();
        let confirmed = self.ask(rest)? == Outcome::Good;
        found.sort();
        Ok(Found::Culprits { units: found, confirmed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the search against a game that breaks by `rule`. Returns what was found and how many tries it took.
    fn play(n: usize, needs: &[Vec<usize>], rule: impl Fn(&Set) -> Outcome) -> (Found, usize) {
        let mut answers = BTreeMap::new();
        loop {
            match (Search { n, needs, answers: &answers }).next() {
                Step::Done(f) => return (f, answers.len()),
                Step::Try(s) => {
                    for u in &s {
                        assert!(needs.get(*u).into_iter().flatten().all(|d| s.contains(d)), "{s:?} lacks what {u} needs");
                    }
                    let o = rule(&s);
                    assert!(answers.insert(s.into_iter().collect::<Vec<_>>(), o).is_none(), "asked twice");
                    assert!(answers.len() < 200);
                }
            }
        }
    }

    fn bad(b: bool) -> Outcome {
        if b { Outcome::Bad } else { Outcome::Good }
    }

    #[test]
    fn one_culprit() {
        for n in [1, 2, 3, 75, 200] {
            for c in [0, n / 2, n - 1] {
                let (f, tries) = play(n, &[], |s| bad(s.contains(&c)));
                assert_eq!(f, Found::Culprits { units: vec![c], confirmed: true });
                assert!(tries <= 12, "{tries} tries for {n}");
            }
        }
    }

    #[test]
    fn two_that_do_not_get_along() {
        let (f, tries) = play(75, &[], |s| bad(s.contains(&5) && s.contains(&60)));
        assert_eq!(f, Found::Culprits { units: vec![5, 60], confirmed: true });
        assert!(tries <= 20, "{tries}");
        let (f, _) = play(30, &[], |s| bad([3, 9, 20].iter().all(|u| s.contains(u))));
        assert_eq!(f, Found::Culprits { units: vec![3, 9, 20], confirmed: true });
    }

    #[test]
    fn mods_travel_with_what_they_need() {
        // 0 needs 9, 9 needs 8; 1 and 2 need each other.
        let mut needs = vec![vec![]; 10];
        needs[0] = vec![9];
        needs[9] = vec![8];
        needs[1] = vec![2];
        needs[2] = vec![1];
        for c in 0..10 {
            let (f, _) = play(10, &needs, |s| bad(s.contains(&c)));
            match f {
                // They only ever come together, so either name is right.
                Found::Culprits { units, .. } if c == 1 || c == 2 => assert!(units == [1] || units == [2], "{units:?}"),
                f => assert_eq!(f, Found::Culprits { units: vec![c], confirmed: true }),
            }
        }
    }

    #[test]
    fn other_problems_on_the_way() {
        // 7 breaks the game; without 4, anything from 5 on fails in another way, which nobody declared.
        let (f, _) = play(16, &[], |s| match () {
            _ if s.iter().any(|u| *u == 5) && !s.contains(&4) => Outcome::Skip,
            _ => bad(s.contains(&7)),
        });
        assert_eq!(f, Found::Culprits { units: vec![7], confirmed: true });
        // Nothing but everything tells something: then at least it is said between which ones it is.
        let (f, _) = play(4, &[], |s| match s.len() {
            0 => Outcome::Good,
            4 => Outcome::Bad,
            _ => Outcome::Skip,
        });
        assert_eq!(f, Found::OneOf { units: vec![0, 1, 2, 3] });
    }

    #[test]
    fn nothing_to_find() {
        assert_eq!(play(5, &[], |_| Outcome::Good), (Found::NotReproduced, 1));
        assert_eq!(play(5, &[], |_| Outcome::Bad), (Found::BrokenBefore, 2));
        // Two that break it on their own: one is found, and it is said that this was not all.
        let (f, _) = play(8, &[], |s| bad(s.contains(&2) || s.contains(&6)));
        assert_eq!(f, Found::Culprits { units: vec![2], confirmed: false });
    }
}
