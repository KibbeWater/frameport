//! The committed schemas are current, valid and accept the examples.

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

fn read(path: &str) -> Value {
    serde_json::from_slice(&fs::read(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))).unwrap()
}

fn errors(schema: &str, instance: &Value) -> Vec<String> {
    let validator = jsonschema::validator_for(&read(&format!("schemas/{schema}.schema.json"))).unwrap();
    validator.iter_errors(instance).map(|e| format!("{} at {}", e, e.instance_path())).collect()
}

#[test]
fn committed_schemas_are_current() {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask")).args(["schemas", "--check"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn every_schema_is_valid() {
    let mut count = 0;
    for dir in ["schemas", "schemas/results"] {
        for entry in fs::read_dir(root().join(dir)).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let schema = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                jsonschema::draft202012::meta::validate(&schema).unwrap_or_else(|e| panic!("{path:?}: {e}"));
                count += 1;
            }
        }
    }
    assert!(count > 40, "{count}");
}

#[test]
fn examples_match_the_schemas() {
    for name in ["shot", "batch", "profile"] {
        assert_eq!(errors(name, &read(&format!("examples/{name}.json"))), [""; 0], "{name}");
    }
}

#[test]
fn the_schemas_reject_mistakes() {
    let shot = read("examples/shot.json");
    let edits: [(&str, Value); 4] = [
        ("/settings/width", json!(0)),
        ("/settings/fps", json!("60")),
        ("/output/format", json!("avi")),
        ("/inputs", json!({"replay": "a.zip"})),
    ];
    for (place, value) in edits {
        let mut shot = shot.clone();
        *shot.pointer_mut(place).unwrap() = value;
        assert!(!errors("shot", &shot).is_empty(), "{place}");
    }
}
