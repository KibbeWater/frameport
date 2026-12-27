//! Frameport's window and tray. Rendering happens in the service, so closing
//! or losing this app never stops a shot.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// GPUI turns on serde_json's `preserve_order`, which makes `Error` larger than
// in the other crates.
#![allow(clippy::result_large_err)]

mod app;
mod backend;
mod cli;
mod demo;
mod format;
mod instance;
mod launch;
mod local;
mod login;
mod model;
mod profile_edit;
mod quit;
mod theme;
mod tray;
mod ui;
#[cfg(test)]
mod ui_tests;
/// The signed repository that the updater is tested with.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../crates/update/tests/it/support.rs"]
mod update_support;
mod updates;

use app::Options;
use backend::{Backend, Command, Incoming, ServiceConnect};
use clap::Parser;
use frameport_core::{Error, Result};
use frameport_ipc::{Layout, testing::FakeService};
use futures::{StreamExt, channel::mpsc::UnboundedSender};
use gpui_kit::{ActivationPolicy, QuitMode};
use instance::Claim;
use launch::LaunchCheck;
use local::LocalFile;
use std::{path::PathBuf, process::ExitCode, sync::Arc};
use tokio::{runtime::Runtime, sync::mpsc};
use tray::TrayAction;
use updates::Updates;

/// Frameport desktop app
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Start in the tray without a window
    #[arg(long)]
    background: bool,
    /// Show the app with made-up data. Starts no service and saves nothing
    #[arg(long)]
    demo: bool,
}

/// What the window side needs after the client threads have started.
struct Started {
    file: LocalFile,
    login_app: Option<PathBuf>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).with_writer(std::io::stderr).init();
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "the client threads could not start");
            return ExitCode::FAILURE;
        }
    };
    let (to_ui, incoming) = futures::channel::mpsc::unbounded();
    let (commands, received) = mpsc::unbounded_channel();
    let started = if args.demo {
        Ok(Some(start_demo(&runtime, to_ui, received)))
    } else {
        start(&runtime, &args, to_ui, received)
    };
    match started {
        Ok(Some(started)) => {
            let options =
                Options { demo: args.demo, file: started.file, commands, login_app: started.login_app };
            run(options, incoming, args.background);
            ExitCode::SUCCESS
        }
        // Another copy is running.
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "Frameport could not start");
            ExitCode::FAILURE
        }
    }
}

fn start_demo(
    runtime: &Runtime,
    to_ui: UnboundedSender<Incoming>,
    commands: mpsc::UnboundedReceiver<Command>,
) -> Started {
    let demo = demo::DemoHandler::new();
    let _guard = runtime.enter();
    let backend = Backend::new(FakeService::new(demo.clone()), to_ui).with_samples(demo::reports());
    runtime.spawn(backend.run(commands));
    runtime.spawn(demo.play());
    Started { file: LocalFile::Fixed(demo::local_state()), login_app: None }
}

fn start(
    runtime: &Runtime,
    args: &Args,
    to_ui: UnboundedSender<Incoming>,
    commands: mpsc::UnboundedReceiver<Command>,
) -> Result<Option<Started>> {
    let layout = Layout::resolve()?;
    layout.create()?;
    let server = match runtime.block_on(instance::claim(&layout, !args.background))? {
        Claim::First(server) => server,
        Claim::Taken => return Ok(None),
    };
    let show = to_ui.clone();
    runtime.spawn(instance::listen(server, move || {
        // The receiver lives as long as the app.
        let _ = show.unbounded_send(Incoming::Show);
    }));

    let app = std::env::current_exe().map_err(|_| Error::internal("The app could not find its own file."))?;
    let version = env!("CARGO_PKG_VERSION").parse().expect("the package version is valid");
    let check = LaunchCheck::new(&layout, app.clone(), version);
    let login_app = frameport_update::locate_installation(&app, std::env::consts::OS).map(|_| app);
    let file = LocalFile::At(layout.home().join("desktop.json"));
    let service = Arc::new(ServiceConnect::new(layout, cli::find()).with_launch_check(check, to_ui.clone()));
    let updates = Updates::new(service.clone())
        .inspect_err(|error| tracing::warn!(%error, "updates are not available"))
        .ok();
    runtime.spawn(Backend::for_service(service, updates, to_ui).run(commands));
    Ok(Some(Started { file, login_app }))
}

fn run(options: Options, incoming: futures::channel::mpsc::UnboundedReceiver<Incoming>, background: bool) {
    let app = gpui_kit::application().with_assets(theme::AppAssets).with_quit_mode(QuitMode::Explicit);
    app.on_reopen(|cx| app::show_window(cx, None));
    app.run(move |cx| {
        gpui_kit::init(cx);
        theme::init(cx);
        cx.set_app_identity("app.frameport.desktop", "Frameport");
        ui::shell::init(cx);
        let store = app::init(options, cx);
        cx.on_system_notification_response(|response, cx| app::notification_opened(cx, &response.tag));
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                app::window_closed(cx);
            }
        })
        .detach();

        let (from_tray, mut tray_actions) = futures::channel::mpsc::unbounded::<TrayAction>();
        store.update(cx, |s, _| {
            s.install_tray(move |action| {
                // The receiver lives as long as the app.
                let _ = from_tray.unbounded_send(action);
            });
        });
        cx.spawn(async move |cx| {
            while let Some(action) = tray_actions.next().await {
                cx.update(|cx| app::tray_action(cx, action));
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            // One redraw for everything that arrived together.
            let mut incoming = incoming.ready_chunks(64);
            while let Some(messages) = incoming.next().await {
                cx.update(|cx| app::receive(cx, messages));
            }
        })
        .detach();

        if background && store.read(cx).has_tray() {
            cx.set_activation_policy(ActivationPolicy::Accessory);
        } else {
            app::show_window(cx, None);
        }
    });
}
