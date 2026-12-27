use anyhow::{Context, Result, ensure};
use std::{path::Path, process::Command};

pub const FILE: &str = "command-reference.md";

/// The binary generates it from the definitions that parse the command line.
pub fn reference(root: &Path, frameport: Option<&Path>) -> Result<String> {
    let mut command = match frameport {
        Some(program) => Command::new(program),
        None => {
            let mut cargo = Command::new(env!("CARGO"));
            cargo.args(["run", "--quiet", "--package", "frameport-cli", "--"]);
            cargo
        }
    };
    command.args(["describe", "--markdown"]).current_dir(root).stderr(std::process::Stdio::inherit());
    let output = command.output().context("frameport could not be started")?;
    ensure!(output.status.success(), "frameport describe failed: {}", output.status);
    let text = String::from_utf8(output.stdout)?;
    Ok(format!("{}\n", text.trim_end()))
}
