use anyhow::Result;
use frameport_core::{
    Error,
    api::{Capabilities, RequestFrame, ResponseFrame, result_schemas},
    event::Event,
    job::{Job, RenderReport},
    manifest::{BatchManifest, ShotManifest},
    profile::ProfileSpec,
    scene::SceneData,
};
use schemars::schema_for;

/// Path inside `schemas/` and content.
pub fn files() -> Result<Vec<(String, String)>> {
    let documents = [
        ("shot", schema_for!(ShotManifest)),
        ("batch", schema_for!(BatchManifest)),
        ("scene", schema_for!(SceneData)),
        ("profile", schema_for!(ProfileSpec)),
        ("event", schema_for!(Event)),
        ("job", schema_for!(Job)),
        ("report", schema_for!(RenderReport)),
        ("error", schema_for!(Error)),
        ("capabilities", schema_for!(Capabilities)),
        ("api-request", schema_for!(RequestFrame)),
        ("api-response", schema_for!(ResponseFrame)),
    ];
    let documents = documents.into_iter().map(|(name, schema)| (name.to_owned(), schema));
    // Named after the local API method that returns it.
    let results = result_schemas().into_iter().map(|(method, schema)| (format!("results/{method}"), schema));
    documents
        .chain(results)
        .map(|(name, schema)| {
            // gpui switches on serde_json's insertion order when both are built
            // together, so sort explicitly.
            let mut schema = serde_json::to_value(&schema)?;
            schema.sort_all_objects();
            Ok((format!("{name}.schema.json"), serde_json::to_string_pretty(&schema)? + "\n"))
        })
        .collect()
}
