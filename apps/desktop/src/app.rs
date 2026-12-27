//! The state behind every window and the tray, and everything a click can do.

use crate::{
    backend::{Command, Incoming},
    format,
    local::{LocalFile, LocalState},
    model::{AppModel, Edit, Effect, Msg, Notice, Op, Screen, UPDATE_NOTICE, UpdateState},
    quit::{Choice, QuitFlow, Step, Work},
    tray::{self, Tray, TrayAction},
    ui::shell,
    updates::UpdateCommand,
};
use frameport_core::{
    Error, ErrorCode, JobId,
    api::{Request, Settings, StopMode},
    profile::ProfileSpec,
};
use frameport_ipc::Update;
use gpui_kit::{
    ActivationPolicy, AnyWindowHandle, App, AppContext, Context, Entity, EventEmitter, Global,
    SystemNotification,
};
use std::{collections::HashSet, path::PathBuf, time::Duration};
use tokio::sync::mpsc;

/// A stopped idle service answers at once. Do not wait longer if it does not.
const STOP_GRACE: Duration = Duration::from_secs(2);
const DAY: Duration = Duration::from_secs(86_400);

pub enum StoreEvent {
    Navigate(Screen),
    AskQuit(Work),
}

pub struct Store {
    pub model: AppModel,
    pub local: LocalState,
    pub quit: QuitFlow,
    /// The profile that Profiles and Library work on.
    pub profile: Option<String>,
    /// Problems of the app itself, not of the service.
    pub login_error: Option<Error>,
    pub demo: bool,
    file: LocalFile,
    commands: mpsc::UnboundedSender<Command>,
    tray: Option<Tray>,
    window: WindowState,
    /// Set for installed copies only, so a development build never registers.
    login_app: Option<PathBuf>,
    login_set: Option<bool>,
    update_checks_started: bool,
    requested_reports: HashSet<JobId>,
}

#[derive(Clone, Copy)]
enum WindowState {
    Closed,
    Opening,
    Open(AnyWindowHandle),
}

impl EventEmitter<StoreEvent> for Store {}

struct Handle(Entity<Store>);
impl Global for Handle {}

pub fn store(cx: &App) -> Entity<Store> {
    cx.global::<Handle>().0.clone()
}

pub struct Options {
    pub demo: bool,
    pub file: LocalFile,
    pub commands: mpsc::UnboundedSender<Command>,
    pub login_app: Option<PathBuf>,
}

pub fn init(options: Options, cx: &mut App) -> Entity<Store> {
    let local = options.file.load();
    let mut model = AppModel::default();
    model.shader_controls = local.shader_controls.clone();
    let store = cx.new(|_| Store {
        model,
        local,
        quit: QuitFlow::default(),
        profile: None,
        login_error: None,
        demo: options.demo,
        file: options.file,
        commands: options.commands,
        tray: None,
        window: WindowState::Closed,
        login_app: options.login_app,
        login_set: None,
        update_checks_started: false,
        requested_reports: HashSet::new(),
    });
    cx.set_global(Handle(store.clone()));
    store
}

/// Sends a request to the service. Its state shows under `op`.
pub fn call(cx: &mut App, op: Op, request: Request) {
    store(cx).update(cx, |s, cx| {
        s.call(op, request);
        cx.notify();
    });
}

pub fn send(cx: &mut App, command: Command) {
    store(cx).update(cx, |s, _| s.send(command));
}

/// Changes the settings here at once and in the service right after.
pub fn edit_settings(cx: &mut App, edit: impl Fn(&mut Settings) + Send + Sync + 'static) {
    store(cx).update(cx, |s, cx| {
        let effect = s.model.edit_settings(Edit::new(edit));
        s.perform(effect.into_iter().collect(), cx);
        cx.notify();
    });
}

/// Saves a new profile and selects it.
pub fn create_profile(cx: &mut App, spec: ProfileSpec) {
    store(cx).update(cx, |s, cx| {
        s.profile = Some(spec.name.clone());
        s.call(Op::SaveProfile, Request::ProfilesSave { spec: Box::new(spec) });
        cx.notify();
    });
}

/// Changes a profile here at once and in the service right after.
pub fn edit_profile(cx: &mut App, name: &str, edit: impl Fn(&mut ProfileSpec) + Send + Sync + 'static) {
    store(cx).update(cx, |s, cx| {
        s.profile = Some(name.to_owned());
        let effect = s.model.edit_profile(name, Edit::new(edit));
        s.perform(effect.into_iter().collect(), cx);
        cx.notify();
    });
}

pub fn navigate(cx: &mut App, screen: Screen) {
    store(cx).update(cx, |_, cx| cx.emit(StoreEvent::Navigate(screen)));
}

pub fn request_quit(cx: &mut App) {
    let store = store(cx);
    let asks = store.update(cx, |s, cx| {
        let step = s.quit.request(s.model.is_online(), Work::of(&s.model));
        match step {
            Step::Ask(work) => Some(work),
            step => {
                s.step(step, cx);
                None
            }
        }
    });
    if let Some(work) = asks {
        show_window(cx, None);
        // A window that is only now opening asks by itself.
        store.update(cx, |_, cx| cx.emit(StoreEvent::AskQuit(work)));
    }
}

pub fn choose_quit(cx: &mut App, choice: Choice) {
    store(cx).update(cx, |s, cx| {
        let step = s.quit.choose(choice);
        s.step(step, cx);
    });
}

pub fn finish_onboarding(cx: &mut App) {
    store(cx).update(cx, |s, cx| {
        s.local.onboarded = true;
        s.save_local();
        s.sync_login();
        cx.notify();
    });
}

/// Brings the window forward, or opens it again. Must not run while the window
/// handles an event, so actions defer it.
pub fn show_window(cx: &mut App, screen: Option<Screen>) {
    match store(cx).read(cx).window {
        WindowState::Open(handle) => {
            if let Err(error) = handle.update(cx, |_, window, _| window.activate_window()) {
                tracing::warn!(%error, "the window could not be brought forward");
            }
            cx.activate(true);
            if let Some(screen) = screen {
                navigate(cx, screen);
            }
            return;
        }
        WindowState::Opening => return,
        WindowState::Closed => {}
    }
    store(cx).update(cx, |s, _| s.window = WindowState::Opening);
    cx.set_activation_policy(ActivationPolicy::Regular);
    let opening = shell::open(screen.unwrap_or(Screen::Overview), cx);
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| {
            let window = match opened {
                Ok(handle) => WindowState::Open(handle),
                Err(error) => {
                    tracing::error!(%error, "the window could not be opened");
                    WindowState::Closed
                }
            };
            store(cx).update(cx, |s, _| s.window = window);
            cx.activate(true);
        });
    })
    .detach();
}

pub fn close_window(cx: &mut App) {
    if let WindowState::Open(handle) = store(cx).read(cx).window {
        // It may be closing already.
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Closing the window leaves the tray and all renders running.
pub fn window_closed(cx: &mut App) {
    let has_tray = store(cx).update(cx, |s, _| {
        s.window = WindowState::Closed;
        // The dialog went away with the window.
        s.quit.choose(Choice::Cancel);
        s.tray.is_some()
    });
    if has_tray {
        cx.set_activation_policy(ActivationPolicy::Accessory);
    } else {
        // Without a tray nothing would be left to click. The service goes on.
        cx.quit();
    }
}

pub fn tray_action(cx: &mut App, action: TrayAction) {
    match action {
        TrayAction::Pause => call(cx, Op::Pause, Request::QueuePause),
        TrayAction::Resume => call(cx, Op::Resume, Request::QueueResume),
        TrayAction::CancelShot => {
            let active = store(cx).read(cx).tray_view().cancel;
            if let Some(job_id) = active {
                call(cx, Op::Cancel(job_id.clone()), Request::JobsCancel { job_id });
            }
        }
        TrayAction::Open => show_window(cx, None),
        TrayAction::Settings => show_window(cx, Some(Screen::Settings)),
        TrayAction::Quit => request_quit(cx),
    }
}

/// Where a notification leads.
pub fn notification_opened(cx: &mut App, tag: &str) {
    let screen = if tag.starts_with("approval:") {
        Screen::Devices
    } else if tag == UPDATE_NOTICE {
        Screen::Settings
    } else {
        Screen::History
    };
    show_window(cx, Some(screen));
}

pub fn receive(cx: &mut App, incoming: Vec<Incoming>) {
    let store = store(cx);
    for incoming in incoming {
        match incoming {
            Incoming::Show => show_window(cx, None),
            Incoming::Restart(program) => {
                match program {
                    Some(program) => {
                        cx.set_restart_path(program);
                        cx.restart();
                    }
                    None => cx.quit(),
                }
                return;
            }
            Incoming::LoginItemFailed(error) => store.update(cx, |s, _| {
                s.login_error = Some(error);
                s.login_set = None;
            }),
            Incoming::Model(msg) => store.update(cx, |s, cx| s.apply(msg, cx)),
        }
    }
    store.update(cx, |s, cx| {
        s.refresh_tray();
        cx.notify();
    });
}

impl Store {
    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            tracing::error!("the client thread has stopped");
        }
    }

    fn call(&mut self, op: Op, request: Request) {
        self.model.begin(op.clone());
        self.send(Command::Call { op, request });
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    /// False for development builds and demos, which must not leave a login
    /// item behind.
    pub fn can_start_at_login(&self) -> bool {
        self.login_app.is_some()
    }

    pub fn update(&mut self, command: UpdateCommand) {
        self.model.begin(Op::Update);
        self.send(Command::Update(command));
    }

    /// Loads a report once per job. A failure stays visible until asked again.
    pub fn load_report(&mut self, job_id: &JobId) {
        let Some(artifacts) = self.model.job(job_id).and_then(|j| j.artifacts.as_ref()) else { return };
        let path = PathBuf::from(&artifacts.report);
        if path.is_absolute() && self.requested_reports.insert(job_id.clone()) {
            self.model.begin(Op::Report(job_id.clone()));
            self.send(Command::ReadReport { job_id: job_id.clone(), path });
        }
    }

    pub fn seen_failures(&mut self) {
        if !self.model.unseen_failures.is_empty() {
            self.model.unseen_failures.clear();
            self.refresh_tray();
        }
    }

    pub fn install_tray(&mut self, on_action: impl Fn(TrayAction) + Send + Sync + 'static) {
        match Tray::new(self.tray_view(), on_action) {
            Ok(tray) => self.tray = Some(tray),
            Err(error) => tracing::warn!(%error, "continuing without a tray icon"),
        }
    }

    fn tray_view(&self) -> tray::TrayView {
        tray::view(&self.model, self.quit, format::now_ms())
    }

    fn refresh_tray(&mut self) {
        let view = self.tray_view();
        if let Some(tray) = &mut self.tray
            && let Err(error) = tray.show(view)
        {
            tracing::warn!(%error, "tray update");
        }
    }

    fn apply(&mut self, msg: Msg, cx: &mut Context<Self>) {
        let step = match &msg {
            Msg::Watch(Update::Disconnected(_)) | Msg::WatchFailed(_) => self.quit.service_gone(),
            Msg::Reply { op: Op::Stop, result: Ok(_), .. } => self.quit.stop_accepted(),
            // It stopped before it could answer.
            Msg::Reply { op: Op::Stop, result: Err(e), .. }
                if matches!(e.code, ErrorCode::StreamError | ErrorCode::ServiceUnavailable) =>
            {
                self.quit.service_gone()
            }
            Msg::Reply { op: Op::Stop, result: Err(_), .. } => self.quit.stop_refused(),
            _ => Step::Nothing,
        };
        if let Msg::Reply { op: Op::SaveCopy(_), result: Ok(_), .. } = &msg {
            self.requested_reports.clear();
        }
        self.step(step, cx);
        let effects = self.model.apply(msg);
        self.perform(effects, cx);
        self.sync_login();
        self.start_update_checks(cx);
    }

    fn perform(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Call(op, request) => self.call(op, request),
                Effect::Edit(change) => self.send(Command::Edit(change)),
                Effect::Notify(notice) => self.notify_user(notice, cx),
                Effect::Remember => {
                    self.local.shader_controls = self.model.shader_controls.clone();
                    self.save_local();
                }
            }
        }
    }

    fn notify_user(&self, notice: Notice, cx: &mut Context<Self>) {
        let wanted = self.model.settings.as_ref().is_some_and(|s| s.notifications);
        // The window in front already shows it.
        let watching = cx.active_window().is_some();
        if wanted && !watching && !self.demo {
            let Notice { tag, title, body } = notice;
            cx.show_system_notification(SystemNotification {
                tag: tag.into(),
                title: title.into(),
                body: body.into(),
                actions: vec![],
            });
        }
    }

    fn save_local(&self) {
        if let Err(error) = self.file.save(&self.local) {
            tracing::warn!(%error, "local settings");
        }
    }

    /// The login item exists only after onboarding, and then as configured.
    fn sync_login(&mut self) {
        let (Some(app), Some(settings), true) = (&self.login_app, &self.model.settings, self.local.onboarded)
        else {
            return;
        };
        let enabled = settings.launch_at_login;
        if self.login_set != Some(enabled) {
            let app = app.clone();
            // The first time is the start of the app and not a choice.
            let chosen = self.login_set.is_some();
            self.login_set = Some(enabled);
            self.login_error = None;
            self.send(Command::LoginItem { app, enabled, chosen });
        }
    }

    fn start_update_checks(&mut self, cx: &mut Context<Self>) {
        if self.update_checks_started || self.model.settings.is_none() || self.demo {
            return;
        }
        self.update_checks_started = true;
        cx.spawn(async move |this, cx| {
            loop {
                let alive = this.update(cx, |s, _| {
                    let Some(settings) = &s.model.settings else { return };
                    // A finished download is checked again too, because what
                    // was signed about it expires.
                    let resting = !matches!(
                        s.model.updates,
                        UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Installing(_)
                    );
                    if settings.automatic_updates && resting {
                        let channel = settings.update_channel;
                        s.update(UpdateCommand::Automatic(channel));
                    }
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(DAY).await;
            }
        })
        .detach();
    }

    fn step(&mut self, step: Step, cx: &mut Context<Self>) {
        match step {
            Step::Nothing | Step::Ask(_) => {}
            Step::StopService if self.demo => cx.quit(),
            Step::StopService => {
                self.send(Command::AllowStart(false));
                self.call(Op::Stop, Request::ServiceStop { mode: StopMode::Drain });
                if self.quit == QuitFlow::Stopping {
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(STOP_GRACE).await;
                        cx.update(|cx| cx.quit());
                    })
                    .detach();
                }
            }
            Step::Resume => self.send(Command::AllowStart(true)),
            Step::Exit => cx.quit(),
        }
        self.refresh_tray();
        cx.notify();
    }
}
