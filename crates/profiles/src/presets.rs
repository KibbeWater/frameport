//! Starting points for new profiles.

use crate::PROFILE_SCHEMA_VERSION;
use frameport_core::{
    RENDERER_FLASHBACK,
    profile::{ExportDefaults, GameSettings, ProfileSpec, RuntimeSpec},
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Starter {
    /// Small and quick, for checking framing.
    Preview,
    /// Full size, for final footage.
    Cinematic,
}

/// The first tested combination.
pub fn default_runtime() -> RuntimeSpec {
    RuntimeSpec { minecraft: "26.3".into(), fabric_loader: "0.19.5".into(), java_major: 25, memory_mb: 6144 }
}

/// An ordinary editable profile. Mods and packs are for the user to add.
pub fn starter(kind: Starter) -> ProfileSpec {
    let (name, export, render_distance, entity_distance) = match kind {
        Starter::Preview => ("preview", ExportDefaults::preview(), 8, 1.0),
        Starter::Cinematic => ("cinematic", ExportDefaults::cinematic(), 16, 2.0),
    };
    ProfileSpec {
        schema_version: PROFILE_SCHEMA_VERSION,
        name: name.into(),
        renderer: RENDERER_FLASHBACK.into(),
        runtime: default_runtime(),
        mods: Vec::new(),
        shader: None,
        resource_packs: Vec::new(),
        game: GameSettings {
            render_distance: Some(render_distance),
            entity_distance: Some(entity_distance),
            graphics: Some("fancy".into()),
            clouds: Some("fancy".into()),
            particles: Some("all".into()),
            // Rendering has to continue in the background.
            pause_on_lost_focus: Some(false),
            ..Default::default()
        },
        export,
        config_files: BTreeMap::new(),
    }
}
