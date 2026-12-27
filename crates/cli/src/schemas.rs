//! JSON Schemas by name, for `schema` and `describe`.

use crate::{
    describe::Description, output::Failure, output::Reply, service::ServiceState, skills::SkillsReport, text,
};
use frameport_core::{
    Error, Result,
    api::{RequestFrame, ResponseFrame, result_schemas},
    event::Event,
    job::RenderReport,
    manifest::{BatchManifest, ShotManifest},
    profile::ProfileSpec,
    scene::SceneData,
};
use schemars::{JsonSchema, Schema, schema_for};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize, JsonSchema)]
pub struct SchemaList {
    /// Names for `frameport schema <NAME>`. A dotted name is the result of the
    /// local API method with that name.
    pub schemas: Vec<String>,
}

pub fn all() -> BTreeMap<&'static str, Schema> {
    let mut all: BTreeMap<_, _> = result_schemas().into_iter().collect();
    all.extend([
        ("shot", schema_for!(ShotManifest)),
        ("batch", schema_for!(BatchManifest)),
        ("scene", schema_for!(SceneData)),
        ("profile", schema_for!(ProfileSpec)),
        ("event", schema_for!(Event)),
        ("report", schema_for!(RenderReport)),
        ("failure", schema_for!(Failure)),
        ("api_request", schema_for!(RequestFrame)),
        ("api_response", schema_for!(ResponseFrame)),
        ("service", schema_for!(ServiceState)),
        ("skills", schema_for!(SkillsReport)),
        ("description", schema_for!(Description)),
        ("schema_list", schema_for!(SchemaList)),
    ]);
    all
}

pub fn run(name: Option<&str>) -> Result<Reply> {
    let mut all = all();
    match name {
        Some(name) => {
            let schema = all.remove(name).ok_or_else(|| Error::not_found(format!("Schema '{name}'")))?;
            Reply::new(&schema, text::json(&schema))
        }
        None => {
            let schemas: Vec<String> = all.into_keys().map(str::to_owned).collect();
            let text = schemas.join("\n");
            Reply::new(&SchemaList { schemas }, text)
        }
    }
}
