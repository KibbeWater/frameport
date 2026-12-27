//! Java `.properties` text, edited in place.

/// Keeps comments, order and unrelated entries exactly as they were.
#[derive(Clone, Debug, Default)]
pub struct Properties {
    lines: Vec<Line>,
}

#[derive(Clone, Debug)]
struct Line {
    raw: String,
    entry: Option<(String, String)>,
}

impl Properties {
    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n").replace('\r', "\n");
        let mut lines = Vec::new();
        let mut natural = text.split('\n').peekable();
        while let Some(first) = natural.next() {
            // The text after the final newline is not a line.
            if first.is_empty() && natural.peek().is_none() {
                break;
            }
            let content = first.trim_start_matches(is_space);
            if content.is_empty() || content.starts_with(['#', '!']) {
                lines.push(Line { raw: first.to_owned(), entry: None });
                continue;
            }
            let mut raw = first.to_owned();
            let mut logical = content.to_owned();
            while logical.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1 {
                logical.pop();
                let Some(next) = natural.next() else { break };
                raw.push('\n');
                raw.push_str(next);
                logical.push_str(next.trim_start_matches(is_space));
            }
            lines.push(Line { raw, entry: Some(split_entry(&logical)) });
        }
        Self { lines }
    }

    /// Entries in file order. A repeated key appears once, with its last value.
    pub fn entries(&self) -> Vec<(&str, &str)> {
        let mut out: Vec<(&str, &str)> = Vec::new();
        let mut at = std::collections::HashMap::new();
        for (key, value) in self.lines.iter().filter_map(|l| l.entry.as_ref()) {
            match at.get(key.as_str()) {
                Some(&i) => {
                    let slot: &mut (&str, &str) = &mut out[i];
                    slot.1 = value;
                }
                None => {
                    at.insert(key.as_str(), out.len());
                    out.push((key, value));
                }
            }
        }
        out
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines
            .iter()
            .rev()
            .filter_map(|l| l.entry.as_ref())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, key: &str, value: &str) {
        if self.get(key) == Some(value) {
            return;
        }
        let line = Line {
            raw: format!("{}={}", escape(key, true), escape(value, false)),
            entry: Some((key.to_owned(), value.to_owned())),
        };
        let is_key = |l: &Line| l.entry.as_ref().is_some_and(|(k, _)| k == key);
        match self.lines.iter().position(is_key) {
            Some(first) => {
                self.lines[first] = line;
                let mut index = 0;
                self.lines.retain(|l| {
                    index += 1;
                    index - 1 == first || !is_key(l)
                });
            }
            None => self.lines.push(line),
        }
    }
}

impl std::fmt::Display for Properties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.lines.iter().try_for_each(|l| writeln!(f, "{}", l.raw))
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{c}')
}

fn split_entry(logical: &str) -> (String, String) {
    let mut escaped = false;
    let end = logical
        .char_indices()
        .find(|&(_, c)| {
            let stop = !escaped && (is_space(c) || c == '=' || c == ':');
            escaped = c == '\\' && !escaped;
            stop
        })
        .map_or(logical.len(), |(i, _)| i);
    let rest = logical[end..].trim_start_matches(is_space);
    let rest = rest.strip_prefix(['=', ':']).unwrap_or(rest).trim_start_matches(is_space);
    (unescape(&logical[..end]), unescape(rest))
}

fn unescape(text: &str) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(text.len());
    let mut buffer = [0; 2];
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let c = match (c, if c == '\\' { chars.next() } else { None }) {
            ('\\', Some('t')) => '\t',
            ('\\', Some('n')) => '\n',
            ('\\', Some('r')) => '\r',
            ('\\', Some('f')) => '\u{c}',
            ('\\', Some('u')) => {
                let hex: String = chars.clone().take(4).collect();
                match u16::from_str_radix(&hex, 16) {
                    Ok(unit) if hex.len() == 4 => {
                        units.push(unit);
                        chars.nth(3);
                        continue;
                    }
                    _ => 'u',
                }
            }
            ('\\', Some(other)) => other,
            ('\\', None) => continue,
            (c, _) => c,
        };
        units.extend_from_slice(c.encode_utf16(&mut buffer));
    }
    String::from_utf16_lossy(&units)
}

/// Java reads these files as ISO-8859-1, so everything else is escaped.
fn escape(text: &str, key: bool) -> String {
    let mut out = String::new();
    let mut leading = true;
    for c in text.chars() {
        match c {
            ' ' if key || leading => out.push_str("\\ "),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{c}' => out.push_str("\\f"),
            '=' | ':' | '#' | '!' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            _ => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04X}"));
                }
            }
        }
        leading &= c == ' ';
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_java_syntax() {
        let p = Properties::parse(
            "# note \\\na = 1\nb:2\nc 3\nlist = one \\\n   two\\\n three\r\nd\\=e=f\\u00e9\n\nempty=\na=9",
        );
        assert_eq!(
            p.entries(),
            [("a", "9"), ("b", "2"), ("c", "3"), ("list", "one twothree"), ("d=e", "fé"), ("empty", "")]
        );
    }

    #[test]
    fn edits_only_the_named_entry() {
        let mut p = Properties::parse("#date\nkeep = \\\n  this\nshaderPack=old\nz=1\nshaderPack=older\n");
        p.set("shaderPack", "Päck: v1.zip");
        p.set("new key", " x");
        let text = p.to_string();
        assert_eq!(text, "#date\nkeep = \\\n  this\nshaderPack=P\\u00E4ck\\: v1.zip\nz=1\nnew\\ key=\\ x\n");
        let again = Properties::parse(&text);
        assert_eq!(again.get("shaderPack"), Some("Päck: v1.zip"));
        assert_eq!(again.get("new key"), Some(" x"));
    }
}
