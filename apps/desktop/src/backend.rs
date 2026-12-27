//! Talks to the service on tokio threads. The window sends commands and gets
//! messages for the model back; nothing on the UI thread waits.

use crate::{
    login,
    model::{Msg, Op, Reply},
    updates::{UpdateCommand, Updates},
};
use async_trait::async_trait;
use frameport_core::{
    Error, ErrorCode, JobId, Result, Stage,
    api::{Request, WatchRequest},
    job::RenderReport,
};
use frameport_ipc::{Client, Connect, Follow, Layout, START_TIMEOUT, connect_or_start};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Mutex, Notify, mpsc};

pub enum Command {
    Call {
        op: Op,
        request: Request,
    },
    /// Watch again after a final failure.
    Reconnect,
    /// Whether a lost service may be started again.
    AllowStart(bool),
    ReadReport {
        job_id: JobId,
        path: PathBuf,
    },
    Update(UpdateCommand),
    LoginItem {
        app: PathBuf,
        enabled: bool,
    },
}

pub enum Incoming {
    Model(Msg),
    /// A second launch, or an approval that needs a look.
    Show,
    /// The update is installed. Start this program after exiting.
    Restart(Option<PathBuf>),
    LoginItemFailed(Error),
}

/// Connects to the service, starting it only while that is wanted. Otherwise
/// the watch would undo an explicit quit.
pub struct ServiceConnect {
    layout: Layout,
    cli: Result<PathBuf>,
    may_start: AtomicBool,
}

impl ServiceConnect {
    pub fn new(layout: Layout, cli: Result<PathBuf>) -> Self {
        Self { layout, cli, may_start: AtomicBool::new(true) }
    }
    pub fn layout(&self) -> &Layout {
        &self.layout
    }
    pub fn allow_start(&self, yes: bool) {
        self.may_start.store(yes, Ordering::SeqCst);
    }
    pub fn may_start(&self) -> bool {
        self.may_start.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Connect for ServiceConnect {
    async fn connect(&self) -> Result<Client> {
        match &self.cli {
            Ok(cli) if self.may_start() => connect_or_start(&self.layout, cli, START_TIMEOUT).await,
            Ok(_) => Client::connect(&self.layout).await,
            // A service started by hand still works.
            Err(missing) => Client::connect(&self.layout)
                .await
                .map_err(|e| if e.code == ErrorCode::ServiceUnavailable { missing.clone() } else { e }),
        }
    }
}

#[cfg(test)]
pub fn unavailable(message: &str) -> Error {
    Error::new(ErrorCode::ServiceUnavailable, Stage::Request, message)
}

pub struct Backend {
    connect: Arc<dyn Connect>,
    /// Absent in demo mode.
    service: Option<Arc<ServiceConnect>>,
    updates: Option<Arc<Updates>>,
    to_ui: UnboundedSender<Incoming>,
    client: Mutex<Option<Client>>,
    rewatch: Notify,
    /// Reports that exist without a file, in demo mode.
    samples: HashMap<JobId, RenderReport>,
}

impl Backend {
    pub fn new(connect: Arc<dyn Connect>, to_ui: UnboundedSender<Incoming>) -> Self {
        Self {
            connect,
            service: None,
            updates: None,
            to_ui,
            client: Mutex::new(None),
            rewatch: Notify::new(),
            samples: HashMap::new(),
        }
    }

    pub fn with_samples(self, samples: HashMap<JobId, RenderReport>) -> Self {
        Self { samples, ..self }
    }

    pub fn for_service(
        service: Arc<ServiceConnect>,
        updates: Option<Updates>,
        to_ui: UnboundedSender<Incoming>,
    ) -> Self {
        let backend = Self::new(service.clone(), to_ui);
        Self { service: Some(service), updates: updates.map(Arc::new), ..backend }
    }

    /// Runs until the window side drops its sender.
    pub async fn run(self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let this = Arc::new(self);
        let watch = tokio::spawn(this.clone().watch());
        while let Some(command) = commands.recv().await {
            match command {
                Command::Reconnect => this.rewatch.notify_one(),
                Command::AllowStart(yes) => {
                    if let Some(service) = &this.service {
                        service.allow_start(yes);
                    }
                }
                other => {
                    let this = this.clone();
                    tokio::spawn(async move { this.handle(other).await });
                }
            }
        }
        watch.abort();
    }

    fn send(&self, msg: Msg) {
        // The receiver lives as long as the app.
        let _ = self.to_ui.unbounded_send(Incoming::Model(msg));
    }

    async fn handle(&self, command: Command) {
        match command {
            Command::Call { op, request } => {
                let result = self.call(&request).await;
                self.send(Msg::Reply { op, request, result });
            }
            Command::ReadReport { job_id, path } => {
                let result = match self.samples.get(&job_id) {
                    Some(report) => Ok(Box::new(report.clone())),
                    None => read_report(&path).await,
                };
                self.send(Msg::Report { job_id, result });
            }
            Command::Update(command) => match &self.updates {
                Some(updates) => updates.run(command, &self.to_ui).await,
                None => self
                    .send(Msg::Update { state: crate::model::UpdateState::NotConfigured, last_check: None }),
            },
            Command::LoginItem { app, enabled } => {
                let done = tokio::task::spawn_blocking(move || login::set(&app, enabled)).await;
                if let Ok(Err(error)) = done {
                    let _ = self.to_ui.unbounded_send(Incoming::LoginItemFailed(error));
                }
            }
            Command::Reconnect | Command::AllowStart(_) => {}
        }
    }

    async fn call(&self, request: &Request) -> Result<Reply> {
        let client = {
            let mut client = self.client.lock().await;
            match &*client {
                Some(c) if c.is_connected() => c.clone(),
                _ => client.insert(self.connect.connect().await?).clone(),
            }
        };
        let value = client.call::<Value>(request.clone()).await?;
        Reply::decode(request, value)
    }

    async fn watch(self: Arc<Self>) {
        loop {
            let request = WatchRequest {
                job_id: None,
                batch_id: None,
                after: None,
                terminal_only: false,
                progress: true,
            };
            let mut follow = Follow::new(self.connect.clone(), request);
            while let Some(update) = follow.next().await {
                match update {
                    Ok(update) => self.send(Msg::Watch(update)),
                    // The journal was trimmed. A new watch starts with a snapshot.
                    Err(e) if e.code == ErrorCode::CursorExpired => break,
                    Err(error) => {
                        self.send(Msg::WatchFailed(error));
                        self.rewatch.notified().await;
                        break;
                    }
                }
            }
        }
    }
}

async fn read_report(path: &std::path::Path) -> Result<Box<RenderReport>> {
    // Reports are a few kilobytes. Anything huge is not one.
    const MAX: u64 = 4 * 1024 * 1024;
    let missing = || {
        Error::new(
            ErrorCode::InputMissing,
            Stage::Request,
            "The report is no longer next to the video. Save a copy of the shot to get it again.",
        )
    };
    let meta = tokio::fs::metadata(path).await.map_err(|_| missing())?;
    let damaged =
        || Error::invalid("The report next to the video is damaged. Save a copy of the shot instead.");
    if meta.len() > MAX {
        return Err(damaged());
    }
    let bytes = tokio::fs::read(path).await.map_err(|_| missing())?;
    serde_json::from_slice(&bytes).map_err(|_| damaged())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppModel, Connection, OpState};
    use frameport_core::{Cursor, event::EventBody, job::JobState};
    use frameport_ipc::testing::{FakeHandler, FakeService, job};
    use futures::{StreamExt, channel::mpsc::UnboundedReceiver};
    use std::time::Duration;

    struct App {
        model: AppModel,
        incoming: UnboundedReceiver<Incoming>,
        commands: mpsc::UnboundedSender<Command>,
    }

    impl App {
        fn new(connect: Arc<dyn Connect>) -> Self {
            let (to_ui, incoming) = futures::channel::mpsc::unbounded();
            let (commands, received) = mpsc::unbounded_channel();
            tokio::spawn(Backend::new(connect, to_ui).run(received));
            Self { model: AppModel::default(), incoming, commands }
        }
        async fn until(&mut self, done: impl Fn(&AppModel) -> bool) {
            tokio::time::timeout(Duration::from_secs(120), async {
                while !done(&self.model) {
                    let Some(Incoming::Model(msg)) = self.incoming.next().await else { panic!() };
                    self.model.apply(msg);
                }
            })
            .await
            .expect("the model reaches the expected state");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn follows_the_service_through_a_restart_and_an_expired_journal() {
        let handler = FakeHandler::new();
        handler.put_job(job("a", JobState::Queued));
        let service = FakeService::new(handler.clone());
        let mut app = App::new(service.clone());
        app.until(|m| m.is_online() && m.jobs.len() == 1).await;

        let step = |state| EventBody::JobState { batch_id: None, job_id: "a".into(), attempt: 1, state };
        handler.push(step(JobState::Preparing));
        app.until(|m| m.jobs[0].state == JobState::Preparing).await;

        service.stop();
        app.until(|m| matches!(m.connection, Connection::Offline { final_: false, .. })).await;
        handler.push(step(JobState::Rendering));
        handler.push(step(JobState::Validating));
        handler.expire_before(Cursor(3));
        service.start();
        app.until(|m| m.is_online() && m.jobs[0].state == JobState::Validating).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_is_final_until_asked_again() {
        struct Refuses(Arc<FakeService>, AtomicBool);
        #[async_trait]
        impl Connect for Refuses {
            async fn connect(&self) -> Result<Client> {
                if self.1.swap(true, Ordering::SeqCst) {
                    return self.0.connect().await;
                }
                Err(Error::new(ErrorCode::ProtocolMismatch, Stage::Request, "Too old."))
            }
        }
        let connect = Refuses(FakeService::new(FakeHandler::new()), AtomicBool::new(false));
        let mut app = App::new(Arc::new(connect));
        app.until(|m| matches!(m.connection, Connection::Offline { final_: true, .. })).await;
        app.commands.send(Command::Reconnect).ok().unwrap();
        app.until(AppModel::is_online).await;
    }

    #[tokio::test]
    async fn calls_answer_with_their_result_or_error() {
        let handler = FakeHandler::new();
        handler.respond_once("queue.pause", Err::<(), _>(Error::invalid("No.")));
        let mut app = App::new(FakeService::new(handler));
        let call = |op: Op, request| Command::Call { op, request };
        app.model.begin(Op::Pause);
        app.commands.send(call(Op::Pause, Request::QueuePause)).ok().unwrap();
        app.until(|m| matches!(m.op(&Op::Pause), Some(OpState::Failed(_)))).await;
        app.commands.send(call(Op::Resume, Request::Status)).ok().unwrap();
        app.until(|m| m.status.is_some()).await;
    }

    #[tokio::test]
    async fn without_the_cli_the_reason_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::at(dir.path()).unwrap();
        let connect = ServiceConnect::new(layout, Err(unavailable("The program is missing.")));
        assert_eq!(connect.connect().await.err().unwrap().message, "The program is missing.");
    }

    #[tokio::test]
    async fn a_missing_or_damaged_report_is_explained_without_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        assert_eq!(read_report(&path).await.unwrap_err().code, ErrorCode::InputMissing);
        std::fs::write(&path, "{}").unwrap();
        let error = read_report(&path).await.unwrap_err();
        assert!(!error.message.contains("a.json"));
    }
}
