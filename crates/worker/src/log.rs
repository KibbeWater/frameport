//! Attempt logs without private details.

use crate::{blocking, ledger::Key};
use frameport_core::Error;
use frameport_store::{Db, LogRole};
use regex::{Captures, Regex, RegexBuilder};
use serde_json::Value;
use std::{net::Ipv6Addr, path::PathBuf, sync::Arc};

const MAX_LINE: usize = 4096;
/// Text kept in memory before it goes to the database.
const BUFFER: usize = 64 * 1024;

/// Removes paths, account data, credentials and network addresses from text.
/// When in doubt it removes too much.
pub struct Sanitizer {
    rules: Vec<(Regex, &'static str)>,
    ipv6: Regex,
}

fn regex(pattern: &str) -> Regex {
    RegexBuilder::new(pattern).case_insensitive(true).build().expect("the pattern is valid")
}

impl Sanitizer {
    /// `paths` and `words` belong to this machine, such as the home directory
    /// and the user name.
    pub fn new(paths: &[PathBuf], words: &[String]) -> Self {
        let mut rules = vec![
            // Terminal colors, then any other control character.
            (regex(r"\x1b\[[0-9;?]*[a-z]"), ""),
            (regex(r"[\x00-\x08\x0a-\x1f\x7f]"), " "),
        ];
        // Known paths go first, because they may contain spaces.
        for path in paths {
            let text = path.to_string_lossy();
            if text.len() < 4 {
                continue;
            }
            let forms = [text.to_string(), text.replace('\\', "\\\\"), text.replace('\\', "/")];
            let forms = forms.map(|f| regex::escape(&f)).join("|");
            rules.push((regex(&format!(r#"(?:{forms})[^\s"'<>|:;,)\]]*"#)), "<path>"));
        }
        rules.extend([
            (regex(r"\bfile:/+[^\s]+"), "<path>"),
            // Folder names may contain spaces, the last part may not.
            (regex(r#"\b[a-z]:[\\/](?:[^\\/:*?"<>|]+[\\/]+)*[^\s\\/:*?"<>|]*"#), "<path>"),
            (regex(r#"\\\\[^\s\\/"]+\\[^\s"]*"#), "<path>"),
            (
                regex(
                    r#"(^|[\s"'=(\[{,:;<>])(?:~|/users|/home|/[^\s/"'<>|:;,)\]}]+)/[^\s"'<>|:;,)\]}]*"#,
                ),
                "$1<path>",
            ),
            (regex(r"\beyj[\w-]+\.[\w-]+(?:\.[\w-]*)?"), "<redacted>"),
            (regex(r"\b(bearer|basic)\s+[\w.~+/=-]{6,}"), "$1 <redacted>"),
            (regex(r"(--(?:accesstoken|username|uuid|xuid|clientid|session)[=\s]+)\S+"), "$1<redacted>"),
            (
                regex(
                    r#"\b([\w-]*(?:token|password|passwd|secret|authorization|api[_-]?key|session[_ -]?id|xuid|username))\b("?\s*(?:[:=]|\bis\b)\s*"?)[^\s",;)]+"#,
                ),
                "$1$2<redacted>",
            ),
            (regex(r"(setting user:\s*)\S+"), "$1<redacted>"),
            (regex(r"\b[\w.+-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)*\.[a-z]{2,}\b"), "<email>"),
            (regex(r"\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b"), "<id>"),
            (regex(r"\b[0-9a-f]{32}\b"), "<id>"),
            (regex(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b(?::\d+)?"), "<address>"),
        ]);
        for word in words.iter().filter(|w| w.chars().count() > 1) {
            let edge = |c: Option<char>| if c.is_some_and(|c| c.is_alphanumeric()) { r"\b" } else { "" };
            let (start, end) = (edge(word.chars().next()), edge(word.chars().last()));
            rules.push((regex(&format!("{start}{}{end}", regex::escape(word))), "<private>"));
        }
        Self { rules, ipv6: regex(r"[0-9a-f:]*:[0-9a-f]*:[0-9a-f:.]*(?:%\w+)?") }
    }

    /// Knows the current user in addition to `paths` and `words`.
    pub fn for_this_user(mut paths: Vec<PathBuf>, words: &[String]) -> Self {
        let mut words = words.to_vec();
        if let Some(home) = std::env::home_dir() {
            words.extend(home.file_name().map(|n| n.to_string_lossy().into_owned()));
            paths.push(home);
        }
        words.extend(["USER", "USERNAME", "COMPUTERNAME"].iter().filter_map(|v| std::env::var(v).ok()));
        // A path inside another one has to be replaced first.
        paths.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
        Self::new(&paths, &words)
    }

    /// Cleans one line.
    pub fn clean(&self, line: &str) -> String {
        let mut text = line[..line.floor_char_boundary(MAX_LINE)].to_owned();
        for (rule, replacement) in &self.rules {
            if rule.is_match(&text) {
                text = rule.replace_all(&text, *replacement).into_owned();
            }
        }
        let address = |found: &Captures| {
            let whole = &found[0];
            let bare = whole.split('%').next().unwrap_or(whole).trim_end_matches('.');
            // The end of `service::add` would be an address on its own.
            let range = found.get_match().range();
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            let in_word =
                word(text[..range.start].chars().next_back()) || word(text[range.end..].chars().next());
            // Times such as 12:30:05 look similar but are not addresses.
            if !in_word && bare.len() > 2 && bare.parse::<Ipv6Addr>().is_ok() {
                "<address>".into()
            } else {
                whole.to_owned()
            }
        };
        self.ipv6.replace_all(&text, address).into_owned()
    }

    pub fn clean_error(&self, mut e: Error) -> Error {
        e.message = self.clean(&e.message);
        e.required = e.required.map(|v| self.clean(&v));
        e.available = e.available.map(|v| self.clean(&v));
        if let Some(details) = &mut e.details {
            self.clean_json(details);
        }
        e
    }

    fn clean_json(&self, value: &mut Value) {
        match value {
            Value::String(s) => *s = self.clean(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.clean_json(v)),
            Value::Object(fields) => fields.values_mut().for_each(|v| self.clean_json(v)),
            _ => {}
        }
    }
}

/// Collects lines of one attempt and writes them in batches. The store limits
/// the total size and drops the oldest text first.
pub struct JobLog {
    db: Db,
    key: Key,
    sanitizer: Arc<Sanitizer>,
    buffer: String,
}

impl JobLog {
    pub fn new(db: Db, key: Key, sanitizer: Arc<Sanitizer>) -> Self {
        Self { db, key, sanitizer, buffer: String::new() }
    }

    pub fn line(&mut self, text: &str) {
        for line in text.lines() {
            self.buffer.push_str(&self.sanitizer.clean(line));
            self.buffer.push('\n');
        }
    }

    pub fn is_full(&self) -> bool {
        self.buffer.len() >= BUFFER
    }

    /// A log that cannot be written must not stop a render.
    pub async fn flush(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let (db, (job, attempt), text) =
            (self.db.clone(), self.key.clone(), std::mem::take(&mut self.buffer));
        if let Err(e) = blocking(move || db.append_log(LogRole::Worker, &job, attempt, &text)).await {
            tracing::warn!(code = ?e.code, "could not write a job log");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(line: &str) -> String {
        let paths = [PathBuf::from(r"C:\Users\Alex Example"), PathBuf::from("/Volumes/My Disk/data")];
        Sanitizer::new(&paths, &["alexexample".into()]).clean(line)
    }

    #[test]
    fn private_details_are_removed() {
        for (line, expected) in [
            ("open /Users/someone/Library/x.log failed", "open <path> failed"),
            ("home is /home/someone", "home is <path>"),
            ("(/opt/games/a.jar:12)", "(<path>:12)"),
            ("path=/Volumes/My Disk/data/jobs/1/out.mp4, ok", "path=<path>, ok"),
            (r"load C:\Users\Alex Example\AppData\a.jar now", "load <path> now"),
            (r"load D:\Some Games\Folder One\a.jar now", "load <path> now"),
            (r#"{"p":"C:\\Users\\Alex Example\\a.txt"}"#, r#"{"p":"<path>"}"#),
            ("C:/Users/Alex Example/a.txt", "<path>"),
            (r"\\server\share\file.txt", "<path>"),
            ("jar:file:/tmp/some/mod.jar!/x", "jar:<path>"),
            ("Setting user: PlayerOne", "Setting user: <redacted>"),
            ("--username PlayerOne --width 5", "--username <redacted> --width 5"),
            ("--accessToken abc.def", "--accessToken <redacted>"),
            (r#""access_token": "abcdef""#, r#""access_token": "<redacted>""#),
            ("Authorization: Bearer abcdef123", "Authorization: <redacted> <redacted>"),
            ("(Session ID is token:abc:def)", "(Session ID is <redacted>)"),
            ("jwt eyJhbGciOi.eyJzdWIi.c2ln", "jwt <redacted>"),
            ("Connecting to 192.168.1.20:25565", "Connecting to <address>"),
            ("peer [fe80::1c2d:3e4f] and ::1", "peer [<address>] and <address>"),
            ("uuid 069a79f4-44e9-4726-a5be-fca90e38aaf5", "uuid <id>"),
            ("uuid 069a79f444e94726a5befca90e38aaf5", "uuid <id>"),
            ("mail someone@example.com", "mail <email>"),
            ("Hello AlexExample!", "Hello <private>!"),
            ("\u{1b}[31mred\u{1b}[0m", "red"),
        ] {
            assert_eq!(clean(line), expected, "{line}");
        }
    }

    #[test]
    fn useful_text_survives() {
        for line in [
            "[12:30:05] [Render thread/INFO]: Loading 12 mods: sodium 0.9.1+mc26.3",
            "net/minecraft/client/Minecraft.run:120",
            "minecraft:textures/block/stone.png 1/2 done",
            "https://example.com/docs/page",
            "Object b3:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "sodium@0.9.1 at 59.94 fps",
            "INFO frameport_service::scheduler: delivered, then service::add and a::b_c",
        ] {
            assert_eq!(clean(line), line);
        }
        assert_eq!(clean(&"é".repeat(MAX_LINE)).len(), MAX_LINE);
    }

    #[test]
    fn errors_are_cleaned_everywhere() {
        let e = Error::internal("no /a/b/c").with_details(serde_json::json!({"files": ["/a/b/c", 1]}));
        let e = Sanitizer::new(&[], &[]).clean_error(e);
        assert_eq!(e.message, "no <path>");
        assert_eq!(e.details.unwrap(), serde_json::json!({"files": ["<path>", 1]}));
    }
}
