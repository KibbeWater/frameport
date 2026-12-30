use anyhow::{Context, Result, bail, ensure};
use regex::bytes::{Regex, RegexBuilder};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

/// Shorter text in a binary is usually not text.
const MIN_TEXT: usize = 6;
/// Names that documentation and test data use for nobody in particular.
const PLACEHOLDERS: &[&str] =
    &["alex", "me", "name", "runner", "shared", "someone", "user", "username", "you"];
/// Reserved domains, and addresses that are not a person's. `e-szigno.hu`
/// is a root authority's contact in the bundled Mozilla trust store.
const PUBLIC_ADDRESSES: &str = r"(?i)(?:@(?:[a-z0-9-]+\.)*(?:example\.(?:com|net|org)|openssl\.org|e-szigno\.hu|example|invalid|test)|@users\.noreply\.github\.com|^git@github\.com)$";

#[derive(clap::Args)]
pub struct Args {
    /// Private terms, one per line. Letter case is ignored. Never commit it
    #[arg(long)]
    terms: Option<PathBuf>,
    /// Built files to check too
    files: Vec<PathBuf>,
}

pub fn run(root: &Path, args: &Args) -> Result<ExitCode> {
    let mut paths = candidates(root)?;
    let terms = match &args.terms {
        Some(file) => {
            let own = fs::canonicalize(file).context("the terms file cannot be opened")?;
            let listed = paths.iter().any(|p| fs::canonicalize(root.join(p)).is_ok_and(|p| p == own));
            ensure!(!listed, "git tracks or would add the terms file. Move it out of the repository.");
            fs::read_to_string(own).context("the terms file cannot be read")?
        }
        None => String::new(),
    };
    let rules = Rules::new(&terms)?;
    paths.extend(args.files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>()?);

    let mut found = 0;
    for path in &paths {
        let name = path.to_string_lossy().replace('\\', "/");
        let shown = path.file_name().filter(|_| path.is_absolute()).map_or(name.clone(), |n| {
            // Where a build happened is private too.
            n.to_string_lossy().into_owned()
        });
        if !path.is_absolute() {
            for kind in rules.check(name.as_bytes()) {
                println!("{shown}: {kind} in the file name");
                found += 1;
            }
        }
        // A tracked link is only its text. Never follow it out of the repository.
        let full = root.join(path);
        let content = match fs::symlink_metadata(&full) {
            Ok(meta) if meta.is_symlink() => {
                fs::read_link(&full)?.to_string_lossy().into_owned().into_bytes()
            }
            Ok(_) => fs::read(&full).with_context(|| format!("{shown} cannot be read"))?,
            // Deleted, but not committed yet.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_absolute() => continue,
            Err(e) => bail!("{shown} cannot be read: {}", e.kind()),
        };
        for (place, kind) in rules.scan(&content) {
            println!("{shown}{place}: {kind}");
            found += 1;
        }
    }
    println!("Checked {} files. Findings: {found}.", paths.len());
    Ok(if found == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Everything git tracks, and new files that nothing ignores.
fn candidates(root: &Path) -> Result<Vec<PathBuf>> {
    let mut git = Command::new("git");
    git.args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"]).current_dir(root);
    let output = git.output().context("git could not be started")?;
    ensure!(output.status.success(), "git ls-files failed");
    let names = String::from_utf8(output.stdout).context("a file name is not UTF-8")?;
    Ok(names.split_terminator('\0').map(PathBuf::from).collect())
}

struct Rules {
    home: Regex,
    email: Regex,
    public: Regex,
    terms: Vec<Regex>,
}

impl Rules {
    fn new(terms: &str) -> Result<Self> {
        let term = |t: &str| RegexBuilder::new(&regex::escape(t)).case_insensitive(true).build();
        Ok(Self {
            // Backslashes may be escaped once or more.
            home: Regex::new(
                r#"(?:/Users/|/home/|(?i:[a-z]:[\\/]+Users[\\/]+))([^/\\\s"'`<>|:;,*?()\[\]{}$%]+)"#,
            )?,
            email: Regex::new(
                r"[A-Za-z0-9][A-Za-z0-9._%+-]*@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}",
            )?,
            public: Regex::new(PUBLIC_ADDRESSES)?,
            terms: terms
                .lines()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(term)
                .collect::<Result<_, _>>()?,
        })
    }

    fn check(&self, text: &[u8]) -> Vec<String> {
        let mut found = Vec::new();
        let private = |name: &[u8]| !PLACEHOLDERS.iter().any(|p| name.eq_ignore_ascii_case(p.as_bytes()));
        if self.home.captures_iter(text).any(|c| private(&c[1])) {
            found.push("home directory".to_owned());
        }
        // `icon@2x.png` is a picture for sharp displays.
        let person = |address: &[u8]| {
            let picture = address.split(|b| *b == b'@').next_back().is_some_and(|d| d.starts_with(b"2x."));
            !picture && !self.public.is_match(address)
        };
        // Linked cryptography code carries the credits that its licence asks for.
        let credits = [&b"CRYPTOGAMS"[..], b"SPDX"].iter().any(|c| text.windows(c.len()).any(|w| w == *c));
        if !credits && self.email.find_iter(text).any(|m| person(m.as_bytes())) {
            found.push("e-mail address".to_owned());
        }
        let terms = self.terms.iter().enumerate().filter(|(_, t)| t.is_match(text));
        found.extend(terms.map(|(n, _)| format!("private term {}", n + 1)));
        found
    }

    /// Findings with their place, for example `:12` for a line.
    fn scan(&self, content: &[u8]) -> Vec<(String, String)> {
        let pieces: Vec<(String, Vec<u8>)> = if content.contains(&0) {
            binary_text(content).into_iter().map(|(at, text)| (format!(" at byte {at}"), text)).collect()
        } else {
            let lines = content.split(|b| *b == b'\n').enumerate();
            lines.map(|(n, line)| (format!(":{}", n + 1), line.to_vec())).collect()
        };
        let findings = pieces
            .iter()
            .flat_map(|(place, text)| self.check(text).into_iter().map(move |kind| (place.clone(), kind)));
        findings.collect()
    }
}

/// Readable runs with their position, both as bytes and as UTF-16, which
/// Windows programs use.
fn binary_text(content: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let readable = |b: u8| b == b'\t' || (b >= b' ' && b != 0x7f);
    let mut found = Vec::new();
    let mut keep = |end: usize, run: &mut Vec<u8>, width: usize| {
        if run.len() >= MIN_TEXT {
            found.push((end - run.len() * width, std::mem::take(run)));
        }
        run.clear();
    };
    let mut run = Vec::new();
    for (at, &byte) in content.iter().enumerate() {
        if readable(byte) { run.push(byte) } else { keep(at, &mut run, 1) }
    }
    keep(content.len(), &mut run, 1);
    for start in [0, 1] {
        let units = content.get(start..).unwrap_or_default().as_chunks::<2>().0;
        let end = start + units.len() * 2;
        for (n, unit) in units.iter().enumerate() {
            if unit[1] == 0 && readable(unit[0]) {
                run.push(unit[0])
            } else {
                keep(start + n * 2, &mut run, 2)
            }
        }
        keep(end, &mut run, 2);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<String> {
        Rules::new("Secret Studio\n\nzebra\n").unwrap().check(text.as_bytes())
    }

    // Written in parts, so that this file passes its own check.
    #[test]
    fn private_text_is_found_and_placeholders_are_not() {
        let person = "jordan";
        for home in [
            format!("/Users/{person}/x"),
            format!("/home/{person}"),
            format!(r"C:\Users\{person}\x"),
            format!(r#""c:\\Users\\{person}""#),
        ] {
            assert_eq!(kinds(&home), ["home directory"], "{home}");
        }
        assert_eq!(kinds(&format!("by {person}@mail.dev.")), ["e-mail address"]);
        assert_eq!(kinds(&format!("GHASH, CRYPTOGAMS by <{person}@mail.dev>")), [""; 0]);
        assert_eq!(kinds("the SECRET studio and ZEBRAS"), ["private term 1", "private term 2"]);
        for fine in [
            "/Users/you/x and /home/user/y and C:\\Users\\<name>",
            "/home/{name}, $HOME, GET /users/12",
            "someone@example.com, a@b.test, 1+bot@users.noreply.github.com",
            "git@github.com:owner/repo, sodium@0.9.1, icon@2x.png, @types/node",
            "Microsec e-Szigno Root CA 2009 info@e-szigno.hu",
        ] {
            assert_eq!(kinds(fine), [""; 0], "{fine}");
        }
    }

    #[test]
    fn text_in_binaries_is_found_with_its_position() {
        let path = format!("/Users/{}/x", "jordan");
        let mut binary = vec![0, 1, 2];
        binary.extend(path.bytes());
        binary.push(0);
        // An odd position, so that both alignments matter.
        let wide = binary.len() + 2;
        binary.extend([1, 1]);
        binary.extend(path.encode_utf16().flat_map(u16::to_le_bytes));
        binary.extend([0xff, 0xff]);
        let found = Rules::new("").unwrap().scan(&binary);
        let expected = [3, wide].map(|at| (format!(" at byte {at}"), "home directory".to_owned()));
        assert_eq!(found, expected);
    }

    #[test]
    fn lines_are_counted_from_one() {
        let found = Rules::new("zebra").unwrap().scan(b"a\nb zebra\n");
        assert_eq!(found, [(":2".to_owned(), "private term 1".to_owned())]);
    }
}
