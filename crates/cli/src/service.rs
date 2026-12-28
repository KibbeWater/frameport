//! `service run`, `status` and `stop`.

use crate::{args, output::Reply, service_run, session::Session, text};
use frameport_core::{
    ErrorCode, Result,
    api::{Empty, Request, Status, StopMode},
};
use frameport_ipc::Client;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Debug, Serialize, JsonSchema)]
pub struct ServiceState {
    pub running: bool,
    /// A stop was accepted. The service exits when its work allows.
    pub stopping: bool,
    /// Socket path or pipe name of the local API. It can change when the
    /// service starts for the first time.
    pub endpoint: String,
    /// `null` when the service is not running.
    pub status: Option<Status>,
}

pub async fn status_or_stop(session: &Session, command: Command) -> Result<Reply> {
    let layout = session.layout();
    let mut state = ServiceState {
        running: false,
        stopping: false,
        endpoint: layout.endpoint().to_string_lossy().into_owned(),
        status: None,
    };
    let client = match Client::connect(layout).await {
        Ok(client) => client,
        Err(e) if e.code == ErrorCode::ServiceUnavailable => {
            return Reply::new(&state, text::service(&state));
        }
        Err(e) => return Err(e),
    };
    match client.call(Request::Status).await {
        Ok(status) => state.status = Some(status),
        // It was closing and took the connection without answering.
        Err(e) if e.code == ErrorCode::ServiceUnavailable => {
            return Reply::new(&state, text::service(&state));
        }
        Err(e) => return Err(e),
    }
    state.running = true;
    if let Command::Stop(mode) = command {
        client.call::<Empty>(Request::ServiceStop { mode }).await?;
        state.stopping = true;
    }
    Reply::new(&state, text::service(&state))
}

pub enum Command {
    Status,
    Stop(StopMode),
}

pub async fn command(session: &Session, command: args::Service) -> Result<Reply> {
    let command = match command {
        args::Service::Run => {
            service_run::run(session).await?;
            return Reply::new(&Empty {}, "The service stopped.");
        }
        args::Service::Status => Command::Status,
        args::Service::Stop { now } => Command::Stop(if now { StopMode::Now } else { StopMode::Drain }),
    };
    status_or_stop(session, command).await
}
