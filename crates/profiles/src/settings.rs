//! Writers for the configuration files of an isolated instance.
//!
//! Each writer takes the existing text, changes what the profile asks for and
//! keeps every unrelated line.

use crate::{
    euphoria,
    objects::pack_name,
    preflight,
    properties::Properties,
    version::{self, Version},
};
use frameport_core::{
    ErrorCode, RENDERER_FLASHBACK, Result,
    profile::{GameSettings, ProfileSpec},
};
use serde_json::Value;
use std::{cmp::Ordering, collections::BTreeMap};

pub const OPTIONS_FILE: &str = "options.txt";
pub const SODIUM_FILE: &str = "config/sodium-options.json";
pub const IRIS_FILE: &str = "config/iris.properties";
/// Oldest Minecraft release whose option formats are known here.
pub const OLDEST_MINECRAFT: &str = "1.20";

/// Existing configuration to build on, usually read from the user's own
/// installation. Without it the game's defaults apply.
#[derive(Clone, Debug, Default)]
pub struct BaseConfig {
    pub options: Option<String>,
    pub sodium: Option<String>,
    pub iris: Option<String>,
    /// `world_version` from the client JAR's `version.json`. The game may
    /// discard an options file that does not state it.
    pub data_version: Option<u32>,
}

/// `options.txt`: one `key:value` per line.
struct Options(Vec<String>);

impl Options {
    fn parse(text: &str) -> Self {
        Self(text.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
    }

    fn set(&mut self, key: &str, value: impl std::fmt::Display) {
        let line = format!("{key}:{value}");
        let is_key = |l: &String| l.strip_prefix(key).is_some_and(|rest| rest.starts_with(':'));
        match self.0.iter().position(is_key) {
            Some(at) => self.0[at] = line,
            None => self.0.push(line),
        }
    }

    fn remove(&mut self, key: &str) {
        self.0.retain(|l| l.strip_prefix(key).is_none_or(|rest| !rest.starts_with(':')));
    }

    fn strings(&self, key: &str) -> Vec<String> {
        self.get(key).and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default()
    }
}

/// The version as Fabric names it, if its option formats are known.
pub(crate) fn known_minecraft(name: &str) -> Result<Version> {
    version::minecraft(name)
        .filter(|v| v.compare(&Version::parse(OLDEST_MINECRAFT)).is_some_and(Ordering::is_ge))
        .ok_or_else(|| {
            preflight(
                ErrorCode::UnsupportedVersion,
                "This Minecraft version is not supported. Choose a release.",
            )
            .versions(format!("{OLDEST_MINECRAFT} or newer"), name)
        })
}

/// Writes `options.txt`. `packs` are names in `resourcepacks/`, highest
/// priority first.
pub fn write_options(
    base: &BaseConfig,
    game: &GameSettings,
    minecraft: &str,
    packs: &[&str],
) -> Result<String> {
    let minecraft = known_minecraft(minecraft)?;
    let mut out = Options::parse(base.options.as_deref().unwrap_or(""));
    if let Some(v) = base.data_version.filter(|_| out.get("version").is_none()) {
        out.0.insert(0, format!("version:{v}"));
    }
    // Remembering a server serves no purpose in a rendering instance.
    out.remove("lastServer");
    // A new instance would otherwise wait for someone to close these.
    if out.get("onboardAccessibility").is_none() {
        out.set("onboardAccessibility", false);
    }
    if out.get("tutorialStep").is_none() {
        out.set("tutorialStep", "none");
    }

    if let Some(v) = game.render_distance {
        out.set("renderDistance", v);
    }
    if let Some(v) = game.simulation_distance {
        out.set("simulationDistance", v);
    }
    if let Some(v) = game.entity_distance {
        out.set("entityDistanceScaling", format!("{v:?}"));
    }
    if let Some(v) = game.biome_blend {
        out.set("biomeBlendRadius", v);
    }
    if let Some(v) = game.gui_scale {
        out.set("guiScale", v);
    }
    if let Some(v) = game.pause_on_lost_focus {
        out.set("pauseOnLostFocus", v);
    }
    if let Some(v) = &game.clouds {
        let value = pick("clouds", v, &[("off", "\"false\""), ("fast", "\"fast\""), ("fancy", "\"true\"")])?;
        out.set("renderClouds", value);
    }
    if let Some(v) = &game.particles {
        out.set("particles", pick("particles", v, &[("all", "0"), ("decreased", "1"), ("minimal", "2")])?);
    }
    // 1.21.11 split the graphics mode into separate options and added named
    // presets. A preset overwrites distances, clouds and more when the game
    // starts, also if none is named.
    let presets = Version::Semantic { components: vec![1, 21, 11], pre: Some(String::new()), build: None };
    let has_presets = minecraft.compare(&presets).is_some_and(Ordering::is_ge);
    if has_presets
        && *game
            != (GameSettings {
                gui_scale: game.gui_scale,
                pause_on_lost_focus: game.pause_on_lost_focus,
                ..Default::default()
            })
    {
        out.set("graphicsPreset", "\"custom\"");
    }
    if let Some(v) = &game.graphics {
        let mode = pick("graphics", v, &[("fast", "0"), ("fancy", "1"), ("fabulous", "2")])?;
        if has_presets {
            out.set("cutoutLeaves", mode != "0");
            out.set("improvedTransparency", mode == "2");
        } else {
            out.set("graphicsMode", mode);
        }
    }

    // The game lists packs from lowest to highest priority.
    let mut enabled: Vec<String> =
        out.strings("resourcePacks").into_iter().filter(|p| !p.starts_with("file/")).collect();
    if enabled.is_empty() {
        enabled.push("vanilla".into());
    }
    enabled.extend(packs.iter().rev().map(|name| format!("file/{name}")));
    // Packs the user already accepted despite a version mismatch stay accepted.
    let accepted: Vec<String> =
        out.strings("incompatibleResourcePacks").into_iter().filter(|p| enabled.contains(p)).collect();
    out.set("resourcePacks", Value::from(enabled));
    out.set("incompatibleResourcePacks", Value::from(accepted));
    Ok(out.0.join("\n") + "\n")
}

fn pick<'a>(setting: &str, value: &str, table: &[(&str, &'a str)]) -> Result<&'a str> {
    table.iter().find(|(name, _)| *name == value).map(|(_, out)| *out).ok_or_else(|| {
        let allowed: Vec<_> = table.iter().map(|(name, _)| *name).collect();
        preflight(ErrorCode::UnsupportedSetting, format!("'{value}' is not a value for {setting}."))
            .versions(allowed.join(", "), value)
    })
}

/// Older Sodium releases can override the game's graphics mode per feature.
/// Those overrides go back to `DEFAULT` when the profile sets a graphics mode,
/// so the requested look applies. Newer releases have no such settings.
pub fn write_sodium(base: &str, game: &GameSettings) -> Result<(String, Vec<String>)> {
    let mut root: Value = serde_json::from_str(base).ok().filter(Value::is_object).ok_or_else(|| {
        preflight(ErrorCode::InvalidInput, "Sodium's configuration file is not valid JSON.")
    })?;
    let mut warnings = Vec::new();
    if game.graphics.is_some()
        && let Some(quality) = root.get_mut("quality").and_then(Value::as_object_mut)
    {
        for key in ["leaves_quality", "weather_quality"] {
            if let Some(value) = quality.get_mut(key).filter(|v| **v != "DEFAULT") {
                warnings
                    .push(format!("Sodium's {key} was {value}. It now follows the profile's graphics mode."));
                *value = "DEFAULT".into();
            }
        }
    }
    let text = serde_json::to_string_pretty(&root).expect("JSON value serializes");
    Ok((text + "\n", warnings))
}

/// Selects a pack in `shaderpacks/`, or turns shaders off.
pub fn write_iris(base: &str, pack: Option<&str>) -> String {
    let mut file = Properties::parse(base);
    file.set("enableShaders", if pack.is_some() { "true" } else { "false" });
    if let Some(pack) = pack {
        file.set("shaderPack", pack);
    }
    file.to_string()
}

/// Writes the settings file Iris keeps next to a pack.
pub fn write_shader_settings(base: &str, values: &BTreeMap<String, String>) -> String {
    let mut file = Properties::parse(base);
    for (name, value) in values {
        file.set(name, value);
    }
    file.to_string()
}

/// Path of the settings file Iris keeps next to a pack.
pub fn shader_settings_path(pack: &str) -> String {
    format!("shaderpacks/{pack}.txt")
}

/// Every configuration file of an instance, by path. The profile's own files
/// are the starting point where it has them.
pub(crate) fn instance_files(
    spec: &ProfileSpec,
    base: &BaseConfig,
    patched: Option<&euphoria::Names>,
    shader_values: &BTreeMap<String, String>,
) -> Result<(BTreeMap<String, String>, Vec<String>)> {
    let mut files = spec.config_files.clone();
    let packs: Vec<&str> =
        spec.resource_packs.iter().filter(|p| p.enabled).map(|p| pack_name(&p.content)).collect();
    let options = write_options(base, &spec.game, &spec.runtime.minecraft, &packs)?;
    let mut warnings = Vec::new();
    // The simulated renderer starts no game that could reset anything.
    if spec.renderer == RENDERER_FLASHBACK && Options::parse(&options).get("version").is_none() {
        warnings.push(
            "The Minecraft data version is unknown, so the game may reset some options on its first start."
                .into(),
        );
    }
    files.insert(OPTIONS_FILE.into(), options);

    if let Some(sodium) = base.sodium.as_deref().filter(|_| !files.contains_key(SODIUM_FILE)) {
        let (text, notes) = write_sodium(sodium, &spec.game)?;
        warnings.extend(notes);
        files.insert(SODIUM_FILE.into(), text);
    }

    let iris = files.get(IRIS_FILE).or(base.iris.as_ref());
    if spec.shader.is_some() || iris.is_some() {
        let shader = spec.shader.as_ref().filter(|s| s.enabled);
        let pack = shader.map(|s| patched.map_or(pack_name(&s.content), |n| &n.patched));
        let text = write_iris(iris.map_or("", String::as_str), pack);
        files.insert(IRIS_FILE.into(), text);
        if let Some(path) = pack.map(shader_settings_path).filter(|_| !shader_values.is_empty()) {
            let mut values = shader_values.clone();
            values.extend(patched.into_iter().flat_map(|n| n.marks.clone()));
            let text = write_shader_settings(files.get(&path).map_or("", String::as_str), &values);
            files.insert(path, text);
        }
    }
    if patched.is_some() {
        files.entry(euphoria::SETTINGS_FILE.into()).or_insert_with(|| euphoria::QUIET_SETTINGS.into());
    }
    Ok((files, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> GameSettings {
        GameSettings {
            render_distance: Some(24),
            entity_distance: Some(2.0),
            graphics: Some("fabulous".into()),
            clouds: Some("off".into()),
            particles: Some("minimal".into()),
            pause_on_lost_focus: Some(false),
            ..Default::default()
        }
    }

    #[test]
    fn options_keep_unrelated_lines() {
        let base = BaseConfig {
            options: Some(
                "version:4800\r\nrenderDistance:8\r\nlastServer:example.invalid\r\nkey_key.jump:key.keyboard.space\r\n\
                 renderDistanceExtra:1\r\nresourcePacks:[\"vanilla\",\"fabric\",\"file/old.zip\"]\r\n\
                 incompatibleResourcePacks:[\"file/old.zip\",\"file/b.zip\"]\r\n"
                    .into(),
            ),
            ..Default::default()
        };
        let text = write_options(&base, &game(), "26.3", &["top.zip", "b.zip"]).unwrap();
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "version:4800",
                "renderDistance:24",
                "key_key.jump:key.keyboard.space",
                "renderDistanceExtra:1",
                r#"resourcePacks:["vanilla","fabric","file/b.zip","file/top.zip"]"#,
                r#"incompatibleResourcePacks:["file/b.zip"]"#,
                "onboardAccessibility:false",
                "tutorialStep:none",
                "entityDistanceScaling:2.0",
                "pauseOnLostFocus:false",
                "renderClouds:\"false\"",
                "particles:2",
                "graphicsPreset:\"custom\"",
                "cutoutLeaves:true",
                "improvedTransparency:true",
            ]
        );
    }

    #[test]
    fn graphics_mode_depends_on_the_release() {
        let base = BaseConfig { data_version: Some(3463), ..Default::default() };
        let text = write_options(&base, &game(), "1.20.1", &[]).unwrap();
        assert!(text.starts_with("version:3463\n"));
        assert!(text.contains("\ngraphicsMode:2\n") && !text.contains("graphicsPreset"));
        let e = write_options(&base, &game(), "25w41a", &[]).unwrap_err();
        assert_eq!(e.code, ErrorCode::UnsupportedVersion);
        // A preset would overwrite the clouds. Without wishes, the game chooses.
        let clouds = GameSettings { clouds: Some("off".into()), ..Default::default() };
        let text = write_options(&BaseConfig::default(), &clouds, "26.3", &[]).unwrap();
        assert!(text.contains("\ngraphicsPreset:\"custom\"\n") && !text.contains("cutoutLeaves"));
        let gui = GameSettings { gui_scale: Some(2), ..Default::default() };
        assert!(
            !write_options(&BaseConfig::default(), &gui, "26.3", &[]).unwrap().contains("graphicsPreset")
        );
        let bad = GameSettings { clouds: Some("fluffy".into()), ..Default::default() };
        assert_eq!(write_options(&base, &bad, "26.3", &[]).unwrap_err().code, ErrorCode::UnsupportedSetting);
    }

    #[test]
    fn sodium_overrides_follow_the_profile() {
        let base =
            r#"{"quality":{"leaves_quality":"FAST","weather_quality":"DEFAULT","x":1},"advanced":{"y":2}}"#;
        let (text, notes) = write_sodium(base, &game()).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["quality"]["leaves_quality"], "DEFAULT");
        assert_eq!((&v["quality"]["x"], &v["advanced"]["y"]), (&1.into(), &2.into()));
        assert_eq!(notes.len(), 1);
        assert!(write_sodium(base, &GameSettings::default()).unwrap().1.is_empty());
        assert!(write_sodium("nope", &game()).is_err());
    }

    #[test]
    fn iris_files() {
        let on = write_iris("#c\nmaxShadowRenderDistance=32\nshaderPack=old.zip\n", Some("New Pack.zip"));
        assert_eq!(on, "#c\nmaxShadowRenderDistance=32\nshaderPack=New Pack.zip\nenableShaders=true\n");
        assert!(write_iris(&on, None).contains("enableShaders=false"));
        let values = BTreeMap::from([("B".to_owned(), "2".to_owned())]);
        assert_eq!(write_shader_settings("A=1\nB=1\n", &values), "A=1\nB=2\n");
    }
}
