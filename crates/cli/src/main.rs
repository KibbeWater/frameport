//! The `frameport` command. Every command is non-interactive.

mod args;
mod commands;
mod describe;
mod manifest;
mod mcp;
mod output;
mod schemas;
mod service;
mod service_run;
mod session;
mod skills;
mod test_identity;
mod text;
mod watch;

use args::{Cli, Command};
use clap::{CommandFactory, Parser, error::ErrorKind};
use frameport_core::{Error, ExitCode, Result};
use output::{Format, Reply};
use session::Session;
use std::ffi::OsString;

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    let exit = match Cli::try_parse_from(&args) {
        Ok(cli) if cli.json && matches!(cli.command, Command::Watch(_)) => {
            let message = "`watch` prints a stream. Use --jsonl, or `jobs wait --json` for one final value.";
            usage(&Cli::command().error(ErrorKind::ArgumentConflict, message), &args)
        }
        Ok(cli) => run(cli),
        Err(error) => usage(&error, &args),
    };
    // A pending read of stdin must not keep the process alive.
    std::process::exit(exit as i32)
}

fn run(cli: Cli) -> ExitCode {
    let format = match &cli.command {
        Command::Watch(watch) if watch.jsonl => Format::JsonLines,
        _ if cli.json => Format::Json,
        _ => Format::Text,
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => return output::fail(e.into(), format),
    };
    match runtime.block_on(dispatch(cli)) {
        Ok(Done::Reply(reply)) => output::finish(&reply, format),
        Ok(Done::Streamed(exit)) => exit,
        Err(error) => output::fail(error, format),
    }
}

enum Done {
    Reply(Reply),
    /// Everything has been printed already.
    Streamed(ExitCode),
}

async fn dispatch(cli: Cli) -> Result<Done> {
    // These work without a data directory.
    match cli.command {
        Command::Describe(args) => return describe::run(&args).map(Done::Reply),
        Command::Schema(args) => return schemas::run(args.name.as_deref()).map(Done::Reply),
        Command::Skills(command) => return skills::run(command).map(Done::Reply),
        _ => {}
    }
    let session = &Session::resolve()?;
    let reply = match cli.command {
        Command::Status => commands::status(session).await,
        Command::Workers(command) => commands::workers(session, command).await,
        Command::Capabilities => commands::capabilities(session).await,
        Command::Profiles(command) => commands::profiles(session, command).await,
        Command::Assets(command) => commands::assets(session, command).await,
        Command::Catalog(command) => commands::catalog(session, command).await,
        Command::Validate(args) => commands::validate(session, args).await,
        Command::Submit(args) => commands::submit(session, args).await,
        Command::Jobs(command) => commands::jobs(session, command).await,
        Command::Batches(command) => commands::batches(session, command).await,
        Command::Queue(command) => commands::queue(session, command).await,
        Command::Devices(command) => commands::devices(session, command).await,
        Command::Approvals(command) => commands::approvals(session, command).await,
        Command::Cache(command) => commands::cache(session, command).await,
        Command::Settings(command) => commands::settings(session, command).await,
        Command::Support(command) => commands::support(session, command).await,
        Command::Service(command) => service::command(session, command).await,
        Command::Watch(args) => return watch::watch(session, args).await.map(Done::Streamed),
        Command::Mcp => {
            return mcp::serve(session.clone()).await.map(|()| Done::Streamed(ExitCode::Success));
        }
        Command::Describe(_) | Command::Schema(_) | Command::Skills(_) => {
            unreachable!("handled without a session")
        }
    };
    reply.map(Done::Reply)
}

/// Bad flags, `--help` and `--version`.
fn usage(error: &clap::Error, args: &[OsString]) -> ExitCode {
    let help = matches!(error.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion);
    if help {
        let _ = error.print();
        return ExitCode::Success;
    }
    let given = |flag: &str| args.iter().take_while(|a| *a != "--").any(|a| a == flag);
    let message = match error.kind() {
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            "A command is missing. Run `frameport describe --json` for the list.".to_owned()
        }
        _ => {
            let text = error.render().to_string();
            let end = text.find("\n\nUsage:").or_else(|| text.find("\n\nFor more information"));
            let text = &text[..end.unwrap_or(text.len())];
            text.trim_start_matches("error: ").trim().to_owned()
        }
    };
    let failure = Error::invalid(message);
    if given("--jsonl") && !given("--json") {
        output::fail(failure, Format::JsonLines);
    } else {
        // Clap's own text also shows the usage line.
        let _ = error.print();
        if given("--json") {
            let _ = output::json_line(&output::Failure { error: failure });
        }
    }
    ExitCode::Usage
}
