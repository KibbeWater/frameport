//! Checks that a profile has the mod that a shot's scene needs.

use crate::{
    mods::{ModMetadata, SceneSupport},
    objects::{FLASHBACK_ID, is_worker_provided},
    preflight,
    validate::Facts,
};
use frameport_core::{
    Error, ErrorCode,
    manifest::ValidationReport,
    profile::ProfileSpec,
    scene::{self, SceneData},
};

/// Adds what is wrong or cannot be known to `report`. Problems of an optional
/// scene are warnings, because the shot renders without it.
pub fn check_scene(
    spec: &ProfileSpec,
    facts: &Facts,
    data: &SceneData,
    required: bool,
    report: &mut ValidationReport,
) {
    match find(spec, facts, data) {
        Ok(None) => {}
        Ok(Some(unknown)) => report.unverified.push(unknown),
        Err(e) if required => report.errors.push(e),
        Err(e) => report.warnings.push(format!("The optional scene will be left out. {}", e.message)),
    }
}

fn find(spec: &ProfileSpec, facts: &Facts, data: &SceneData) -> Result<Option<String>, Error> {
    let unsupported = |message: String| preflight(ErrorCode::UnsupportedExtension, message);
    let name = &data.provider;
    let mut found: Vec<(&str, &SceneSupport)> = Vec::new();
    let mut unread = Vec::new();
    for entry in &spec.mods {
        let Some(metadata) = facts.mods.get(&entry.asset.digest).filter(|_| entry.enabled) else { continue };
        for m in with_nested(metadata) {
            match &m.scene {
                Some(Ok(support)) if support.provider == *name => found.push((&m.id, support)),
                Some(Err(_)) => unread.push(m.id.as_str()),
                _ => {}
            }
        }
    }
    // Flashback is always one of these, and never a provider.
    let on_worker: Vec<_> = spec
        .mods
        .iter()
        .filter(|m| m.enabled && is_worker_provided(m) && m.id != FLASHBACK_ID)
        .map(|m| m.id.as_str())
        .collect();
    match found[..] {
        [] if !on_worker.is_empty() => Ok(Some(format!(
            "Whether a mod offers the scene provider '{name}'. That can only be checked on the worker for {}.",
            on_worker.join(", ")
        ))),
        [] if !unread.is_empty() => Err(unsupported(format!(
            "No mod in the profile offers the scene provider '{name}'. {} describes its provider in a way that \
             cannot be read.",
            unread.join(", ")
        ))),
        [] => Err(unsupported(format!(
            "No enabled mod in the profile offers the scene provider '{name}'. Add the mod or turn it on."
        ))),
        [(id, support)] if support.interface != scene::INTERFACE_VERSION => Err(unsupported(format!(
            "The mod {id} was built for another version of Frameport's scene interface."
        ))
        .versions(scene::INTERFACE_VERSION.to_string(), support.interface.to_string())),
        [(id, support)] if !support.api.contains(&data.provider_api) => {
            let versions: Vec<_> = support.api.iter().map(u32::to_string).collect();
            Err(unsupported(format!("The mod {id} does not read this version of its scenes."))
                .versions(data.provider_api.to_string(), versions.join(", ")))
        }
        [_] => Ok(Some(format!(
            "Whether the scene provider '{name}' starts and accepts this shot. That needs the running game."
        ))),
        [(one, _), (other, _), ..] => Err(unsupported(format!(
            "The mods {one} and {other} both offer the scene provider '{name}'. Turn one of them off."
        ))),
    }
}

fn with_nested(metadata: &ModMetadata) -> Vec<&ModMetadata> {
    let mut all = vec![metadata];
    all.extend(metadata.nested.iter().flat_map(with_nested));
    all
}
