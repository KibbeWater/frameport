//! Option declarations inside GLSL source, read the way Iris reads them.

/// `const` declarations that Iris lets a user change. Others are fixed.
const CONST_OPTIONS: &[&str] = &[
    "shadowMapResolution",
    "shadowDistance",
    "voxelDistance",
    "shadowDistanceRenderMul",
    "entityShadowDistanceMul",
    "shadowIntervalSize",
    "generateShadowMipmap",
    "generateShadowColorMipmap",
    "shadowHardwareFiltering",
    "shadowtex0Mipmap",
    "shadowtexMipmap",
    "shadowtex1Mipmap",
    "shadowtex0Nearest",
    "shadowtexNearest",
    "shadow0MinMagNearest",
    "shadowtex1Nearest",
    "shadow1MinMagNearest",
    "wetnessHalflife",
    "drynessHalflife",
    "eyeBrightnessHalflife",
    "centerDepthHalflife",
    "sunPathRotation",
    "ambientOcclusionLevel",
    "superSamplingLevel",
    "noiseTextureResolution",
];

fn is_const_option(name: &str) -> bool {
    let numbered = |prefix: &str, suffixes: &[&str]| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix(|c| matches!(c, '0'..='7')))
            .is_some_and(|rest| suffixes.contains(&rest))
    };
    let buffer = ["Mipmap", "Nearest", "MinMagNearest"];
    CONST_OPTIONS.contains(&name)
        || numbered("shadowcolor", &buffer)
        || numbered("shadowColor", &buffer)
        || numbered("shadowHardwareFiltering", &[""])
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Declaration {
    /// On or off. A `#define` also has to be tested somewhere to count.
    Toggle {
        name: String,
        default: bool,
        define: bool,
    },
    Choice {
        name: String,
        default: String,
        values: Vec<String>,
    },
}

#[derive(Debug, PartialEq)]
pub(super) enum Line {
    Include(String),
    /// `#ifdef` or `#ifndef` with this name.
    Test(String),
    Declaration(Declaration),
}

pub(super) fn read_line(line: &str) -> Option<Line> {
    let line = line.trim();
    if let Some(target) = line.strip_prefix("#include") {
        let target = target.trim();
        let target = target.strip_prefix('"').unwrap_or(target);
        return Some(Line::Include(target.strip_suffix('"').unwrap_or(target).to_owned()));
    }
    if let Some(rest) = line.strip_prefix("#ifdef").or_else(|| line.strip_prefix("#ifndef")) {
        let mut text = Cursor(rest);
        let name = text.space().then(|| text.word()).flatten()?;
        text.space();
        return text.0.is_empty().then(|| Line::Test(name.to_owned()));
    }
    let declaration = match line.strip_prefix("const") {
        Some(rest) => constant(rest),
        None if line.contains("#define") => define(line),
        None => None,
    };
    declaration.map(Line::Declaration)
}

fn constant(rest: &str) -> Option<Declaration> {
    let mut text = Cursor(rest);
    text.space().then_some(())?;
    let toggle = if text.take("int") || text.take("float") {
        false
    } else if text.take("bool") {
        true
    } else {
        return None;
    };
    text.space().then_some(())?;
    let name = text.word()?;
    text.space();
    text.take("=").then_some(())?;
    text.space();
    let value = text.value()?;
    text.space();
    text.take(";").then_some(())?;
    text.space();
    let comment = text.comment();
    if comment.is_none() && !text.0.is_empty() || !is_const_option(name) {
        return None;
    }
    if toggle {
        let default = value.parse().ok()?;
        return Some(Declaration::Toggle { name: name.to_owned(), default, define: false });
    }
    choice(name, value, comment?)
}

fn define(line: &str) -> Option<Declaration> {
    let mut text = Cursor(line);
    // A commented-out define is a toggle that is off by default.
    let commented = text.slashes();
    text.space();
    text.take("#define").then_some(())?;
    text.space().then_some(())?;
    let name = text.word()?;
    let spaced = text.space();
    if text.0.is_empty() || text.slashes() {
        return Some(Declaration::Toggle { name: name.to_owned(), default: !commented, define: true });
    }
    if !spaced || commented {
        return None;
    }
    let value = text.value()?;
    text.space();
    choice(name, value, text.comment()?)
}

fn choice(name: &str, default: &str, comment: &str) -> Option<Declaration> {
    let (_, list) = comment.split_once('[')?;
    let (list, _) = list.split_once(']')?;
    let mut values: Vec<String> = list.split(' ').filter(|v| !v.is_empty()).map(str::to_owned).collect();
    if !values.iter().any(|v| v == default) {
        values.push(default.to_owned());
    }
    Some(Declaration::Choice { name: name.to_owned(), default: default.to_owned(), values })
}

/// Text still to be read. The whole line was trimmed before.
struct Cursor<'a>(&'a str);

impl<'a> Cursor<'a> {
    fn take(&mut self, token: &str) -> bool {
        match self.0.strip_prefix(token) {
            Some(rest) => {
                self.0 = rest;
                true
            }
            None => false,
        }
    }

    fn space(&mut self) -> bool {
        let rest = self.0.trim_start();
        let found = rest.len() != self.0.len();
        self.0 = rest;
        found
    }

    fn slashes(&mut self) -> bool {
        if !self.0.starts_with("//") {
            return false;
        }
        self.0 = self.0.trim_start_matches('/');
        true
    }

    fn comment(&mut self) -> Option<&'a str> {
        self.slashes().then_some(self.0)
    }

    fn split(&mut self, at: usize) -> &'a str {
        let (head, tail) = self.0.split_at(at);
        self.0 = tail;
        head
    }

    fn word(&mut self) -> Option<&'a str> {
        let end = self.0.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(self.0.len());
        (end > 0).then(|| self.split(end))
    }

    /// A number such as `-0.5` or `1.0f`, or else a word.
    fn value(&mut self) -> Option<&'a str> {
        self.number().or_else(|| self.word())
    }

    fn number(&mut self) -> Option<&'a str> {
        let bytes = self.0.as_bytes();
        let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
        // Any one character may sit in front of a digit. Parsing decides later
        // whether the result is a number.
        let digits = (0..bytes.len()).find(|&i| !digit(i) && !digit(i + 1)).unwrap_or(bytes.len());
        let suffix = digits > 0 && digits + 1 < bytes.len() && matches!(bytes[digits], b'f' | b'F');
        self.0.get(..digits)?.parse::<f32>().ok()?;
        Some(self.split(digits + usize::from(suffix)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toggle(name: &str, default: bool, define: bool) -> Option<Line> {
        Some(Line::Declaration(Declaration::Toggle { name: name.into(), default, define }))
    }
    fn choice(name: &str, default: &str, values: &[&str]) -> Option<Line> {
        Some(Line::Declaration(Declaration::Choice {
            name: name.into(),
            default: default.into(),
            values: values.iter().map(|v| v.to_string()).collect(),
        }))
    }

    #[test]
    fn options() {
        assert_eq!(read_line("  #define BLOOM // Glow"), toggle("BLOOM", true, true));
        assert_eq!(read_line("//#define BLOOM"), toggle("BLOOM", false, true));
        assert_eq!(read_line("/// #define BLOOM//x"), toggle("BLOOM", false, true));
        assert_eq!(read_line("#define SIZE 2 // [1 2 3] Size"), choice("SIZE", "2", &["1", "2", "3"]));
        assert_eq!(
            read_line("#define SIZE -0.50 //[-1.0 0.5]"),
            choice("SIZE", "-0.50", &["-1.0", "0.5", "-0.50"])
        );
        assert_eq!(read_line("#define MODE high // [low high]"), choice("MODE", "high", &["low", "high"]));
        assert_eq!(
            read_line("const int shadowMapResolution = 2048; // [1024 2048]"),
            choice("shadowMapResolution", "2048", &["1024", "2048"])
        );
        assert_eq!(read_line("const float sunPathRotation = -40.0f;//[-40.0f 0.0]"), {
            choice("sunPathRotation", "-40.0f", &["-40.0f", "0.0"])
        });
        assert_eq!(
            read_line("const bool shadowcolor1Nearest = false;"),
            toggle("shadowcolor1Nearest", false, false)
        );
    }

    #[test]
    fn not_options() {
        for line in [
            "#define SIZE 2",
            "#define SIZE 2 // no list",
            "//#define SIZE 2 // [1 2]",
            "#define MAX(a, b) a // [1 2]",
            "#define X (1 + 2) // [1 2]",
            "#defineX",
            "const int myValue = 3; // [1 2 3]",
            "const vec3 shadowDistance = vec3(1); // [1]",
            "const int shadowDistance = 3; // no list",
            "const int shadowDistance = 3 + 1; // [3]",
            "#if defined BLOOM",
            "#ifdef BLOOM && X",
            "float x = 1.0;",
            "é#define é//",
        ] {
            assert_eq!(read_line(line), None, "{line}");
        }
    }

    #[test]
    fn references() {
        assert_eq!(read_line("#ifndef BLOOM"), Some(Line::Test("BLOOM".into())));
        assert_eq!(read_line(" #include \"/lib/a.glsl\""), Some(Line::Include("/lib/a.glsl".into())));
    }
}
