//! Fabric version ordering and predicates.
//!
//! Fabric extends Semantic Versioning: any number of components, missing ones
//! count as zero, and versions that do not parse only support equality.

use std::{cmp::Ordering, fmt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Version {
    Semantic { components: Vec<u32>, pre: Option<String>, build: Option<String> },
    Other(String),
}

impl Version {
    pub fn parse(text: &str) -> Self {
        Self::semantic(text).unwrap_or_else(|| Self::Other(text.to_owned()))
    }

    fn semantic(text: &str) -> Option<Self> {
        let (rest, build) = split_once_owned(text, '+');
        let (numbers, pre) = split_once_owned(rest, '-');
        let valid_part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if pre.as_deref().is_some_and(|p| !p.is_empty() && !p.split('.').all(valid_part)) {
            return None;
        }
        let components = numbers
            .split('.')
            .map(|c| c.parse::<i32>().ok().and_then(|n| u32::try_from(n).ok()))
            .collect::<Option<Vec<_>>>()?;
        Some(Self::Semantic { components, pre, build })
    }

    fn component(&self, index: usize) -> u32 {
        match self {
            Self::Semantic { components, .. } => components.get(index).copied().unwrap_or(0),
            Self::Other(_) => 0,
        }
    }

    /// `None` when either side is not a semantic version.
    pub fn compare(&self, other: &Self) -> Option<Ordering> {
        let (
            Self::Semantic { components: a, pre: pre_a, .. },
            Self::Semantic { components: b, pre: pre_b, .. },
        ) = (self, other)
        else {
            return None;
        };
        let numbers = (0..a.len().max(b.len()))
            .map(|i| self.component(i).cmp(&other.component(i)))
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal);
        Some(numbers.then_with(|| match (pre_a, pre_b) {
            (Some(a), Some(b)) => compare_pre(a, b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Other(text) => f.write_str(text),
            Self::Semantic { components, pre, build } => {
                let numbers: Vec<_> = components.iter().map(u32::to_string).collect();
                f.write_str(&numbers.join("."))?;
                if let Some(pre) = pre {
                    write!(f, "-{pre}")?;
                }
                if let Some(build) = build {
                    write!(f, "+{build}")?;
                }
                Ok(())
            }
        }
    }
}

fn split_once_owned(text: &str, at: char) -> (&str, Option<String>) {
    match text.split_once(at) {
        Some((head, tail)) => (head, Some(tail.to_owned())),
        None => (text, None),
    }
}

fn compare_pre(a: &str, b: &str) -> Ordering {
    let is_number =
        |s: &str| s == "0" || (!s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty());
    let mut left = a.split('.').filter(|s| !s.is_empty());
    let mut right = b.split('.').filter(|s| !s.is_empty());
    loop {
        let (x, y) = match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => (x, y),
        };
        let order = match (is_number(x), is_number(y)) {
            (true, true) => x.len().cmp(&y.len()).then_with(|| x.cmp(y)),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => x.cmp(y),
        };
        if order.is_ne() {
            return order;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    GreaterEqual,
    LessEqual,
    Greater,
    Less,
    Equal,
    SameMinor,
    SameMajor,
}

/// Terms separated by spaces. Every term has to match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Predicate(Vec<(Op, Version)>);

impl Predicate {
    pub fn parse(text: &str) -> Result<Self, String> {
        // Two-character operators first, so `>=` is not read as `>`.
        const OPS: [(&str, Op); 7] = [
            (">=", Op::GreaterEqual),
            ("<=", Op::LessEqual),
            (">", Op::Greater),
            ("<", Op::Less),
            ("=", Op::Equal),
            ("~", Op::SameMinor),
            ("^", Op::SameMajor),
        ];
        let mut terms = Vec::new();
        for term in text.split(' ').map(str::trim).filter(|t| !t.is_empty() && *t != "*") {
            let (op, rest) = OPS
                .iter()
                .find_map(|(token, op)| term.strip_prefix(token).map(|rest| (*op, rest)))
                .unwrap_or((Op::Equal, term));
            if let Some(numbers) = wildcard(rest)? {
                if op != Op::Equal {
                    return Err(format!("'{term}' combines a wildcard with a comparison."));
                }
                // An empty pre-release sorts below every other build of the version.
                let bound = |components: Vec<u32>| Version::Semantic {
                    components,
                    pre: Some(String::new()),
                    build: None,
                };
                let mut upper = numbers.clone();
                let last = upper.last_mut().expect("a wildcard follows at least one number");
                *last = last.saturating_add(1);
                terms.push((Op::GreaterEqual, bound(numbers)));
                terms.push((Op::Less, bound(upper)));
                continue;
            }
            let version = Version::parse(rest);
            let op = match (&version, op) {
                (Version::Other(_), Op::Greater | Op::Less) => {
                    return Err(format!("'{term}' needs a semantic version."));
                }
                (Version::Other(_), _) => Op::Equal,
                (_, op) => op,
            };
            terms.push((op, version));
        }
        Ok(Self(terms))
    }

    pub fn matches(&self, version: &Version) -> bool {
        self.0.iter().all(|(op, reference)| {
            let Some(order) = version.compare(reference) else {
                return !matches!(op, Op::Greater | Op::Less) && version.to_string() == reference.to_string();
            };
            let same = |count: usize| (0..count).all(|i| version.component(i) == reference.component(i));
            match op {
                Op::GreaterEqual => order.is_ge(),
                Op::LessEqual => order.is_le(),
                Op::Greater => order.is_gt(),
                Op::Less => order.is_lt(),
                Op::Equal => order.is_eq(),
                Op::SameMinor => order.is_ge() && same(2),
                Op::SameMajor => order.is_ge() && same(1),
            }
        })
    }
}

/// The numbers before the first wildcard, or `None` if there is no wildcard.
fn wildcard(text: &str) -> Result<Option<Vec<u32>>, String> {
    let is_wild = |c: &str| matches!(c, "x" | "X" | "*");
    let base = text.split('+').next().unwrap_or(text);
    let parts: Vec<_> = base.split('.').collect();
    let Some(first) = parts.iter().position(|p| is_wild(p)) else { return Ok(None) };
    if first == 0 || !parts[first..].iter().all(|p| is_wild(p)) {
        return Err(format!("'{text}' is not a valid version range."));
    }
    parts[..first]
        .iter()
        .map(|p| p.parse().map_err(|_| format!("'{text}' is not a valid version range.")))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// Fabric's own name for a Minecraft version, for example `26.3-rc-1` becomes
/// `26.3-rc.1`. `None` for weekly snapshots and other names that do not say
/// which release they lead up to.
pub fn minecraft(name: &str) -> Option<Version> {
    let (release, tag) = match name.split_once('-') {
        Some((release, tag)) => (release, Some(tag)),
        None => (name, None),
    };
    let parts: Vec<_> = release.split('.').collect();
    if !(2..=3).contains(&parts.len()) || !parts.iter().all(|p| is_digits(p)) {
        return None;
    }
    let normalized = match tag {
        None => release.to_owned(),
        Some(tag) => {
            let dated = parts[0].len() == 2;
            let (kind, number) = if dated {
                let (kind, number) = tag.split_once('-')?;
                let kind = match kind {
                    "snapshot" => "alpha",
                    "pre" | "rc" => kind,
                    _ => return None,
                };
                (kind, number)
            } else if let Some(number) = tag.strip_prefix("pre") {
                ("beta", number)
            } else {
                ("rc", tag.strip_prefix("rc")?)
            };
            is_digits(number).then(|| format!("{release}-{kind}.{number}"))?
        }
    };
    Version::semantic(&normalized)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(predicate: &str, version: &str) -> bool {
        Predicate::parse(predicate).unwrap().matches(&Version::parse(version))
    }

    #[test]
    fn ordering() {
        let ordered = [
            "1.0-",
            "1.0-alpha",
            "1.0-alpha.1",
            "1.0-alpha.2",
            "1.0-alpha.10",
            "1.0-alpha.beta",
            "1.0-rc.1",
            "1.0",
            "1.0.0.1",
            "1.0.1",
            "1.10",
        ];
        for pair in ordered.windows(2) {
            let (a, b) = (Version::parse(pair[0]), Version::parse(pair[1]));
            assert_eq!(a.compare(&b), Some(Ordering::Less), "{pair:?}");
            assert_eq!(b.compare(&a), Some(Ordering::Greater), "{pair:?}");
        }
        assert_eq!(Version::parse("26.1").compare(&Version::parse("26.1.0+x")), Some(Ordering::Equal));
    }

    #[test]
    fn predicates() {
        for (predicate, version, expected) in [
            ("*", "anything", true),
            ("", "1", true),
            (">=0.19.5", "0.19.5", true),
            (">=0.19.5", "0.19.4", false),
            (">=26.3 <26.4", "26.3.1", true),
            (">=26.3 <26.4", "26.4", false),
            (">=26.3", "26.3-rc.1", false),
            (">=26.3-", "26.3-rc.1", true),
            ("~1.2.3", "1.2.9", true),
            ("~1.2.3", "1.3.0", false),
            ("^1.2.3", "1.9", true),
            ("^1.2.3", "2.0", false),
            ("^1.2.3", "1.2.2", false),
            ("26.3.x", "26.3.7", true),
            ("26.3.x", "26.3-rc.1", true),
            ("26.3.x", "26.4", false),
            ("1.x", "1.99", true),
            ("4294967295.x", "1", false),
            ("1.2.3.x", "1.2.3.4", true),
            ("1.2.3.x", "1.2.4", false),
            ("1.2.3", "1.2.3+build", true),
            ("custom", "custom", true),
            (">=custom", "other", false),
            ("<2", "custom", false),
        ] {
            assert_eq!(check(predicate, version), expected, "{predicate} against {version}");
        }
        for bad in ["x", ">1.x", "1.x.2", ">custom"] {
            assert!(Predicate::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn minecraft_names() {
        for (name, expected) in [
            ("26.3", "26.3"),
            ("26.3-snapshot-4", "26.3-alpha.4"),
            ("26.3-pre-1", "26.3-pre.1"),
            ("26.3-rc-2", "26.3-rc.2"),
            ("1.21.11", "1.21.11"),
            ("1.21.11-pre3", "1.21.11-beta.3"),
            ("1.21.11-rc1", "1.21.11-rc.1"),
        ] {
            assert_eq!(minecraft(name).unwrap().to_string(), expected);
        }
        for bad in ["25w41a", "", "26", "latest", "26.3-beta-1", "26.3-rc-"] {
            assert!(minecraft(bad).is_none(), "{bad}");
        }
    }
}
