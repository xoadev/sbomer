//! Whether somebody gets an older version than before, which can undo a fix. The list of versions of a package does not
//! say it: several can become one, and another can appear between them. So both lockfiles are walked at once, from the
//! packages of the repository and from what is in both, and what each one gets for a name is compared with what it got.

use cargo_lock::Version;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// A package of a lockfile, or one of the repository, which has no version. There is one for each set of its peers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copy {
    pub name: String,
    pub version: Option<Version>,
}

/// Who asks for what, by the key of each copy.
#[derive(Default, Debug)]
pub struct Graph {
    pub copies: BTreeMap<String, Copy>,
    /// What each one gets, with the name that it asks by, which can be another than the package's.
    pub gets: BTreeMap<String, Vec<(String, String)>>,
}

/// A package that goes back.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Back {
    pub name: String,
    pub from: Version,
    pub to: Version,
    /// Who gets it. None when nobody that was there does, and only the list of versions tells it.
    pub who: Option<String>,
    pub weight: Weight,
}

/// What a step back does to the lockfile, when the version that is lost is at least a week old. Any other stops it: it can
/// be a fix that somebody has just asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weight {
    /// A line that goes away, and not a fix.
    Passes,
    /// Nothing comes in that was not there.
    IsSaid,
    Stops,
}

/// Two copies that somebody gets for the same name, before and after.
type Pair<'graph> = (&'graph str, &'graph str);

pub fn steps_back(before: &Graph, after: &Graph) -> BTreeSet<Back> {
    let (versions, versions_now) = (before.versions(), after.versions());
    let mut back = BTreeSet::new();
    // A copy that is still there is compared whoever asks for it now.
    let in_both = before.copies.keys().filter(|key| after.copies.contains_key(*key));
    let mut pending: Vec<Pair> = in_both.map(|key| (key.as_str(), key.as_str())).collect();
    let mut seen: BTreeSet<Pair> = pending.iter().copied().collect();
    while let Some((who, who_now)) = pending.pop() {
        for (from_key, to_key) in pairs(before, who, after, who_now) {
            let (got, gets) = (&before.copies[from_key], &after.copies[to_key]);
            if let (Some(from), Some(to)) = (&got.version, &gets.version)
                && got.name == gets.name
                && to < from
            {
                let is_within =
                    versions[got.name.as_str()].contains(to) && has_as_new(&versions_now[gets.name.as_str()], from);
                let asker = &before.copies[who];
                let can_be_said = is_within || is_what_it_had(before, &asker.version, &after.copies[who_now], gets);
                back.insert(Back {
                    name: got.name.clone(),
                    from: from.clone(),
                    to: to.clone(),
                    who: Some(match asker.version {
                        Some(_) => asker.name.clone(),
                        None => format!("{} of the repository", asker.name),
                    }),
                    weight: if can_be_said && asker.version.is_some() { Weight::IsSaid } else { Weight::Stops },
                });
            }
            if seen.insert((from_key, to_key)) {
                pending.push((from_key, to_key));
            }
        }
    }
    back.extend(lost(before, after));
    back
}

/// Whether who asks is now a newer version that was there, and got the same: it is what that version asks for.
fn is_what_it_had(before: &Graph, was: &Option<Version>, now: &Copy, gets: &Copy) -> bool {
    let is_same = |(key, _): &(&String, &Copy)| {
        before.gets.get(*key).is_some_and(|got| got.iter().any(|(_, got)| before.copies[got] == *gets))
    };
    now.version > *was && before.copies.iter().filter(|(_, copy)| *copy == now).any(|copy| is_same(&copy))
}

/// The versions that go away while an older one comes in, when nobody that is left tells who got them.
fn lost(before: &Graph, after: &Graph) -> Vec<Back> {
    let (versions, versions_now) = (before.versions(), after.versions());
    let mut back = Vec::new();
    for (name, were) in &versions {
        let Some(now) = versions_now.get(name) else { continue };
        for to in now.difference(were) {
            let takes_a_place = were.difference(now).any(|gone| line(gone) == line(to) && gone < to);
            for from in were.difference(now).filter(|gone| to < *gone && !has_as_new(now, gone)) {
                let fates = || fates(before, after, name, from);
                let is_another_line = line(from) != line(to);
                if is_another_line && fates().all(|fate| fate == Fate::GetsNewer) {
                    continue;
                }
                let passes = is_another_line && takes_a_place && fates().all(|fate| fate != Fate::GetsOlder);
                back.push(Back {
                    name: (*name).to_owned(),
                    from: from.clone(),
                    to: to.clone(),
                    who: None,
                    weight: if passes { Weight::Passes } else { Weight::Stops },
                });
            }
        }
    }
    back
}

/// What happens to who got a version, whatever its own is now.
#[derive(PartialEq, Eq)]
enum Fate {
    GetsNewer,
    /// It is not there, or has fewer copies than it had.
    GoesAway,
    GetsOlder,
}

fn fates<'graph>(
    before: &'graph Graph,
    after: &'graph Graph,
    name: &'graph str,
    version: &'graph Version,
) -> impl Iterator<Item = Fate> {
    let got = before.links(name).filter(move |(_, got)| *got == version);
    got.map(move |(who, _)| {
        let same = move |(other, _): &(&str, &Version)| *other == who;
        if after.links(name).filter(same).any(|(_, gets)| gets >= version) {
            Fate::GetsNewer
        } else if after.links(name).filter(same).count() < before.links(name).filter(same).count() {
            Fate::GoesAway
        } else {
            Fate::GetsOlder
        }
    })
}

impl Graph {
    fn versions(&self) -> BTreeMap<&str, BTreeSet<Version>> {
        let mut found: BTreeMap<&str, BTreeSet<Version>> = BTreeMap::new();
        for Copy { name, version } in self.copies.values() {
            found.entry(name).or_default().extend(version.clone());
        }
        found
    }

    /// Who gets a package, and the version of each.
    fn links<'graph>(&'graph self, name: &'graph str) -> impl Iterator<Item = (&'graph str, &'graph Version)> {
        let all = self.gets.iter().flat_map(|(who, got)| got.iter().map(move |(_, key)| (who, key)));
        all.filter_map(move |(who, key)| {
            let Copy { name: of, version } = &self.copies[key];
            (of == name).then_some((self.copies[who].name.as_str(), version.as_ref()?))
        })
    }

    fn by_alias(&self, who: &str) -> BTreeMap<&str, Vec<&str>> {
        let mut found: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (alias, key) in self.gets.get(who).into_iter().flatten() {
            found.entry(alias).or_default().push(key);
        }
        found
    }
}

/// What somebody got for each name with what it gets now. In `Cargo.lock`, one can get several versions by the same name:
/// those of the same line are compared first, from the newest, and one left over with the oldest.
fn pairs<'graph>(before: &'graph Graph, who: &str, after: &'graph Graph, who_now: &str) -> Vec<Pair<'graph>> {
    let (got, gets) = (before.by_alias(who), after.by_alias(who_now));
    // A package can change only the name that it is asked by: those that are in one side only go by their package.
    let (mut got_now, mut gets_now) = (by_name_or_package(before, &got, &gets), by_name_or_package(after, &gets, &got));
    let mut pairs = Vec::new();
    while let Some((name, mut got)) = got_now.pop_first() {
        let Some(mut gets) = gets_now.remove(&name) else { continue };
        got.sort_by_key(|key| Reverse(before.copies[*key].version.clone()));
        gets.sort_by_key(|key| Reverse(after.copies[*key].version.clone()));
        let of_same_line = |key: &str, other: &str| {
            let line = |graph: &Graph, key: &str| graph.copies[key].version.as_ref().map(line);
            line(before, key) == line(after, other)
        };
        let oldest = *got.last().expect("a name has one at least");
        let mut rest = Vec::new();
        for key in got {
            match gets.iter().position(|other| of_same_line(key, other)) {
                Some(same) => pairs.push((key, gets.remove(same))),
                None => rest.push(key),
            }
        }
        let mut rest = rest.into_iter();
        pairs.extend(gets.into_iter().map(|key| (rest.next().unwrap_or(oldest), key)));
    }
    pairs
}

/// What is got by each name that the other side has too, and by its package what is got by another.
fn by_name_or_package<'graph>(
    graph: &'graph Graph,
    own: &BTreeMap<&'graph str, Vec<&'graph str>>,
    other: &BTreeMap<&str, Vec<&str>>,
) -> BTreeMap<(bool, &'graph str), Vec<&'graph str>> {
    let mut found: BTreeMap<(bool, &str), Vec<&str>> = BTreeMap::new();
    for (alias, keys) in own {
        for key in keys {
            let is_shared = other.contains_key(alias);
            let name = if is_shared { *alias } else { graph.copies[*key].name.as_str() };
            found.entry((is_shared, name)).or_default().push(key);
        }
    }
    found
}

/// Whether there is a version that can take the place of another: the same, or a later one of its line.
fn has_as_new(versions: &BTreeSet<Version>, gone: &Version) -> bool {
    versions.range(gone..).any(|version| line(version) == line(gone))
}

/// The versions that can take the place of another: those with the same first number that is not zero.
pub fn line(version: &Version) -> (u64, u64, u64) {
    match (version.major, version.minor) {
        (0, 0) => (0, 0, version.patch),
        (0, minor) => (0, minor, 0),
        (major, _) => (major, 0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each from a package of the repository down: `r > x@1.0.0 > a@1.0.5`. What follows a `/` in a version tells two
    /// copies of it apart, and `o=a@1.0.5` is asked for by the name `o`.
    type Chains<'text> = &'text [&'text str];

    fn graph(chains: Chains) -> Graph {
        let mut graph = Graph::default();
        for chain in chains {
            let mut who: Option<String> = None;
            for asked in chain.split(" > ") {
                let (alias, key) = asked.split_once('=').unwrap_or_else(|| (asked.split('@').next().unwrap(), asked));
                let (name, version) = key.split_once('@').unwrap_or((key, ""));
                let version = Version::parse(version.split('/').next().unwrap()).ok();
                graph.copies.insert(key.to_owned(), Copy { name: name.to_owned(), version });
                if let Some(who) = who {
                    let gets = graph.gets.entry(who).or_default();
                    let link = (alias.to_owned(), key.to_owned());
                    if !gets.contains(&link) {
                        gets.push(link);
                    }
                }
                who = Some(key.to_owned());
            }
        }
        graph
    }

    /// What goes back, as `a 1.0.5 1.0.4`, with a `?` when it is only said and a `-` when it passes.
    fn steps(before: Chains, after: Chains) -> BTreeSet<String> {
        let step = |back: &Back| {
            let weight = match back.weight {
                Weight::Stops => "",
                Weight::IsSaid => "?",
                Weight::Passes => "-",
            };
            format!("{} {} {}{weight}", back.name, back.from, back.to)
        };
        steps_back(&graph(before), &graph(after)).iter().map(step).collect()
    }

    #[track_caller]
    fn assert_steps(cases: &[(Chains, Chains, &[&str])]) {
        for (before, after, expected) in cases {
            let expected: BTreeSet<String> = expected.iter().map(|step| (*step).to_owned()).collect();
            assert_eq!(steps(before, after), expected, "{before:?} {after:?}");
        }
    }

    #[test]
    fn fewer_versions_or_one_in_between_are_no_step_back() {
        assert_steps(&[
            (
                &["r > x@1.0.0 > a@8.1.2", "r > y@1.0.0 > a@8.1.4", "r > z@1.0.0 > a@9.2.3"],
                &["r > x@1.0.0 > a@8.1.2", "r > y@2.0.0 > a@9.3.0", "r > z@1.0.0 > a@9.3.0"],
                &[],
            ),
            (
                &["r > x@1.0.0 > a@6.16.0", "r > y@1.0.0 > a@6.17.1"],
                &["r > x@1.0.0 > a@6.16.0", "r > y@1.0.0 > a@6.17.2", "r > z@1.0.0 > a@6.16.3"],
                &[],
            ),
            (
                &["r > x@1.0.0 > a@1.0.5", "r > x@1.0.0 > o=a@2.0.3"],
                &["r > x@1.0.0 > a@1.0.6", "r > x@1.0.0 > o=a@2.0.4"],
                &[],
            ),
            (&["r > x@1.0.0 > a@1.0.5"], &["r"], &[]),
            (&["r > x@1.0.0 > a@1.0.5"], &["r > x@1.0.0 > a@3.0.0"], &[]),
            (
                &["r > x@1.0.0 > a@1.0.5", "r > y@1.0.0 > a@2.0.3"],
                &["r > x@1.0.0 > a@1.0.6", "r > y@2.0.0 > a@3.0.0"],
                &[],
            ),
            (&["r > y@1.0.0 > a@2.0.3"], &["r > y@1.0.0 > a@3.0.0", "r > z@1.0.0 > a@1.9.0"], &[]),
            // Two copies joined in the newer one.
            (
                &["r > x@1.0.0/1 > a@1.10.0", "q > x@1.0.0/2 > a@1.9.1"],
                &["r > x@1.0.0/1 > a@1.10.0", "q > x@1.0.0/1"],
                &[],
            ),
        ]);
    }

    #[test]
    fn a_fix_that_goes_away_is_a_step_back() {
        assert_steps(&[
            (
                &["r > x@1.0.0 > a@1.0.5", "r > y@1.0.0 > a@2.0.3"],
                &["r > x@1.0.0 > a@1.0.6", "r > y@1.0.0 > a@2.0.2"],
                &["a 2.0.3 1.0.6", "a 2.0.3 2.0.2"],
            ),
            (&["r > x@1.0.0 > a@1.0.5"], &["r > x@1.0.1 > a@1.0.4"], &["a 1.0.5 1.0.4"]),
            (&["r > x@1.0.0 > a@2.0.3"], &["r > x@1.0.0 > a@1.9.0"], &["a 2.0.3 1.9.0"]),
            // Who asked for it goes to another major, or away.
            (&["r > m@1.0.0 > x@1.0.0 > a@1.0.5"], &["r > m@1.1.0 > x@2.0.0 > a@1.0.4"], &["a 1.0.5 1.0.4"]),
            (&["r > x@1.0.0 > a@2.0.3"], &["r > y@1.0.0 > a@1.9.0"], &["a 2.0.3 1.9.0"]),
            // A newer one beside it: by another name, in another copy, and when who asks is split in two.
            (&["r > a@1.0.5", "r > o=a@1.0.5"], &["r > a@1.2.0", "r > o=a@1.0.4"], &["a 1.0.5 1.0.4"]),
            (
                &["r > x@1.0.0/1 > a@1.0.5", "q > x@1.0.0/2 > a@1.0.5"],
                &["r > x@1.0.0/1 > a@1.2.0", "q > x@1.0.0/2 > a@1.0.4"],
                &["a 1.0.5 1.0.4"],
            ),
            (
                &["r > x@1.0.0 > a@1.0.5", "q > x@1.0.0 > a@1.0.5"],
                &["r > x@1.0.0 > a@1.2.0", "q > x@1.1.0 > a@1.0.4"],
                &["a 1.0.5 1.0.4"],
            ),
        ]);
    }

    #[test]
    fn a_step_within_what_there_was_is_told_apart() {
        let before: Chains = &["r > x@1.0.0 > a@1.10.0", "r > y@1.0.0 > a@1.10.0", "r > z@1.0.0 > a@1.9.1"];
        assert_steps(&[
            (
                before,
                &["r > x@1.0.0 > a@1.9.1", "r > y@1.0.0 > a@1.10.0", "r > z@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1?"],
            ),
            (
                before,
                &["r > x@1.0.0 > a@1.9.1", "r > y@1.0.0 > a@1.11.0", "r > z@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1?"],
            ),
            // The older one was not there.
            (
                before,
                &["r > x@1.0.0 > a@1.9.2", "r > y@1.0.0 > a@1.10.0", "r > z@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.2"],
            ),
            // The newer one goes away.
            (before, &["r > x@1.0.0 > a@1.9.1", "r > y@1.0.0 > a@2.0.0", "r > z@1.0.0 > a@1.9.1"], &["a 1.10.0 1.9.1"]),
            // The repository gets it itself.
            (
                &["r > a@1.10.0", "r > y@1.0.0 > a@1.10.0", "r > z@1.0.0 > a@1.9.1"],
                &["r > a@1.9.1", "r > y@1.0.0 > a@1.10.0", "r > z@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1"],
            ),
        ]);
    }

    #[test]
    fn copies_that_are_joined_in_the_older_one_go_back() {
        assert_steps(&[
            (
                &["r > x@1.0.0/1 > a@1.10.0", "q > x@1.0.0/2 > a@1.9.1"],
                &["r > x@1.0.0/2 > a@1.9.1", "q > x@1.0.0/2 > a@1.9.1"],
                &["a 1.10.0 1.9.1"],
            ),
            (
                &["r > x@1.0.0/1 > a@1.10.0", "q > x@1.0.0/2 > a@1.9.1", "r > y@1.0.0 > a@1.10.0"],
                &["r > x@1.0.0/2 > a@1.9.1", "q > x@1.0.0/2 > a@1.9.1", "r > y@1.0.0 > a@1.10.0"],
                &["a 1.10.0 1.9.1?"],
            ),
            // In a newer one that was there and is the same: it is what that one asks for.
            (
                &["r > x@1.0.0 > a@1.10.0", "q > x@1.1.0 > a@1.9.1"],
                &["r > x@1.1.0 > a@1.9.1", "q > x@1.1.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1?"],
            ),
            // The newer one was there, and got another.
            (
                &["r > x@1.0.0 > a@1.10.0", "q > x@1.1.0 > a@1.9.2"],
                &["r > x@1.1.0 > a@1.9.1", "q > x@1.1.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1", "a 1.9.2 1.9.1"],
            ),
            // Three copies, of two majors, and one is left.
            (
                &[
                    "r > x@1.0.0/1 > a@1.10.0",
                    "q > x@1.0.0/2 > a@1.9.1",
                    "s > x@2.0.0 > a@1.9.1",
                    "r > y@1.0.0 > a@1.10.0",
                ],
                &["r > x@2.0.0 > a@1.9.1", "q > x@2.0.0", "s > x@2.0.0", "r > y@1.0.0 > a@1.10.0"],
                &["a 1.10.0 1.9.1?"],
            ),
        ]);
    }

    #[test]
    fn a_copy_that_is_still_there_is_compared_whoever_asks_for_it() {
        assert_steps(&[
            (
                &["r > m@1.0.0 > y@1.0.0 > x@1.0.0 > a@1.10.0", "r > w@1.0.0 > a@1.9.1"],
                &["r > m@1.1.0 > z@1.0.0 > x@1.0.0 > a@1.9.1", "r > w@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1"],
            ),
            (
                &["r > m@1.0.0 > y@1.0.0 > x@1.0.0 > a@1.10.0", "r > w@1.0.0 > a@1.9.1"],
                &["r > m@1.1.0 > x@1.0.0 > a@1.9.1", "r > w@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1"],
            ),
            (
                &["r > y@1.0.0 > x@1.0.0 > a@1.10.0", "r > w@1.0.0 > a@1.9.1", "r > v@1.0.0 > a@1.10.0"],
                &["r > z@1.0.0 > x@1.0.0 > a@1.9.1", "r > w@1.0.0 > a@1.9.1", "r > v@1.0.0 > a@1.10.0"],
                &["a 1.10.0 1.9.1?"],
            ),
        ]);
    }

    #[test]
    fn a_dependency_that_changes_its_name_is_paired_by_its_package() {
        assert_steps(&[
            (
                &["r > a@1.10.0", "r > w@1.0.0 > a@1.9.1"],
                &["r > o=a@1.9.1", "r > w@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1"],
            ),
            (
                &["r > x@1.0.0 > o=a@1.10.0", "r > w@1.0.0 > a@1.9.1"],
                &["r > x@1.1.0 > p=a@1.9.1", "r > w@1.0.0 > a@1.9.1"],
                &["a 1.10.0 1.9.1"],
            ),
            (&["r > a@1.0.5", "r > o=a@2.0.3"], &["r > a@1.0.6", "r > p=a@2.0.4"], &[]),
            (&["r > o=a@1.0.5", "r > p=a@2.0.3"], &["r > q=a@1.0.6", "r > s=a@2.0.4"], &[]),
            (
                &["r > o=a@1.0.5", "r > p=a@2.0.3"],
                &["r > q=a@1.0.6", "r > s=a@2.0.2"],
                &["a 2.0.3 1.0.6", "a 2.0.3 2.0.2"],
            ),
        ]);
    }

    /// The shape of a real lockfile, where one case could hide the other.
    #[test]
    fn a_copy_that_goes_away_with_who_asked_for_it_is_no_step_back() {
        let gone: (Chains, Chains) = (
            &["r > y@5.0.8 > x@10.5.0 > a@8.1.4", "r > z@1.0.0 > x@10.9.1 > a@8.1.2"],
            &["r > z@1.0.0 > x@10.9.1 > a@8.1.2", "r > w@1.0.0 > a@9.3.0"],
        );
        let joined: (Chains, Chains) = (
            &["r > v@6.18.1/1 > b@1.10.0", "r > u@1.0.0 > v@6.18.1/2 > b@1.9.1", "r > t@1.0.0 > b@1.10.0"],
            &["r > v@6.18.1/2 > b@1.9.1", "r > u@1.0.0 > v@6.18.1/2 > b@1.9.1", "r > t@1.0.0 > b@1.10.0"],
        );
        assert_steps(&[
            (gone.0, gone.1, &[]),
            (joined.0, joined.1, &["b 1.10.0 1.9.1?"]),
            (&[gone.0, joined.0].concat(), &[gone.1, joined.1].concat(), &["b 1.10.0 1.9.1?"]),
        ]);
    }

    #[test]
    fn a_line_that_goes_away_passes_only_when_who_got_it_does_too() {
        assert_steps(&[
            // Two copies by their peers, and the second goes away.
            (
                &["r > x@1.0.0/1 > a@1.0.5", "r > y@1.0.0 > x@1.0.0/2 > a@2.0.3"],
                &["r > x@1.0.0/1 > a@1.0.6"],
                &["a 2.0.3 1.0.6-"],
            ),
            // Who got it is there, with the older line.
            (
                &["r > x@1.0.0 > a@1.0.5", "r > y@1.0.0 > a@2.0.3"],
                &["r > x@1.0.0 > a@1.0.6", "r > y@2.0.0 > a@1.0.6"],
                &["a 2.0.3 1.0.6"],
            ),
        ]);
    }

    /// Cargo does not say by which name a package gets each of two versions.
    #[test]
    fn two_versions_by_the_same_name_are_compared_by_their_line() {
        assert_steps(&[
            (&["r > a@1.0.5", "r > a@2.0.3"], &["r > a@1.0.6", "r > a@2.0.4"], &[]),
            (&["r > a@1.0.5", "r > a@2.0.3"], &["r > a@1.0.4", "r > a@2.0.3"], &["a 1.0.5 1.0.4"]),
            (&["r > a@1.0.5", "r > a@2.0.3"], &["r > a@1.0.6", "r > a@3.0.0"], &[]),
            (&["r > a@1.0.5"], &["r > a@1.0.5", "r > a@0.9.0"], &["a 1.0.5 0.9.0"]),
        ]);
    }
}
