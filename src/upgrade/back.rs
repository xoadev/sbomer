//! Whether somebody gets an older version than before, which can undo a fix. The list of versions of a package does not
//! say it: several can become one, and another can appear between them.

use cargo_lock::Version;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// What one package of the lockfile, or one of the repository, gets for one of the names that it asks for.
#[derive(Clone, Debug)]
pub struct Link {
    pub who: String,
    /// None for a package of the repository.
    pub version: Option<Version>,
    /// The name that it asks by, which can be another than the package's.
    pub alias: String,
    pub name: String,
    pub gets: Version,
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
    /// Nothing comes in that was not there, nor does what is newer go away: others get it.
    IsSaid,
    Stops,
}

/// Who asks, by what: the line of its version and not the version, which can move too, and a variant for each set of its
/// peers counts apart.
type Asker<'link> = (&'link str, Option<(u64, u64, u64)>, &'link str, &'link str);

pub fn steps_back(before: &[Link], after: &[Link]) -> BTreeSet<Back> {
    let (gets, gets_now) = (by_asker(before), by_asker(after));
    let (versions, versions_now) = (by_name(before), by_name(after));
    let mut back = BTreeSet::new();
    for (asker @ (who, version, alias, name), got) in &gets {
        // The one that is left can be of another major, and there before.
        let others = || gets_now.iter().filter(|(other, _)| (other.0, other.2, other.3) == (*who, *alias, *name));
        let now = match gets_now.get(asker) {
            Some(now) => now.clone(),
            None => others().flat_map(|(_, now)| now.clone()).collect(),
        };
        let steps = if gets_now.contains_key(asker) { older(got, &now) } else { left_with_older(got, &now) };
        for (from, to) in steps {
            let is_within = versions[name].contains(&to) && has_as_new(&versions_now[name], &from);
            back.insert(Back {
                name: (*name).to_owned(),
                from,
                to,
                who: Some(if version.is_some() { (*who).to_owned() } else { format!("{who} of the repository") }),
                weight: if is_within && version.is_some() { Weight::IsSaid } else { Weight::Stops },
            });
        }
    }
    for (name, were) in &versions {
        let Some(now) = versions_now.get(name) else { continue };
        for to in now.difference(were) {
            let takes_a_place = were.difference(now).any(|gone| line(gone) == line(to) && gone < to);
            for from in were.difference(now).filter(|gone| to < *gone && !has_as_new(now, gone)) {
                let fates = || {
                    before
                        .iter()
                        .filter(|link| link.name == *name && link.gets == *from)
                        .map(|link| fate(link, before, after))
                };
                let is_another_line = line(from) != line(to);
                if is_another_line && fates().all(|fate| fate == Fate::GetsNewer) {
                    continue;
                }
                let passes = is_another_line && takes_a_place && fates().all(|fate| fate != Fate::GetsOlder);
                back.insert(Back {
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
    /// It is not there, or has fewer variants than it had.
    GoesAway,
    GetsOlder,
}

fn fate(link: &Link, before: &[Link], after: &[Link]) -> Fate {
    let same = |other: &&Link| (&other.who, &other.alias, &other.name) == (&link.who, &link.alias, &link.name);
    if after.iter().filter(same).any(|now| now.gets >= link.gets) {
        Fate::GetsNewer
    } else if after.iter().filter(same).count() < before.iter().filter(same).count() {
        Fate::GoesAway
    } else {
        Fate::GetsOlder
    }
}

/// The versions whose place nobody takes, when who got one is left only with older ones of its line.
fn left_with_older(gone: &[Version], now: &[Version]) -> Vec<(Version, Version)> {
    let newest = |gone: &Version| now.iter().filter(|version| line(version) == line(gone)).max();
    let step = |gone: &Version| Some((gone.clone(), newest(gone).filter(|newest| *newest < gone)?.clone()));
    gone.iter().filter_map(step).collect()
}

fn by_asker(links: &[Link]) -> BTreeMap<Asker<'_>, Vec<Version>> {
    let mut found: BTreeMap<Asker, Vec<Version>> = BTreeMap::new();
    for Link { who, version, alias, name, gets } in links {
        found.entry((who, version.as_ref().map(line), alias, name)).or_default().push(gets.clone());
    }
    found
}

fn by_name(links: &[Link]) -> BTreeMap<&str, BTreeSet<Version>> {
    let mut found: BTreeMap<&str, BTreeSet<Version>> = BTreeMap::new();
    for Link { name, gets, .. } in links {
        found.entry(name).or_default().insert(gets.clone());
    }
    found
}

/// Whether there is a version that can take the place of another: the same, or a later one of its line.
fn has_as_new(versions: &BTreeSet<Version>, gone: &Version) -> bool {
    versions.range(gone..).any(|version| line(version) == line(gone))
}

/// The steps back of somebody that got some versions, one for each of its variants, and gets others. Those that stay are
/// not a step, and the others are compared inside their line first, from the newest.
fn older(before: &[Version], after: &[Version]) -> Vec<(Version, Version)> {
    let mut new = after.to_vec();
    let mut gone = Vec::new();
    for version in before {
        match new.iter().position(|new| new == version) {
            Some(same) => drop(new.swap_remove(same)),
            None => gone.push(version.clone()),
        }
    }
    let mut steps = Vec::new();
    for line_of in gone.iter().map(line).collect::<BTreeSet<_>>() {
        let of_line = |versions: &mut Vec<Version>| -> Vec<Version> {
            versions.extract_if(.., |version| line(version) == line_of).collect()
        };
        let now = of_line(&mut new);
        if !now.is_empty() {
            let were = of_line(&mut gone);
            let rest = compare(were, now, &mut steps);
            steps.extend(left_with_older(&rest, after));
        }
    }
    let rest = compare(gone, new, &mut steps);
    steps.extend(left_with_older(&rest, after));
    steps
}

/// Each with the one that takes its place, by their order, and those that are left over with the oldest. It gives the
/// versions whose place nobody takes.
fn compare(mut were: Vec<Version>, mut now: Vec<Version>, steps: &mut Vec<(Version, Version)>) -> Vec<Version> {
    were.sort_by_key(|version| Reverse(version.clone()));
    now.sort_by_key(|version| Reverse(version.clone()));
    let Some(oldest) = were.last().cloned() else { return Vec::new() };
    for (index, to) in now.iter().enumerate() {
        let from = were.get(index).unwrap_or(&oldest);
        if to < from {
            steps.push((from.clone(), to.clone()));
        }
    }
    were.split_off(now.len().min(were.len()))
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

    /// Who asks for `a`, by its name, `@` and its version, and what it gets. `name:alias` asks by another name, and one
    /// with no version is of the repository.
    type Asks<'text> = &'text [(&'text str, &'text str)];

    fn links(asks: Asks) -> Vec<Link> {
        let link = |(who, gets): &(&str, &str)| {
            let (who, version) = who.split_once('@').unwrap_or((who, ""));
            let (who, alias) = who.split_once(':').unwrap_or((who, "a"));
            Link {
                who: who.to_owned(),
                version: Version::parse(version).ok(),
                alias: alias.to_owned(),
                name: "a".to_owned(),
                gets: Version::parse(gets).unwrap(),
            }
        };
        asks.iter().map(link).collect()
    }

    /// What goes back, as `1.0.5 1.0.4`, with a `?` when it is only said and a `-` when it passes.
    fn steps(before: Asks, after: Asks) -> Vec<String> {
        let back = steps_back(&links(before), &links(after));
        let steps = back.iter().map(|back| {
            format!(
                "{} {}{}",
                back.from,
                back.to,
                match back.weight {
                    Weight::Stops => "",
                    Weight::IsSaid => "?",
                    Weight::Passes => "-",
                }
            )
        });
        steps.collect::<BTreeSet<_>>().into_iter().collect()
    }

    #[test]
    fn fewer_versions_or_one_in_between_are_no_step_back() {
        let cases: &[(Asks, Asks)] = &[
            (
                &[("x@1.0.0", "8.1.2"), ("y@1.0.0", "8.1.4"), ("z@1.0.0", "9.2.3")],
                &[("x@1.0.0", "8.1.2"), ("y@2.0.0", "9.3.0"), ("z@1.0.0", "9.3.0")],
            ),
            (
                &[("x@1.0.0", "6.16.0"), ("y@1.0.0", "6.17.1")],
                &[("x@1.0.0", "6.16.0"), ("y@1.0.0", "6.17.2"), ("z@1.0.0", "6.16.3")],
            ),
            (&[("x:a@1.0.0", "1.0.5"), ("x:o@1.0.0", "2.0.3")], &[("x:a@1.0.0", "1.0.6"), ("x:o@1.0.0", "2.0.4")]),
            (&[("x@1.0.0", "1.0.5")], &[]),
            (&[("x@1.0.0", "1.0.5")], &[("x@1.0.0", "3.0.0")]),
            // Each in its own line, and one goes to another major.
            (&[("x@1.0.0", "1.0.5"), ("y@1.0.0", "2.0.3")], &[("x@1.0.0", "1.0.6"), ("y@2.0.0", "3.0.0")]),
            (&[("y@1.0.0", "2.0.3")], &[("y@1.0.0", "3.0.0"), ("z@1.0.0", "1.9.0")]),
        ];
        for (before, after) in cases {
            assert_eq!(steps(before, after), [""; 0], "{before:?} {after:?}");
        }
    }

    #[test]
    fn a_fix_that_goes_away_is_a_step_back() {
        let cases: &[(Asks, Asks, &str)] = &[
            (
                &[("x@1.0.0", "1.0.5"), ("y@1.0.0", "2.0.3")],
                &[("x@1.0.0", "1.0.6"), ("y@1.0.0", "2.0.2")],
                "2.0.3 2.0.2",
            ),
            (&[("x@1.0.0", "1.0.5")], &[("x@1.0.1", "1.0.4")], "1.0.5 1.0.4"),
            (&[("x@1.0.0", "2.0.3")], &[("x@1.0.0", "1.9.0")], "2.0.3 1.9.0"),
            // Who asked for it goes to another major, or away.
            (&[("x@1.0.0", "1.0.5")], &[("x@2.0.0", "1.0.4")], "1.0.5 1.0.4"),
            (&[("x@1.0.0", "2.0.3")], &[("y@1.0.0", "1.9.0")], "2.0.3 1.9.0"),
            // A newer one beside it: by another name, in another variant, and when who asks is split in two.
            (&[("r:a", "1.0.5"), ("r:o", "1.0.5")], &[("r:a", "1.2.0"), ("r:o", "1.0.4")], "1.0.5 1.0.4"),
            (
                &[("x@1.0.0", "1.0.5"), ("x@1.0.0", "1.0.5")],
                &[("x@1.0.0", "1.2.0"), ("x@1.0.0", "1.0.4")],
                "1.0.5 1.0.4",
            ),
            (&[("x@1.0.0", "1.0.5")], &[("x@1.0.0", "1.2.0"), ("x@1.1.0", "1.0.4")], "1.0.5 1.0.4"),
        ];
        for (before, after, step) in cases {
            let steps = steps(before, after);
            assert!(steps.iter().any(|found| found == step), "{before:?} {after:?}: {steps:?}");
        }
    }

    #[test]
    fn two_variants_that_are_joined_in_the_older_one_go_back() {
        let cases: &[(Asks, Asks, &str)] = &[
            (&[("x@1.0.0", "1.10.0"), ("x@1.0.0", "1.9.1")], &[("x@1.0.0", "1.9.1")], "1.10.0 1.9.1"),
            (&[("x@1.0.0", "1.10.0"), ("x@1.1.0", "1.9.1")], &[("x@1.1.0", "1.9.1")], "1.10.0 1.9.1"),
            (
                &[("x@1.0.0", "1.10.0"), ("x@1.0.0", "1.9.1"), ("y@1.0.0", "1.10.0")],
                &[("x@1.0.0", "1.9.1"), ("y@1.0.0", "1.10.0")],
                "1.10.0 1.9.1?",
            ),
            // Three copies, of two majors, and one is left.
            (
                &[("x@1.0.0", "1.10.0"), ("x@1.0.0", "1.9.1"), ("x@2.0.0", "1.9.1"), ("y@1.0.0", "1.10.0")],
                &[("x@2.0.0", "1.9.1"), ("y@1.0.0", "1.10.0")],
                "1.10.0 1.9.1?",
            ),
        ];
        for (before, after, step) in cases {
            assert_eq!(steps(before, after), [*step], "{before:?} {after:?}");
        }
        let joined_in_the_newer: Asks = &[("x@1.0.0", "1.10.0")];
        assert_eq!(steps(&[("x@1.0.0", "1.10.0"), ("x@1.0.0", "1.9.1")], joined_in_the_newer), [""; 0]);
    }

    #[test]
    fn a_line_that_goes_away_passes_only_when_who_got_it_does_too() {
        // Two variants by their peers, and the second goes away.
        let before: Asks = &[("x@1.0.0", "1.0.5"), ("x@1.0.0", "2.0.3")];
        assert_eq!(steps(before, &[("x@1.0.0", "1.0.6")]), ["2.0.3 1.0.6-"]);
        // Who got it is there, with the older line.
        let before: Asks = &[("x@1.0.0", "1.0.5"), ("y@1.0.0", "2.0.3")];
        assert_eq!(steps(before, &[("x@1.0.0", "1.0.6"), ("y@2.0.0", "1.0.6")]), ["2.0.3 1.0.6"]);
    }

    #[test]
    fn a_step_within_what_there_was_is_told_apart() {
        let before: Asks = &[("x@1.0.0", "1.10.0"), ("y@1.0.0", "1.10.0"), ("z@1.0.0", "1.9.1")];
        for (after, step) in [
            (&[("x@1.0.0", "1.9.1"), ("y@1.0.0", "1.10.0"), ("z@1.0.0", "1.9.1")][..], "1.10.0 1.9.1?"),
            (&[("x@1.0.0", "1.9.1"), ("y@1.0.0", "1.11.0"), ("z@1.0.0", "1.9.1")], "1.10.0 1.9.1?"),
            // The older one was not there.
            (&[("x@1.0.0", "1.9.2"), ("y@1.0.0", "1.10.0"), ("z@1.0.0", "1.9.1")], "1.10.0 1.9.2"),
            // The newer one goes away.
            (&[("x@1.0.0", "1.9.1"), ("y@1.0.0", "2.0.0"), ("z@1.0.0", "1.9.1")], "1.10.0 1.9.1"),
        ] {
            assert_eq!(steps(before, after), [step], "{after:?}");
        }
        // The repository gets it itself.
        let before: Asks = &[(".", "1.10.0"), ("y@1.0.0", "1.10.0"), ("z@1.0.0", "1.9.1")];
        let after: Asks = &[(".", "1.9.1"), ("y@1.0.0", "1.10.0"), ("z@1.0.0", "1.9.1")];
        assert_eq!(steps(before, after), ["1.10.0 1.9.1"]);
    }
}
