//! Talks to the service on tokio threads. The window sends commands and gets
//! messages for the model back; nothing on the UI thread waits.

use crate::{
    launch::LaunchCheck,
    login,
    model::{Change, Edit, Msg, Op, Reply},
    updates::{UpdateCommand, Updates},
};
use async_trait::async_trait;
use frameport_core::{
    Error, ErrorCode, JobId, Result, Stage,
    api::{Request, Settings, WatchRequest},
    job::RenderReport,
    profile::{ProfileRevision, ProfileSpec},
};
use frameport_ipc::{Client, Connect, Follow, Layout, START_TIMEOUT, connect_or_start};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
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
    Edit(Change),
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
        /// The user just changed it. Otherwise the app has started.
        chosen: bool,
    },
}

pub enum Incoming {
    Model(Msg),
    /// A second launch, or an approval that needs a look.
    Show,
    /// An update was installed or undone. Start this program after exiting.
    Restart(Option<PathBuf>),
    LoginItemFailed(Error),
}

/// Connects to the service, starting it only while that is wanted. Otherwise
/// the watch would undo an explicit quit.
pub struct ServiceConnect {
    layout: Layout,
    cli: Result<PathBuf>,
    may_start: AtomicBool,
    launch: Option<(LaunchCheck, UnboundedSender<Incoming>)>,
}

impl ServiceConnect {
    pub fn new(layout: Layout, cli: Result<PathBuf>) -> Self {
        Self { layout, cli, may_start: AtomicBool::new(true), launch: None }
    }
    /// Asks the window side for a restart if this version was rolled back.
    pub fn with_launch_check(self, check: LaunchCheck, to_ui: UnboundedSender<Incoming>) -> Self {
        Self { launch: Some((check, to_ui)), ..self }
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

    /// The service undoes a failed update when it is started often enough. If
    /// it never gets that far, the app does it.
    async fn start(&self, cli: &Path) -> Result<Client> {
        const STARTS: u32 = 3;
        let mut failed = 0;
        loop {
            let result = connect_or_start(&self.layout, cli, START_TIMEOUT).await;
            let Some((check, _)) = &self.launch else { return result };
            let unavailable = matches!(&result, Err(e) if e.code == ErrorCode::ServiceUnavailable);
            if !unavailable || failed == STARTS || !check.is_pending() {
                return result;
            }
            failed += 1;
            if failed == STARTS {
                if let Err(error) = check.undo(&self.layout).await {
                    tracing::error!(%error, "the update could not be undone");
                    return result;
                }
                tracing::error!("the update did not work and was rolled back");
            }
        }
    }
}

#[async_trait]
impl Connect for ServiceConnect {
    async fn connect(&self) -> Result<Client> {
        let result = match &self.cli {
            Ok(cli) if self.may_start() => self.start(cli).await,
            Ok(_) => Client::connect(&self.layout).await,
            // A service started by hand still works.
            Err(missing) => Client::connect(&self.layout)
                .await
                .map_err(|e| if e.code == ErrorCode::ServiceUnavailable { missing.clone() } else { e }),
        };
        if let Some((check, to_ui)) = &self.launch
            && let Some(program) = check.replacement()
        {
            // The receiver lives as long as the app.
            let _ = to_ui.unbounded_send(Incoming::Restart(Some(program)));
        }
        result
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
        let (edits, received) = mpsc::unbounded_channel();
        tokio::spawn(this.clone().edit(received));
        while let Some(command) = commands.recv().await {
            match command {
                Command::Reconnect => this.rewatch.notify_one(),
                // Received until this function drops the sender.
                Command::Edit(change) => drop(edits.send(change)),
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
            Command::LoginItem { app, enabled, chosen } => {
                let change = if chosen { login::set } else { login::restore };
                let done = tokio::task::spawn_blocking(move || change(&app, enabled)).await;
                if let Ok(Err(error)) = done {
                    let _ = self.to_ui.unbounded_send(Incoming::LoginItemFailed(error));
                }
            }
            Command::Reconnect | Command::AllowStart(_) | Command::Edit(_) => {}
        }
    }

    /// One after the other, because each builds on the one before.
    async fn edit(self: Arc<Self>, mut changes: mpsc::UnboundedReceiver<Change>) {
        while let Some(change) = changes.recv().await {
            self.send(match change {
                Change::Settings(edit) => Msg::SettingsEdited(self.edit_settings(&edit).await),
                Change::Profile(name, edit) => Msg::ProfileEdited(self.edit_profile(name, &edit).await),
            });
        }
    }

    async fn edit_settings(&self, edit: &Edit<Settings>) -> Result<Box<Settings>> {
        let client = self.client().await?;
        let current: Settings = client.call(Request::SettingsGet).await?;
        let mut wanted = current.clone();
        edit.apply(&mut wanted);
        if wanted == current {
            return Ok(Box::new(current));
        }
        client.call(Request::SettingsSet(Box::new(wanted))).await.map(Box::new)
    }

    async fn edit_profile(&self, name: String, edit: &Edit<ProfileSpec>) -> Result<Box<ProfileRevision>> {
        let client = self.client().await?;
        let current: ProfileRevision = client.call(Request::ProfilesGet { profile: name }).await?;
        let mut wanted = current.spec.clone();
        edit.apply(&mut wanted);
        if wanted == current.spec {
            return Ok(Box::new(current));
        }
        client.call(Request::ProfilesSave { spec: Box::new(wanted) }).await.map(Box::new)
    }

    async fn client(&self) -> Result<Client> {
        let mut client = self.client.lock().await;
        Ok(match &*client {
            Some(c) if c.is_connected() => c.clone(),
            _ => client.insert(self.connect.connect().await?).clone(),
        })
    }

    async fn call(&self, request: &Request) -> Result<Reply> {
        let value = self.client().await?.call::<Value>(request.clone()).await?;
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

    /// Neither service works here, so only the files and messages are checked.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn an_update_whose_service_never_runs_is_undone_and_the_app_gives_way() {
        use std::{fs, os::unix::fs::MetadataExt};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Applications");
        let (app, workspace) = (folder.join("Frameport.app"), folder.join(".frameport-update"));
        let program = app.join("Contents/MacOS/Frameport");
        for (bundle, content) in [(&app, "new"), (&workspace.join("Frameport.app"), "old")] {
            fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
            fs::write(bundle.join("Contents/MacOS/Frameport"), content).unwrap();
        }
        let layout = Layout::at(dir.path().join("data")).unwrap();
        let updates = layout.home().join("updates");
        fs::create_dir_all(updates.join("rollback/state")).unwrap();
        fs::write(updates.join("rollback/state/state.sqlite"), "old state").unwrap();
        fs::write(layout.state_db(), "new state").unwrap();
        let record = serde_json::json!({
            "from": "1.0.0", "to": "1.1.0", "install_path": app,
            "method": {
                "kind": "swap", "workspace": workspace, "new_bundle": fs::metadata(&app).unwrap().ino()
            },
            "phase": "installing", "attempts": 0
        });
        let install = updates.join("install.json");
        fs::write(&install, record.to_string()).unwrap();

        // It ends at once, whatever it is asked to do.
        let cli = PathBuf::from("/usr/bin/true");
        let (to_ui, mut incoming) = futures::channel::mpsc::unbounded();
        let connect = |program: &PathBuf| {
            let check = LaunchCheck::new(&layout, program.clone(), "1.1.0".parse().unwrap());
            ServiceConnect::new(layout.clone(), Ok(cli.clone())).with_launch_check(check, to_ui.clone())
        };

        // A development build is not part of the update.
        let stranger = connect(&dir.path().join("target/frameport-desktop"));
        stranger.connect().await.err().unwrap();
        assert!(install.exists() && incoming.try_recv().is_err());

        let updated = connect(&program);
        updated.connect().await.err().unwrap();
        assert_eq!(fs::read_to_string(&program).unwrap(), "old");
        assert_eq!(fs::read_to_string(layout.state_db()).unwrap(), "old state");
        assert!(!install.exists());
        let Ok(Incoming::Restart(Some(next))) = incoming.try_recv() else { panic!("no restart") };
        assert_eq!(next, app);
        updated.connect().await.err().unwrap();
        assert!(incoming.try_recv().is_err());

        // Someone who installs the failed version again can use it.
        connect(&program).connect().await.err().unwrap();
        assert!(incoming.try_recv().is_err());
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
