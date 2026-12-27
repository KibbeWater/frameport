//! The real window, headless, against the demo service.

use crate::{
    app::{self, Options},
    backend::{Backend, Command, Incoming},
    demo::{self, DemoHandler},
    local::LocalFile,
    model::{Op, Screen},
    profile_edit::EUPHORIA_PROJECT,
    quit::QuitFlow,
    theme,
    ui::shell,
};
use frameport_core::{
    api::{OverallState, Request, Settings},
    job::JobState,
    profile::ProfileRevision,
};
use frameport_ipc::{Connect, testing::FakeService};
use futures::channel::mpsc::UnboundedReceiver;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, OperatingSystem, Role, TestAppContext, Window,
    test::{TestQueryExt, TestWindowExt},
};
use std::{sync::Arc, time::Duration};
use tokio::{runtime::Runtime, sync::mpsc};

struct Ui<'a> {
    cx: &'a mut TestAppContext,
    window: AnyWindowHandle,
    service: Arc<FakeService>,
    runtime: Runtime,
    incoming: UnboundedReceiver<Incoming>,
}

impl<'a> Ui<'a> {
    fn new(onboarded: bool, cx: &'a mut TestAppContext) -> Self {
        // Its clock only moves while everything waits, so no test sleeps.
        let runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
        let (to_ui, incoming) = futures::channel::mpsc::unbounded();
        let (commands, received) = mpsc::unbounded_channel::<Command>();
        let service = FakeService::new(DemoHandler::new());
        runtime.spawn(Backend::new(service.clone(), to_ui).with_samples(demo::reports()).run(received));

        let mut local = demo::local_state();
        local.onboarded = onboarded;
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::init(cx);
            shell::init(cx);
            let file = LocalFile::Fixed(local);
            app::init(Options { demo: true, file, commands, login_app: None }, cx);
            app::show_window(cx, None);
        });
        cx.run_until_parked();
        let window = cx.windows()[0];
        let mut ui = Self { cx, window, service, runtime, incoming };
        ui.settle();
        ui
    }

    /// Lets the service answer and draws the result.
    fn settle(&mut self) {
        for _ in 0..4 {
            self.runtime.block_on(async { tokio::time::sleep(Duration::from_millis(50)).await });
            let messages: Vec<_> = std::iter::from_fn(|| self.incoming.try_recv().ok()).collect();
            self.cx.update(|cx| app::receive(cx, messages));
            self.cx.run_until_parked();
        }
        self.window(|window, cx| window.render_frame(cx));
    }

    fn window<T>(&mut self, act: impl FnOnce(&mut Window, &mut App) -> T) -> T {
        self.cx.update_window(self.window, |_, window, cx| act(window, cx)).unwrap()
    }

    fn click(&mut self, id: &'static str) {
        self.window(|window, cx| window.click(id, cx));
        self.settle();
    }

    fn shortcut(&mut self, key: &str) {
        self.window(|window, cx| {
            let mac = cx.platform_info().os == OperatingSystem::Mac;
            window.press(&format!("{}-{key}", if mac { "cmd" } else { "ctrl" }), cx);
        });
        self.settle();
    }

    fn shows(&mut self, label: &str) -> bool {
        self.window(|window, _| window.try_find_by_label(label).is_some())
    }

    fn store<T>(&mut self, read: impl FnOnce(&app::Store) -> T) -> T {
        self.cx.update(|cx| read(app::store(cx).read(cx)))
    }
}

#[gpui_kit::test]
fn every_screen_opens_by_keyboard_and_names_its_controls(cx: &mut TestAppContext) {
    let mut ui = Ui::new(true, cx);
    // One control that only this screen has.
    let screens = [
        "Pause after this shot",
        "Cancel harbour-pier-take-02",
        "Show in folder",
        "Duplicate",
        "Import mod…",
        "Pair a computer",
        "Clear unused files…",
        "Notifications",
        "Create preview",
    ];
    for (i, control) in screens.iter().enumerate() {
        ui.shortcut(&(i + 1).to_string());
        assert!(ui.shows(control), "{control}");
        ui.window(|window, _| {
            assert!(!window.find_all_by_role(Role::Button).is_empty());
            for role in [Role::Button, Role::Switch, Role::TextInput, Role::Tab] {
                for element in window.find_all_by_role(role) {
                    assert!(
                        element.label().is_some_and(|l| !l.is_empty()),
                        "screen {}: {element:?} has no label",
                        i + 1
                    );
                }
            }
        });
    }
}

#[gpui_kit::test]
fn onboarding_chooses_roles_then_offers_pairing(cx: &mut TestAppContext) {
    let mut ui = Ui::new(false, cx);
    assert!(ui.shows("Render shots"));
    assert!(!ui.shows("Queue"));
    ui.click("worker");
    assert!(ui.store(|s| !s.model.settings.as_ref().unwrap().roles.worker));
    ui.click("next");
    ui.click("show-code");
    assert!(ui.store(|s| s.model.pairing.is_some()));
    ui.click("finish");
    assert!(ui.store(|s| s.local.onboarded));
    assert!(ui.shows("Overview"));
}

#[gpui_kit::test]
fn cancel_and_approval_reach_the_service(cx: &mut TestAppContext) {
    let mut ui = Ui::new(true, cx);
    let waiting = ui.store(|s| s.model.waiting().count());
    ui.shortcut("2");
    ui.window(|window, cx| {
        let cancel = window.find_by_label("Cancel harbour-pier-take-02");
        let id = cancel.path().last().unwrap().clone();
        window.click(id, cx);
    });
    ui.settle();
    assert_eq!(ui.store(|s| s.model.waiting().count()), waiting - 1);
    assert!(ui.store(|s| s.model.jobs.iter().any(|j| j.state == JobState::Cancelled)));

    ui.shortcut("6");
    let id = ui.store(|s| s.model.approvals[0].id.clone());
    ui.window(|window, cx| window.click(gpui_kit::ElementId::from(format!("approve-{id}")), cx));
    ui.settle();
    assert!(ui.store(|s| s.model.approvals.is_empty()));
}

#[gpui_kit::test]
fn the_shader_page_follows_the_euphoria_mod(cx: &mut TestAppContext) {
    let mut ui = Ui::new(true, cx);
    ui.shortcut("4");
    ui.window(|window, cx| {
        window.within("profile-parts").click(1usize, cx);
    });
    ui.settle();
    assert!(ui.shows("Import Iris settings…") && !ui.shows("Use Euphoria Patches"));
    let option = "Aurora style: Preset or default (0)";
    assert!(!ui.shows(option));

    let profile = ui.store(|s| s.model.profiles[0].spec.name.clone());
    ui.cx.update(|cx| {
        let op = Op::AddMod { project: EUPHORIA_PROJECT.into(), profile };
        let (project_id, minecraft) = (EUPHORIA_PROJECT.into(), "26.3".into());
        app::call(cx, op, Request::CatalogResolve { project_id, version_id: None, minecraft });
    });
    ui.settle();
    assert!(ui.shows("Use Euphoria Patches") && ui.shows(option));
    ui.click("euphoria-on");
    assert!(!ui.shows(option));
}

#[gpui_kit::test]
fn quitting_asks_and_can_be_cancelled(cx: &mut TestAppContext) {
    let mut ui = Ui::new(true, cx);
    ui.shortcut("q");
    assert!(ui.store(|s| s.quit == QuitFlow::Asking));
    assert!(ui.shows("Finish shot and quit") && ui.shows("Keep rendering"));
    ui.click("quit-cancel");
    assert!(ui.store(|s| s.quit == QuitFlow::default()));
    assert!(!ui.shows("Keep rendering"));

    // Closing the window with the question open answers it too.
    ui.shortcut("q");
    ui.cx.dispatch_action(ui.window, shell::CloseWindow);
    ui.cx.run_until_parked();
    assert!(ui.cx.windows().is_empty());
    ui.cx.update(app::window_closed);
    assert!(ui.store(|s| s.quit == QuitFlow::default()));
}

#[gpui_kit::test]
fn a_lost_service_shows_the_error_and_comes_back(cx: &mut TestAppContext) {
    let mut ui = Ui::new(true, cx);
    ui.service.stop();
    ui.settle();
    assert!(ui.store(|s| s.model.overall()) == OverallState::Offline);
    let pause = ui.window(|window, _| window.find_by_label("Pause after this shot"));
    assert_eq!(pause.disabled(), Some(true));
    ui.service.start();
    ui.runtime.block_on(async { tokio::time::sleep(Duration::from_secs(60)).await });
    ui.settle();
    assert!(ui.store(|s| s.model.is_online()));
    ui.cx.update(|cx| app::navigate(cx, Screen::Queue));
    ui.settle();
    assert!(ui.shows("Cancel harbour-pier-take-02"));
}

/// Nothing tells the app that the CLI or an agent changed something.
#[gpui_kit::test]
fn an_edit_keeps_what_others_changed_in_the_meantime(cx: &mut TestAppContext) {
    let mut ui = Ui::new(true, cx);
    let name = ui.store(|s| s.model.profiles[0].spec.name.clone());
    let client = ui.runtime.block_on(ui.service.connect()).unwrap();
    let settings = |ui: &Ui| ui.runtime.block_on(client.call::<Settings>(Request::SettingsGet)).unwrap();
    let get = || Request::ProfilesGet { profile: name.clone() };
    let profile = |ui: &Ui| ui.runtime.block_on(client.call::<ProfileRevision>(get())).unwrap();

    let mut changed = settings(&ui);
    let notifications = changed.notifications;
    changed.max_retries = 7;
    let set = Request::SettingsSet(Box::new(changed));
    let _: Settings = ui.runtime.block_on(client.call(set)).unwrap();
    let mut spec = profile(&ui).spec;
    spec.runtime.memory_mb = 12_345;
    let save = Request::ProfilesSave { spec: Box::new(spec) };
    let _: ProfileRevision = ui.runtime.block_on(client.call(save)).unwrap();

    ui.shortcut("8");
    ui.click("notifications");
    ui.cx.update(|cx| app::edit_profile(cx, &name, |s| s.runtime.java_major = 25));
    ui.settle();
    let now = settings(&ui);
    assert_eq!((now.notifications, now.max_retries), (!notifications, 7));
    assert!(ui.store(|s| s.model.settings.as_ref() == Some(&now)));
    let runtime = profile(&ui).spec.runtime;
    assert_eq!((runtime.java_major, runtime.memory_mb), (25, 12_345));
}
