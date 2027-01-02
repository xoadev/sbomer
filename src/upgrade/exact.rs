//! The packages that a manifest asks for with an exact version. No tool moves them without writing the manifest in its own
//! way, so sbomer picks the version and writes it, and the tool works out the lockfile.

use super::back::Back;
use super::lockfile::{Job, lost_fix, read, registry, steps_back};
use super::{Asked, Edits, choose, edited};
use crate::network::Network;
use crate::number::Number;
use crate::reference::line_at;
use crate::registry::{Source, Stop, Wait};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

/// How many times a tool is asked whether some versions fit, so that a manifest with many that do not ends soon.
const MOST_TRIES: usize = 40;

const NOT_TRIED: &str = "there are too many that do not fit to try it";

/// Where a manifest asks for a package with an exact version.
pub struct Exact {
    pub name: String,
    pub file: String,
    /// Of the version alone.
    pub bytes: Range<usize>,
    pub version: String,
}

/// A copy of what the tool of a lockfile needs, where it is run.
pub trait Project {
    /// Moves what is asked for with a range and what is indirect.
    fn update(&self) -> Result<(), Stop>;

    fn exacts(&self) -> Result<Vec<Exact>, Stop>;

    /// Works out the lockfile again with these manifests, by their file, and the others as they were.
    fn apply(&self, manifests: &HashMap<String, String>) -> Result<(), Stop>;

    fn lockfile(&self) -> Result<String, Stop>;

    fn restore(&self, lockfile: &str) -> Result<(), Stop>;

    /// What is asked of a peer and is not there, in words that do not change with the versions. None when the tool cannot
    /// say it.
    fn peers(&self) -> Option<BTreeSet<String>>;

    /// Whether a version of a package can be younger than a week.
    fn is_unwaited(&self, name: &str, version: &str) -> bool;
}

/// What happens to a package that is asked for with an exact version.
#[derive(Default)]
pub struct Outcome {
    /// Where its version is written: the file, the line and what it says.
    pub places: Vec<(String, usize, String)>,
    /// None when it stays.
    pub to: Option<Number>,
    pub is_major: bool,
    /// The other majors that only fit with it.
    pub together: Vec<String>,
    /// Why it is not at a newer version.
    pub reason: Option<String>,
}

#[derive(Default)]
pub struct Moved {
    pub outcomes: BTreeMap<String, Outcome>,
    /// The new text of each manifest that changes.
    pub manifests: HashMap<String, String>,
}

/// A package, and the version to try.
type Step = (String, Number);

/// Moves every exact version: first those that are not a major, together, and then each major on its own.
pub fn upgrade(
    job: &Job,
    project: &dyn Project,
    no_major: bool,
    wait: Wait,
    network: &mut Network,
) -> Result<Moved, Stop> {
    let mut exacts: BTreeMap<String, Vec<Exact>> = BTreeMap::new();
    for exact in project.exacts()?.into_iter().filter(|exact| job.wants(&exact.name)) {
        let known = exacts.entry(exact.name.clone()).or_default();
        // An anchor of YAML is read more than once.
        if !known.iter().any(|known| (&known.file, &known.bytes) == (&exact.file, &exact.bytes)) {
            known.push(exact);
        }
    }
    for places in exacts.values_mut() {
        places.sort_by_key(|exact| (exact.file.clone(), exact.bytes.start));
    }
    let mut outcomes = BTreeMap::new();
    let (mut minors, mut majors) = (Vec::new(), Vec::new());
    for (name, places) in &exacts {
        let (outcome, [minor, major]) = candidates(job, name, places, no_major, wait, network)?;
        outcomes.insert(name.clone(), outcome);
        minors.extend(minor.map(|number| (name.clone(), number)));
        majors.extend(major.map(|number| (name.clone(), number)));
    }
    if minors.is_empty() && majors.is_empty() {
        return Ok(Moved { outcomes, manifests: HashMap::new() });
    }
    let mut trials = Trials {
        job,
        project,
        network,
        exacts: &exacts,
        taken: BTreeMap::new(),
        peers: project.peers(),
        back: steps_back(job.before, &read(job.file, &project.lockfile()?)?),
        left: MOST_TRIES,
    };
    let refused = trials.halve(minors)?;
    trials.take_families(refused, &mut outcomes, false)?;
    if trials.peers.is_some() {
        let mut refused = Vec::new();
        for major in majors {
            if let Some(reason) = trials.take(std::slice::from_ref(&major))? {
                refused.push(Refused { step: major, reason, taken: trials.taken.len() });
            }
        }
        trials.take_families(refused, &mut outcomes, true)?;
    } else {
        for (name, number) in majors {
            let reason =
                format!("{number} is a major, and its pnpm cannot say whether its peers fit: that needs pnpm 11");
            outcomes.entry(name).or_default().reason = Some(reason);
        }
    }
    let manifests = trials.manifests(&BTreeMap::new())?;
    for (name, number) in trials.taken {
        let outcome = outcomes.entry(name.clone()).or_default();
        outcome.is_major = exacts[&name].iter().filter_map(number_of).any(|here| number.is_major_from(&here));
        outcome.to = Some(number);
    }
    Ok(Moved { outcomes, manifests })
}

fn number_of(exact: &Exact) -> Option<Number> {
    Number::without_build(&exact.version)
}

/// The newest version that is not a major and the newest that is, by the rules of any other name.
fn candidates(
    job: &Job,
    name: &str,
    places: &[Exact],
    no_major: bool,
    wait: Wait,
    network: &mut Network,
) -> Result<(Outcome, [Option<Number>; 2]), Stop> {
    let mut outcome = Outcome::default();
    for Exact { file, bytes, version, .. } in places {
        let line = line_at(&job.read(file)?, bytes.start);
        outcome.places.push((file.clone(), line, version.clone()));
    }
    let Some(here) = places.iter().map(number_of).collect::<Option<Vec<_>>>() else {
        outcome.reason = Some("its version is not made only of numbers".to_owned());
        return Ok((outcome, [None, None]));
    };
    let current: BTreeSet<&Number> = here.iter().collect();
    let registry = registry(job.file).expect("it has been read");
    let source = Source::new(registry, name).map_err(Stop::Left)?;
    let mut newest = |no_major: bool| {
        let asked = [Asked { label: source.to_string(), offer: source.offer(network)?, tag: None }];
        let (chosen, reason) = choose(&current, &asked, no_major, wait, network)?;
        Ok((chosen.map(|chosen| chosen.number), reason))
    };
    let found = newest(true).and_then(|minor| Ok((minor, if no_major { (None, None) } else { newest(false)? })));
    let ((minor, held), (newest, waits)) = match found {
        Ok(found) => found,
        // One that cannot be looked at does not stop the others.
        Err(Stop::Left(reason)) => {
            outcome.reason = Some(reason);
            return Ok((outcome, [None, None]));
        }
        Err(stop) => return Err(stop),
    };
    let major = newest.filter(|newest| current.iter().any(|current| newest.is_major_from(current)));
    outcome.reason = if no_major { held } else { waits };
    Ok((outcome, [minor, major]))
}

/// What has been taken so far, and what is asked of the tool.
struct Trials<'job> {
    job: &'job Job<'job>,
    project: &'job dyn Project,
    network: &'job mut Network,
    exacts: &'job BTreeMap<String, Vec<Exact>>,
    taken: BTreeMap<String, Number>,
    /// Those that do not fit before anything moves, which are not a reason to refuse a version.
    peers: Option<BTreeSet<String>>,
    /// What has gone back before any exact version moves, which is looked at apart.
    back: BTreeSet<Back>,
    /// How many times the tool can still be asked.
    left: usize,
}

/// A version that does not fit, and why.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Refused {
    step: Step,
    reason: String,
    /// How many had been taken then: with more, it can fit.
    taken: usize,
}

impl Trials<'_> {
    /// Takes some versions with those before, all or none. Otherwise, it says why they do not fit.
    fn take(&mut self, steps: &[Step]) -> Result<Option<String>, Stop> {
        let Some(left) = self.left.checked_sub(1) else {
            return Ok(Some(NOT_TRIED.to_owned()));
        };
        self.left = left;
        let lockfile = self.project.lockfile()?;
        let manifests = self.manifests(&steps.iter().cloned().collect())?;
        let refusal = match self.project.apply(&manifests) {
            Ok(()) => self.refusal(steps)?,
            Err(Stop::Left(reason) | Stop::Failed(reason)) => Some(reason),
        };
        if refusal.is_some() {
            self.project.restore(&lockfile)?;
        } else {
            self.taken.extend(steps.iter().cloned());
        }
        Ok(refusal)
    }

    /// Why what the tool accepts is not taken.
    fn refusal(&mut self, steps: &[Step]) -> Result<Option<String>, Stop> {
        let after = read(self.job.file, &self.project.lockfile()?)?;
        let is_there = |(name, number): &&Step| {
            let numbers = after.versions.get(name).into_iter().flat_map(|versions| &versions.numbers);
            numbers.filter_map(|version| Number::without_build(version)).any(|there| there == *number)
        };
        if let Some((name, number)) = steps.iter().find(|step| !is_there(step)) {
            return Ok(Some(format!("the lockfile does not take {name} {number}")));
        }
        let back = steps_back(self.job.before, &after);
        if let Some(back) = back.difference(&self.back).next() {
            return Ok(Some(format!("it takes {} back from {} to {}", back.name, back.from, back.to)));
        }
        let registry = registry(self.job.file).expect("it has been read");
        if let Some(reason) = lost_fix(self.job.before, &after, registry, self.network)? {
            return Ok(Some(reason));
        }
        let (Some(before), Some(now)) = (&self.peers, self.project.peers()) else { return Ok(None) };
        let new: Vec<_> = now.difference(before).cloned().collect();
        Ok((!new.is_empty()).then(|| format!("its peers do not fit: {}", new.join(", "))))
    }

    /// Takes as many as it can, by halves, in the order of their names, which leaves near those that go together.
    fn halve(&mut self, steps: Vec<Step>) -> Result<Vec<Refused>, Stop> {
        let mut pending = vec![steps];
        let mut refused = Vec::new();
        while let Some(mut steps) = pending.pop() {
            if steps.is_empty() {
                continue;
            }
            let Some(reason) = self.take(&steps)? else { continue };
            if steps.len() == 1 || self.left == 0 {
                let taken = self.taken.len();
                let reason = if steps.len() == 1 { reason } else { NOT_TRIED.to_owned() };
                refused.extend(steps.into_iter().map(|step| Refused { step, reason: reason.clone(), taken }));
            } else {
                let second = steps.split_off(steps.len() / 2);
                pending.extend([second, steps]);
            }
        }
        refused.sort();
        Ok(refused)
    }

    /// Tries again those that do not fit alone, with the others of their family and with what has been taken since, and
    /// says why the rest stays.
    fn take_families(
        &mut self,
        refused: Vec<Refused>,
        outcomes: &mut BTreeMap<String, Outcome>,
        are_majors: bool,
    ) -> Result<(), Stop> {
        let mut families: BTreeMap<String, Vec<Refused>> = BTreeMap::new();
        for refused in refused {
            families.entry(family(&refused.step.0).to_owned()).or_default().push(refused);
        }
        for family in families.into_values() {
            let steps: Vec<Step> = family.iter().map(|refused| refused.step.clone()).collect();
            let can_fit = steps.len() > 1 || family[0].taken < self.taken.len();
            let fits = can_fit && self.take(&steps)?.is_none();
            for Refused { step: (name, number), reason, .. } in family {
                let outcome = outcomes.entry(name.clone()).or_default();
                if !fits {
                    outcome.reason = Some(format!("{number} does not fit: {reason}"));
                } else if are_majors {
                    let others = steps.iter().map(|(other, _)| other.clone()).filter(|other| *other != name);
                    outcome.together = others.collect();
                }
            }
        }
        Ok(())
    }

    /// The manifests with what has been taken and with some more.
    fn manifests(&self, steps: &BTreeMap<String, Number>) -> Result<HashMap<String, String>, Stop> {
        let mut edits: HashMap<&str, Edits> = HashMap::new();
        for (name, number) in self.taken.iter().filter(|(name, _)| !steps.contains_key(*name)).chain(steps) {
            for Exact { file, bytes, .. } in &self.exacts[name] {
                edits.entry(file).or_default().insert(bytes.start, (bytes.end, number.to_string()));
            }
        }
        let manifest = |(file, edits): (&str, Edits)| Ok((file.to_owned(), edited(&self.job.read(file)?, &edits)));
        edits.into_iter().map(manifest).collect()
    }
}

/// What the names of packages that go together start with: their scope, or their first word.
fn family(name: &str) -> &str {
    let end = if name.starts_with('@') { name.find('/') } else { name.find(['-', '_', '.']) };
    &name[..end.unwrap_or(name.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_is_a_scope_or_a_first_word() {
        for (name, of) in [
            ("@acme/a-b", "@acme"),
            ("serde_json", "serde"),
            ("serde", "serde"),
            ("react-dom", "react"),
            ("leaflet", "leaflet"),
        ] {
            assert_eq!(family(name), of);
        }
    }
}
