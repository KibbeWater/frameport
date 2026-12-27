//! Pure edits of a profile that several screens share.

use frameport_core::{
    RENDERER_FLASHBACK,
    api::{ImportKind, ImportResult, ShaderOption},
    profile::{
        ContentSource, ExportDefaults, GameSettings, ModEntry, PackContent, PackEntry, ProfileSpec,
        RuntimeSpec, ShaderSelection,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// Small and quick, for checking framing.
    Preview,
    /// Full size, for final footage.
    Cinematic,
}

impl Preset {
    pub const ALL: [Self; 2] = [Self::Preview, Self::Cinematic];

    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "Preview, 540 × 960 at 15 fps",
            Self::Cinematic => "Cinematic, 1080 × 1920 at 60 fps",
        }
    }

    pub fn export(self) -> ExportDefaults {
        match self {
            Self::Preview => ExportDefaults::preview(),
            Self::Cinematic => ExportDefaults::cinematic(),
        }
    }

    pub fn spec(self, name: String) -> ProfileSpec {
        let (render_distance, entity_distance) = match self {
            Self::Preview => (8, 1.0),
            Self::Cinematic => (16, 2.0),
        };
        ProfileSpec {
            schema_version: 1,
            name,
            renderer: RENDERER_FLASHBACK.into(),
            // The first tested combination.
            runtime: RuntimeSpec {
                minecraft: "26.3".into(),
                fabric_loader: "0.19.5".into(),
                java_major: 25,
                memory_mb: 6144,
            },
            mods: Vec::new(),
            shader: None,
            resource_packs: Vec::new(),
            game: GameSettings {
                render_distance: Some(render_distance),
                entity_distance: Some(entity_distance),
                graphics: Some("fancy".into()),
                clouds: Some("fancy".into()),
                particles: Some("all".into()),
                // Rendering has to go on while the game is in the background.
                pause_on_lost_focus: Some(false),
                ..Default::default()
            },
            export: self.export(),
            config_files: BTreeMap::new(),
        }
    }

    pub fn default_name(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Cinematic => "cinematic",
        }
    }
}

/// `base`, or `base-2`, `base-3` and so on.
pub fn unused_name<'a>(base: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    let free = |name: &str| !taken.clone().any(|t| t.eq_ignore_ascii_case(name));
    if free(base) {
        return base.into();
    }
    (2..).map(|n| format!("{base}-{n}")).find(|name| free(name)).expect("an unused name exists")
}

/// Adds or replaces mods by their Fabric ID. A disabled mod stays disabled.
pub fn with_mods(mut spec: ProfileSpec, mods: Vec<ModEntry>) -> ProfileSpec {
    for mut entry in mods {
        match spec.mods.iter_mut().find(|m| m.id == entry.id) {
            Some(known) => {
                entry.enabled = known.enabled;
                *known = entry;
            }
            None => spec.mods.push(entry),
        }
    }
    spec
}

pub fn with_import(mut spec: ProfileSpec, kind: ImportKind, import: &ImportResult) -> ProfileSpec {
    match import {
        ImportResult::Mod { entry, .. } => return with_mods(spec, vec![entry.clone()]),
        ImportResult::Pack { content, options, presets, .. } if kind == ImportKind::Shader => {
            let old = spec.shader.take();
            spec.shader = Some(match old {
                // The import says nothing about the options that the mod adds.
                Some(old) if has_euphoria(&spec) => {
                    ShaderSelection { enabled: true, content: content.clone(), ..old }
                }
                old => replace_shader(old, content.clone(), options, presets),
            });
        }
        ImportResult::Pack { content, .. } => {
            spec.resource_packs.retain(|p| p.content != *content);
            spec.resource_packs.insert(0, PackEntry { enabled: true, content: content.clone() });
        }
    }
    spec
}

/// Keeps the overrides that the new pack still offers.
pub fn replace_shader(
    old: Option<ShaderSelection>,
    content: PackContent,
    options: &[ShaderOption],
    presets: &[String],
) -> ShaderSelection {
    let old = old.unwrap_or(ShaderSelection {
        enabled: true,
        content: content.clone(),
        preset: None,
        options: BTreeMap::new(),
    });
    ShaderSelection {
        enabled: true,
        content,
        preset: old.preset.filter(|p| presets.contains(p)),
        options: old
            .options
            .into_iter()
            .filter(|(name, value)| options.iter().any(|o| o.name == *name && o.values.contains(value)))
            .collect(),
    }
}

/// Moves one place up (towards higher priority) or down.
pub fn move_pack(packs: &mut [PackEntry], index: usize, up: bool) -> bool {
    let other = if up { index.checked_sub(1) } else { index.checked_add(1) };
    match other {
        Some(other) if other < packs.len() && index < packs.len() => {
            packs.swap(index, other);
            true
        }
        _ => false,
    }
}

/// The mod that adds presets and options to Complementary.
pub const EUPHORIA_ID: &str = "euphoria_patcher";
pub const EUPHORIA_PROJECT: &str = "4H6sumDB";

fn has_euphoria(spec: &ProfileSpec) -> bool {
    spec.mods.iter().any(|m| m.id == EUPHORIA_ID)
}

/// Whether the profile sets an option to something its pack does not offer.
pub fn is_offered(controls: &ShaderControls, name: &str, value: &str) -> bool {
    controls.options.iter().any(|o| o.name == name && o.values.iter().any(|v| v == value))
}

/// Identifies the shader pack as the game sees it: the pack and the mod that
/// patches it.
pub fn shader_key(spec: &ProfileSpec) -> Option<String> {
    let shader = spec.shader.as_ref()?;
    let pack = pack_key(&shader.content);
    let patcher = spec.mods.iter().find(|m| m.enabled && m.id == EUPHORIA_ID);
    Some(
        match patcher
            .filter(|m| shader.enabled && !matches!(m.asset.source, ContentSource::WorkerProvided { .. }))
        {
            Some(patcher) => format!("{pack}+{}", patcher.asset.digest),
            None => pack,
        },
    )
}

/// Controls found in a shader pack. Reading them takes a moment, so the app
/// remembers them by `shader_key`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShaderControls {
    pub options: Vec<ShaderOption>,
    pub presets: Vec<String>,
    /// The mod that changed the pack.
    #[serde(default)]
    pub patched_by: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

pub fn pack_key(content: &PackContent) -> String {
    match content {
        PackContent::Zip { asset } => asset.digest.to_string(),
        PackContent::Folder { files, .. } => {
            let bytes = serde_json::to_vec(files).expect("file list serializes");
            frameport_core::Digest::of(&bytes).to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameport_core::{Digest, profile::AssetRef};

    fn asset(name: &str) -> AssetRef {
        AssetRef {
            digest: Digest::of(name.as_bytes()),
            size: 10,
            filename: name.into(),
            source: ContentSource::Local { label: name.into() },
        }
    }
    fn zip(name: &str) -> PackContent {
        PackContent::Zip { asset: asset(name) }
    }
    fn module(id: &str, version: &str) -> ModEntry {
        ModEntry { id: id.into(), version: version.into(), enabled: true, asset: asset(version) }
    }

    #[test]
    fn presets_match_the_documented_sizes() {
        let preview = Preset::Preview.spec("p".into()).export;
        assert_eq!((preview.width, preview.height, preview.fps), (540, 960, 15.0));
        let cinematic = Preset::Cinematic.spec("c".into()).export;
        assert_eq!((cinematic.width, cinematic.height, cinematic.fps), (1080, 1920, 60.0));
    }

    #[test]
    fn names_do_not_collide_even_by_case() {
        assert_eq!(unused_name("preview", ["other"].into_iter()), "preview");
        assert_eq!(unused_name("preview", ["Preview", "preview-2"].into_iter()), "preview-3");
    }

    #[test]
    fn updating_a_mod_replaces_it_and_keeps_it_disabled() {
        let mut spec = with_mods(Preset::Preview.spec("p".into()), vec![module("sodium", "1")]);
        spec.mods[0].enabled = false;
        let spec = with_mods(spec, vec![module("sodium", "2"), module("iris", "1")]);
        assert_eq!(spec.mods.len(), 2);
        assert_eq!((spec.mods[0].version.as_str(), spec.mods[0].enabled), ("2", false));
    }

    #[test]
    fn a_new_shader_version_keeps_only_overrides_it_still_offers() {
        let option = |name: &str, values: &[&str]| ShaderOption {
            name: name.into(),
            label: None,
            default: values[0].into(),
            values: values.iter().map(|v| v.to_string()).collect(),
            screen: None,
        };
        let old = ShaderSelection {
            enabled: false,
            content: zip("old.zip"),
            preset: Some("HIGH".into()),
            options: [("BLOOM", "true"), ("GONE", "1"), ("SHADOWS", "8")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
        };
        let options = [option("BLOOM", &["false", "true"]), option("SHADOWS", &["1", "2"])];
        let new = replace_shader(Some(old), zip("new.zip"), &options, &["LOW".into()]);
        assert!(new.enabled);
        assert_eq!(new.preset, None);
        assert_eq!(new.options.into_iter().collect::<Vec<_>>(), [("BLOOM".into(), "true".into())]);
    }

    #[test]
    fn packs_go_on_top_and_move_within_bounds() {
        let import = |name: &str| ImportResult::Pack {
            content: zip(name),
            options: vec![],
            presets: vec![],
            warnings: vec![],
        };
        let mut spec = Preset::Preview.spec("p".into());
        for name in ["a.zip", "b.zip", "a.zip"] {
            spec = with_import(spec, ImportKind::ResourcePack, &import(name));
        }
        assert_eq!(
            spec.resource_packs.iter().map(|p| p.content.clone()).collect::<Vec<_>>(),
            [zip("a.zip"), zip("b.zip")]
        );
        // A shader pack without controls is still a shader pack.
        spec = with_import(spec, ImportKind::Shader, &import("c.zip"));
        assert_eq!(spec.shader.as_ref().unwrap().content, zip("c.zip"));
        assert_eq!(spec.resource_packs.len(), 2);
        assert!(!move_pack(&mut spec.resource_packs, 0, true));
        assert!(move_pack(&mut spec.resource_packs, 0, false));
        assert!(!move_pack(&mut spec.resource_packs, 1, false));
        assert_eq!(spec.resource_packs[0].content, zip("b.zip"));
    }
}
