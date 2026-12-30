//! A machine-readable description of the command line, generated from the
//! same definitions that parse it. [`COMMANDS`] adds what they cannot express.

use crate::{
    args::{self, Cli, SkillScope, SkillTarget},
    output::Reply,
    schemas,
};
use clap::{Arg, ArgAction, Command, CommandFactory};
use frameport_core::{
    API_VERSION, ApprovalId, BatchId, Cursor, EVENT_VERSION, Error, ErrorCode, ExitCode, JobId,
    MANIFEST_VERSION, PEER_PROTOCOL_MIN, PEER_PROTOCOL_VERSION, Result, api::ImportKind, job::JobState,
    peer::Permission,
};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use std::{any::TypeId, collections::BTreeMap, fmt::Write, path::PathBuf};

const DESCRIPTION_VERSION: u32 = 1;

struct Meta {
    command: &'static str,
    /// Starts the background service when it is not running.
    service: bool,
    /// Schema of the file argument.
    input: &'static [&'static str],
    output: Output,
    /// Besides 0, 1, 2 and, for commands that use the service, 12.
    exits: &'static [ExitCode],
    /// Rules between arguments that the definitions cannot show.
    constraints: &'static [&'static str],
}

/// Schema names of what a command prints on stdout.
#[derive(Clone, Copy)]
enum Output {
    /// One value with `--json`.
    Value(&'static [&'static str]),
    /// One value per line with `--jsonl`.
    Lines(&'static [&'static str]),
    /// A JSON Schema document, or a list of names.
    Schema,
    /// The MCP protocol.
    Protocol,
}

const fn meta(command: &'static str, output: &'static [&'static str], exits: &'static [ExitCode]) -> Meta {
    Meta { command, service: true, input: &[], output: Output::Value(output), exits, constraints: &[] }
}

const fn local(command: &'static str, output: Output, exits: &'static [ExitCode]) -> Meta {
    Meta { command, service: false, input: &[], output, exits, constraints: &[] }
}

const TIMEOUT: &str = "--timeout is at least 1.";

use ExitCode as E;
/// Anything that can stop a shot before it is queued.
const PREFLIGHT: &[ExitCode] = &[
    E::InvalidInput,
    E::AuthorizationRequired,
    E::WorkerUnavailable,
    E::IncompatibleProfile,
    E::RenderFailed,
    E::Conflict,
    E::NotFound,
];
const ON_WORKER: &[ExitCode] = &[
    E::InvalidInput,
    E::AuthorizationRequired,
    E::WorkerUnavailable,
    E::IncompatibleProfile,
    E::NotFound,
    E::DeliveryFailed,
];
const OUTCOME: &[ExitCode] =
    &[E::InvalidInput, E::Timeout, E::Cancelled, E::RenderFailed, E::Mixed, E::Stream, E::NotFound];

const COMMANDS: &[Meta] = &[
    meta("status", &["status"], &[]),
    meta("workers list", &["workers.list"], &[]),
    Meta {
        constraints: &[TIMEOUT, "The output has one entry."],
        ..meta("workers wait", &["workers.list"], &[E::InvalidInput, E::Timeout, E::NotFound])
    },
    meta("capabilities", &["capabilities"], &[]),
    meta("profiles list", &["profiles.list"], &[]),
    meta("profiles show", &["profiles.get"], &[E::NotFound]),
    meta("profiles create", &["profiles.save"], &[E::InvalidInput]),
    Meta { input: &["profile"], ..meta("profiles save", &["profiles.save"], &[E::InvalidInput]) },
    meta("profiles diff", &["profiles.diff"], ON_WORKER),
    meta("profiles sync", &["profiles.sync"], ON_WORKER),
    Meta {
        constraints: &["--save needs --settings."],
        ..meta(
            "profiles shader",
            &["profiles.shader"],
            &[E::InvalidInput, E::IncompatibleProfile, E::NotFound],
        )
    },
    meta("profiles delete", &["profiles.delete"], &[E::InvalidInput, E::NotFound]),
    meta("assets import", &["assets.import"], &[E::InvalidInput]),
    meta("catalog search", &["catalog.search"], &[E::InvalidInput]),
    Meta {
        constraints: &["The output schema is the second one for a shader or resource pack."],
        ..meta(
            "catalog resolve",
            &["catalog.resolve", "catalog.resolve_pack"],
            &[E::InvalidInput, E::IncompatibleProfile, E::NotFound],
        )
    },
    Meta {
        service: false,
        input: &["shot", "batch"],
        constraints: &["With --worker, the service is used and started when needed."],
        ..meta("validate", &["validate"], PREFLIGHT)
    },
    Meta { input: &["shot", "batch"], ..meta("submit", &["submit"], PREFLIGHT) },
    meta("jobs get", &["jobs.get"], &[E::NotFound]),
    meta("jobs list", &["jobs.list"], &[]),
    meta("jobs cancel", &["jobs.cancel"], &[E::InvalidInput, E::NotFound]),
    meta("jobs retry", &["jobs.retry"], &[E::InvalidInput, E::NotFound]),
    meta("jobs fetch", &["jobs.fetch"], &[E::InvalidInput, E::Conflict, E::NotFound, E::DeliveryFailed]),
    meta("jobs logs", &["jobs.logs"], &[E::NotFound]),
    Meta { constraints: &[TIMEOUT], ..meta("jobs wait", &["event"], OUTCOME) },
    meta("batches retry-failed", &["batches.retry_failed"], &[E::InvalidInput, E::NotFound]),
    meta("queue pause", &["queue.pause"], &[]),
    meta("queue resume", &["queue.resume"], &[]),
    meta("devices list", &["devices.list"], &[]),
    meta("devices identity", &["devices.identity"], &[E::AuthorizationRequired]),
    Meta {
        constraints: &[
            "Both devices need enrollment and internet pairing enabled.",
            "Read the invitation from standard input. With --listen use the second output schema.",
        ],
        ..meta(
            "devices internet",
            &["devices.pair_connect", "devices.internet_listen"],
            &[E::InvalidInput, E::AuthorizationRequired, E::WorkerUnavailable],
        )
    },
    meta("devices discover", &["devices.discover"], &[]),
    Meta {
        constraints: &[
            "ADDRESS and --code are given together.",
            "The output schema is the second one with --listen and the third one with --cancel.",
        ],
        ..meta(
            "devices pair",
            &["devices.pair_connect", "devices.pair_listen", "devices.pair_cancel"],
            &[E::InvalidInput, E::AuthorizationRequired],
        )
    },
    meta("devices revoke", &["devices.revoke"], &[E::InvalidInput, E::NotFound]),
    Meta {
        constraints: &["Without --allow, --ask or --deny nothing changes."],
        ..meta("devices permissions", &["devices.set_permissions"], &[E::InvalidInput, E::NotFound])
    },
    meta("approvals list", &["approvals.list"], &[]),
    meta("approvals approve", &["approvals.decide"], &[E::InvalidInput, E::NotFound]),
    meta("approvals deny", &["approvals.decide"], &[E::InvalidInput, E::NotFound]),
    meta("cache info", &["cache.info"], &[]),
    meta("cache evict", &["cache.evict"], &[]),
    Meta {
        constraints: &["With KEY, the output is only that value."],
        ..meta("settings get", &["settings.get"], &[E::NotFound])
    },
    meta("settings set", &["settings.set"], &[E::InvalidInput, E::NotFound]),
    meta("support preview", &["support.preview"], &[]),
    local("service run", Output::Value(&["service.stop"]), &[E::ServiceUnavailable]),
    local("service status", Output::Value(&["service"]), &[]),
    local("service stop", Output::Value(&["service"]), &[]),
    Meta {
        output: Output::Lines(&["event"]),
        constraints: &[TIMEOUT, "--json is not accepted. Use --jsonl."],
        ..meta("watch", &["event"], OUTCOME)
    },
    local("skills install", Output::Value(&["skills"]), &[E::InvalidInput, E::Conflict]),
    local("skills status", Output::Value(&["skills"]), &[E::InvalidInput]),
    local("skills update", Output::Value(&["skills"]), &[E::InvalidInput, E::Conflict, E::NotFound]),
    local("skills uninstall", Output::Value(&["skills"]), &[E::InvalidInput]),
    local("describe", Output::Value(&["description"]), &[E::NotFound]),
    local("schema", Output::Schema, &[E::NotFound]),
    local("mcp", Output::Protocol, &[]),
];

#[derive(Debug, Serialize, JsonSchema)]
pub struct Description {
    /// Version of this document's format.
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub versions: Versions,
    /// Accepted by every command.
    pub global_arguments: Vec<Argument>,
    pub commands: Vec<CommandInfo>,
    pub exit_codes: Vec<ExitInfo>,
    pub error_codes: Vec<ErrorInfo>,
    /// Every schema that the listed commands refer to.
    pub schemas: BTreeMap<String, Value>,
}

/// These change independently of the application version.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Versions {
    pub manifest: u32,
    pub api: u32,
    pub event: u32,
    pub peer_protocol_min: u32,
    pub peer_protocol_max: u32,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CommandInfo {
    /// For example `jobs get`.
    pub command: String,
    pub summary: String,
    /// More about the command. `null` when the summary says it all.
    pub details: Option<String>,
    pub usage: String,
    pub arguments: Vec<Argument>,
    /// Exactly one argument of each group is required.
    pub exactly_one_of: Vec<Vec<String>>,
    pub constraints: Vec<String>,
    /// The background service is started when it is not running.
    pub starts_service: bool,
    /// Schemas that the file argument may match.
    pub input_schemas: Vec<String>,
    /// `json`: one value with `--json`. `jsonl`: one value per line with
    /// `--jsonl`. `json_schema`: a schema document. `mcp`: the MCP protocol.
    pub output_format: String,
    pub output_schemas: Vec<String>,
    /// The usual ones. Any other code keeps its general meaning.
    pub exit_codes: Vec<u8>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Argument {
    pub name: String,
    /// `positional`, `option` or `flag`.
    pub kind: String,
    /// The spelling on the command line. `null` for positional arguments.
    pub flag: Option<String>,
    /// `string`, `path`, `integer`, `boolean`, `enum`, `json` or an ID type.
    #[serde(rename = "type")]
    pub value_type: String,
    pub required: bool,
    pub repeatable: bool,
    pub default: Option<String>,
    /// Allowed values of an `enum`.
    pub values: Vec<String>,
    pub conflicts_with: Vec<String>,
    pub description: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ExitInfo {
    pub code: u8,
    pub name: ExitCode,
    pub meaning: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ErrorInfo {
    pub code: ErrorCode,
    pub exit_code: u8,
    /// The usual value. The error itself is authoritative.
    pub retryable: bool,
}

const EXIT_CODES: &[(ExitCode, &str)] = &[
    (E::Success, "Success. For `watch` and `jobs wait`, every target completed."),
    (E::Internal, "Unexpected internal failure."),
    (E::Usage, "Unknown command or bad flags."),
    (E::InvalidInput, "The manifest, an input or the request is not valid. Fix it before trying again."),
    (E::AuthorizationRequired, "Permission, approval or pairing is missing."),
    (E::WorkerUnavailable, "The worker or its renderer cannot be used now."),
    (E::Timeout, "The time limit was reached. Renders continue."),
    (E::Cancelled, "Every target was cancelled."),
    (E::IncompatibleProfile, "The worker cannot run this profile or version."),
    (E::RenderFailed, "Every target failed, or a render could not run or be verified."),
    (E::Mixed, "A batch ended with more than one kind of outcome."),
    (E::Stream, "The event stream or its reader was lost, or the cursor expired. Renders continue."),
    (E::ServiceUnavailable, "The background service could not be reached or started."),
    (E::Conflict, "The external ID, destination or file is already in use with other content."),
    (E::NotFound, "The named item does not exist."),
    (E::DeliveryFailed, "Transfer, digest check or local publication failed."),
];

pub fn run(args: &args::Describe) -> Result<Reply> {
    let description = describe(&args.command)?;
    let text = if args.markdown { markdown(&description) } else { overview(&description) };
    Reply::new(&description, text)
}

fn describe(filter: &[String]) -> Result<Description> {
    let mut root = Cli::command();
    root.build();
    let mut commands = Vec::new();
    for (path, command) in leaves(&mut root) {
        if path.iter().zip(filter).all(|(a, b)| a == b) && path.len() >= filter.len() {
            commands.push(command_info(&path.join(" "), command)?);
        }
    }
    if commands.is_empty() {
        return Err(Error::not_found(format!("Command '{}'", filter.join(" "))));
    }
    let mut schemas = schemas::all();
    let used = commands.iter().flat_map(|c| c.input_schemas.iter().chain(&c.output_schemas));
    let schemas = used
        .chain([&"failure".to_owned()])
        .filter_map(|name| Some((name.clone(), schemas.remove(name.as_str())?.to_value())))
        .collect();
    Ok(Description {
        schema_version: DESCRIPTION_VERSION,
        name: "frameport".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        versions: Versions {
            manifest: MANIFEST_VERSION,
            api: API_VERSION,
            event: EVENT_VERSION,
            peer_protocol_min: PEER_PROTOCOL_MIN,
            peer_protocol_max: PEER_PROTOCOL_VERSION,
        },
        global_arguments: root
            .get_arguments()
            .filter(|a| a.is_global_set())
            .map(|a| argument(&root, a))
            .collect::<Result<_>>()?,
        commands,
        exit_codes: EXIT_CODES
            .iter()
            .map(|(code, meaning)| ExitInfo { code: *code as u8, name: *code, meaning: (*meaning).into() })
            .collect(),
        error_codes: error_codes(),
        schemas,
    })
}

/// Commands that do something, with the words that lead to them.
fn leaves(root: &mut Command) -> Vec<(Vec<String>, &mut Command)> {
    let mut found = Vec::new();
    for command in root.get_subcommands_mut().filter(|c| c.get_name() != "help") {
        let name = command.get_name().to_owned();
        if command.has_subcommands() {
            for (mut path, leaf) in leaves(command) {
                path.insert(0, name.clone());
                found.push((path, leaf));
            }
        } else {
            found.push((vec![name], command));
        }
    }
    found
}

fn undocumented(what: &str) -> Error {
    Error::internal(format!("{what} has no metadata."))
}

fn command_info(path: &str, command: &mut Command) -> Result<CommandInfo> {
    let meta = COMMANDS.iter().find(|m| m.command == path).ok_or_else(|| undocumented(path))?;
    let usage = command.render_usage().to_string();
    let command = &*command;
    let summary = command.get_about().ok_or_else(|| undocumented(path))?.to_string();
    let details = command.get_long_about().map(|long| {
        let long = long.to_string();
        long.strip_prefix(&summary).unwrap_or(&long).trim().to_owned()
    });
    let mut exits = vec![E::Success, E::Internal, E::Usage];
    exits.extend(meta.exits);
    if (meta.service || path == "validate") && !exits.contains(&E::ServiceUnavailable) {
        exits.push(E::ServiceUnavailable);
    }
    let mut exit_codes: Vec<u8> = exits.into_iter().map(|e| e as u8).collect();
    exit_codes.sort_unstable();
    let (output_format, output_schemas): (_, &[&str]) = match meta.output {
        Output::Value(schemas) => ("json", schemas),
        Output::Lines(schemas) => ("jsonl", schemas),
        Output::Schema => ("json_schema", &["schema_list"]),
        Output::Protocol => ("mcp", &[]),
    };
    let exactly_one_of = command
        .get_groups()
        .filter(|g| g.is_required_set())
        .map(|g| g.get_args().filter_map(|id| arguments(command).find(|a| a.get_id() == id)).map(spelling))
        .map(Iterator::collect)
        .collect();
    Ok(CommandInfo {
        command: path.into(),
        summary,
        details: details.filter(|d| !d.is_empty()),
        usage: usage.trim_start_matches("Usage: ").into(),
        arguments: arguments(command).map(|a| argument(command, a)).collect::<Result<_>>()?,
        exactly_one_of,
        constraints: meta.constraints.iter().map(|&c| c.into()).collect(),
        starts_service: meta.service,
        input_schemas: meta.input.iter().map(|&s| s.into()).collect(),
        output_format: output_format.into(),
        output_schemas: output_schemas.iter().map(|&s| s.into()).collect(),
        exit_codes,
    })
}

/// The command's own visible arguments.
fn arguments(command: &Command) -> impl Iterator<Item = &Arg> {
    command.get_arguments().filter(|a| {
        !a.is_global_set() && !a.is_hide_set() && !matches!(a.get_id().as_str(), "help" | "version")
    })
}

fn spelling(arg: &Arg) -> String {
    match arg.get_long() {
        Some(long) => format!("--{long}"),
        None => arg.get_id().as_str().to_uppercase(),
    }
}

fn argument(command: &Command, arg: &Arg) -> Result<Argument> {
    let name = arg.get_id().as_str().to_owned();
    let flag = matches!(arg.get_action(), ArgAction::SetTrue);
    let values: Vec<String> = if flag {
        Vec::new()
    } else {
        arg.get_possible_values().iter().map(|v| v.get_name().to_owned()).collect()
    };
    let several_values = arg.get_num_args().is_some_and(|n| n.max_values() > 1);
    Ok(Argument {
        kind: match (flag, arg.is_positional()) {
            (true, _) => "flag",
            (_, true) => "positional",
            _ => "option",
        }
        .into(),
        flag: arg.get_long().map(|long| format!("--{long}")),
        value_type: value_type(arg).ok_or_else(|| undocumented(&format!("The type of {name}")))?.into(),
        required: arg.is_required_set(),
        repeatable: matches!(arg.get_action(), ArgAction::Append) || several_values,
        default: arg.get_default_values().first().filter(|_| !flag).map(|v| v.to_string_lossy().into_owned()),
        values,
        conflicts_with: command.get_arg_conflicts_with(arg).into_iter().map(spelling).collect(),
        description: arg.get_help().ok_or_else(|| undocumented(&name))?.to_string(),
        name,
    })
}

fn value_type(arg: &Arg) -> Option<&'static str> {
    let actual = arg.get_value_parser().type_id();
    let enums = [
        TypeId::of::<ImportKind>(),
        TypeId::of::<JobState>(),
        TypeId::of::<Permission>(),
        TypeId::of::<args::Preset>(),
        TypeId::of::<SkillTarget>(),
        TypeId::of::<SkillScope>(),
    ];
    if enums.iter().any(|t| actual == *t) {
        return Some("enum");
    }
    let known = [
        (TypeId::of::<bool>(), "boolean"),
        (TypeId::of::<String>(), "string"),
        (TypeId::of::<PathBuf>(), "path"),
        (TypeId::of::<u32>(), "integer"),
        (TypeId::of::<u64>(), "integer"),
        (TypeId::of::<JobId>(), "job_id"),
        (TypeId::of::<BatchId>(), "batch_id"),
        (TypeId::of::<ApprovalId>(), "approval_id"),
        (TypeId::of::<Cursor>(), "cursor"),
    ];
    known.iter().find(|(t, _)| actual == *t).map(|(_, name)| *name)
}

/// Taken from the schema, which always has every code.
fn error_codes() -> Vec<ErrorInfo> {
    fn collect(value: &Value, found: &mut Vec<ErrorInfo>) {
        match value {
            Value::String(_) => {
                if let Ok(code) = serde_json::from_value::<ErrorCode>(value.clone()) {
                    let exit_code = code.exit_code() as u8;
                    found.push(ErrorInfo { code, exit_code, retryable: code.retryable_by_default() });
                }
            }
            Value::Array(items) => items.iter().for_each(|v| collect(v, found)),
            Value::Object(fields) => fields.values().for_each(|v| collect(v, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    collect(schemars::schema_for!(ErrorCode).as_value(), &mut found);
    found
}

fn overview(description: &Description) -> String {
    let rows = description.commands.iter().map(|c| [c.command.clone(), c.summary.clone()]);
    let list = crate::text::table(["COMMAND", "SUMMARY"], rows);
    format!("{list}\n\nUse `frameport describe --json` for arguments, exit codes and schemas.")
}

fn markdown(d: &Description) -> String {
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let codes = |list: &[u8]| list.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
    let mut out = format!(
        "# Command reference\n\nFrameport {}. Generated from the command definitions.\n\n",
        d.version
    );
    let rows = |title: &str, args: &[Argument]| {
        if args.is_empty() {
            return String::new();
        }
        let mut out = format!(
            "| {title} | Type | Required | Default | Description |\n| --- | --- | --- | --- | --- |\n"
        );
        for a in args {
            let mut kind = a.value_type.clone();
            if !a.values.is_empty() {
                kind = a.values.iter().map(|v| format!("`{v}`")).collect::<Vec<_>>().join(", ");
            }
            if a.repeatable {
                kind.push_str(", repeatable");
            }
            let mut description = format!("{}.", a.description.trim_end_matches('.'));
            if !a.conflicts_with.is_empty() {
                let others: Vec<String> = a.conflicts_with.iter().map(|c| format!("`{c}`")).collect();
                let _ = write!(description, " Not with {}.", others.join(", "));
            }
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} |",
                a.flag.clone().unwrap_or_else(|| a.name.to_uppercase()),
                cell(&kind),
                if a.required { "yes" } else { "no" },
                a.default.as_ref().map_or(String::new(), |d| format!("`{d}`")),
                cell(&description)
            );
        }
        out.push('\n');
        out
    };
    out.push_str(&rows("Global option", &d.global_arguments));
    for c in &d.commands {
        let _ = write!(out, "## `frameport {}`\n\n{}.\n\n", c.command, c.summary.trim_end_matches('.'));
        if let Some(details) = &c.details {
            let _ = write!(out, "{details}\n\n");
        }
        let _ = write!(out, "```sh\n{}\n```\n\n", c.usage);
        out.push_str(&rows("Argument", &c.arguments));
        for group in &c.exactly_one_of {
            let names: Vec<String> = group.iter().map(|n| format!("`{n}`")).collect();
            let _ = write!(out, "Give exactly one of {}.\n\n", names.join(", "));
        }
        if !c.constraints.is_empty() {
            let _ = write!(out, "{}\n\n", c.constraints.join(" "));
        }
        let schemas: Vec<String> = c.output_schemas.iter().map(|s| format!("`{s}`")).collect();
        let schemas = schemas.join(", ");
        let output = match c.output_format.as_str() {
            "jsonl" => format!("one {schemas} per line with `--jsonl`"),
            "json_schema" => format!("a JSON Schema, or a {schemas} without NAME"),
            "mcp" => "the MCP protocol".into(),
            _ => format!("one value with `--json`. Schema: {schemas}"),
        };
        let _ = write!(out, "Output: {output}. Exit codes: {}.\n\n", codes(&c.exit_codes));
    }
    out.push_str("## Exit codes\n\n| Code | Name | Meaning |\n| --- | --- | --- |\n");
    for e in &d.exit_codes {
        let name = serde_json::to_value(e.name).unwrap_or_default();
        let _ = writeln!(out, "| {} | `{}` | {} |", e.code, name.as_str().unwrap_or_default(), e.meaning);
    }
    out.push_str("\n## Error codes\n\n| Code | Exit code | Usually retryable |\n| --- | --- | --- |\n");
    for e in &d.error_codes {
        let code = serde_json::to_value(e.code).unwrap_or_default();
        let retryable = if e.retryable { "yes" } else { "no" };
        let _ = writeln!(out, "| `{}` | {} | {retryable} |", code.as_str().unwrap_or_default(), e.exit_code);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_and_argument_has_metadata() {
        Cli::command().debug_assert();
        // Fails for a command, argument type or help text that is missing.
        let all = describe(&[]).unwrap();
        for meta in COMMANDS {
            assert!(all.commands.iter().any(|c| c.command == meta.command), "{} is gone", meta.command);
        }
        assert_eq!(all.commands.len(), COMMANDS.len());
        for name in all.commands.iter().flat_map(|c| c.input_schemas.iter().chain(&c.output_schemas)) {
            assert!(all.schemas.contains_key(name), "no schema {name}");
        }
        assert_eq!(all.global_arguments[0].flag.as_deref(), Some("--json"));
    }

    #[test]
    fn exit_and_error_codes_are_complete() {
        let all = describe(&[]).unwrap();
        assert!(all.error_codes.len() > 30);
        for error in &all.error_codes {
            assert!(all.exit_codes.iter().any(|e| e.code == error.exit_code), "{:?}", error.code);
        }
        assert!(all.exit_codes.iter().map(|e| e.code).eq(0..=15));
    }

    #[test]
    fn constraints_come_from_the_definitions() {
        let filter = |words: &str| words.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let watch = &describe(&filter("watch")).unwrap().commands[0];
        assert_eq!(watch.exactly_one_of, [["JOB", "--batch"]]);
        let terminal = watch.arguments.iter().find(|a| a.name == "terminal_only").unwrap();
        assert_eq!(
            (terminal.kind.as_str(), terminal.conflicts_with.join(" ").as_str()),
            ("flag", "--progress")
        );
        let jobs = describe(&filter("jobs")).unwrap();
        let state = jobs.commands.iter().flat_map(|c| &c.arguments).find(|a| a.name == "state").unwrap();
        assert_eq!((state.values.len(), state.repeatable), (JobState::ALL.len(), true));
        assert_eq!(describe(&filter("jobs nope")).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn the_reference_covers_every_command() {
        let all = describe(&[]).unwrap();
        let text = markdown(&all);
        for command in &all.commands {
            assert!(text.contains(&format!("## `frameport {}`\n", command.command)));
        }
    }
}
