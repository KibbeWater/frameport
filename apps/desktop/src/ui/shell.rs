//! The window: sidebar, current screen, connection banner and dialogs.

use super::{
    devices::Devices, history::History, library::Library, onboarding::Onboarding, overview::Overview,
    profiles::Profiles, queue::Queue, settings::SettingsScreen, storage::Storage, support::Support, widgets,
};
use crate::{
    app::{self, StoreEvent},
    backend::Command,
    format,
    model::{AppModel, Connection, Screen},
    quit::{Choice, QuitFlow, Work},
    theme,
};
use frameport_core::{ErrorCode, api::OverallState};
use gpui_kit::{
    Action, AnyElement, AnyView, AnyWindowHandle, App, AppContext, Bounds, Context, Entity, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyBinding, Menu, MenuItem, ParentElement, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Task, TitlebarOptions, Window,
    WindowBounds, WindowOptions, actions,
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        h_flex,
        sidebar::{Sidebar, SidebarCollapsible, SidebarGroup, SidebarMenu, SidebarMenuItem},
        v_flex,
    },
    div, px, size, svg,
};

actions!(frameport, [Quit, CloseWindow]);

#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = frameport, no_json)]
pub struct GoTo(pub Screen);

type Entry = (Screen, &'static str, IconName);

const GROUPS: [(&str, &[Entry]); 3] = [
    (
        "Renders",
        &[
            (Screen::Overview, "Overview", IconName::Gauge),
            (Screen::Queue, "Queue", IconName::ListVideo),
            (Screen::History, "History", IconName::Archive),
        ],
    ),
    (
        "Environment",
        &[
            (Screen::Profiles, "Profiles", IconName::SlidersHorizontal),
            (Screen::Library, "Library", IconName::Package),
        ],
    ),
    (
        "System",
        &[
            (Screen::Devices, "Devices", IconName::MonitorSmartphone),
            (Screen::Storage, "Storage", IconName::HardDrive),
            (Screen::Settings, "Settings", IconName::Settings),
            (Screen::Support, "Support", IconName::LifeBuoy),
        ],
    ),
];

/// Keys, menus and the actions that work without a window.
pub fn init(cx: &mut App) {
    let bind = |key: &str, action: Box<dyn Action>| {
        // Command on macOS, Control elsewhere.
        KeyBinding::load(&format!("secondary-{key}"), action, None, false, None, cx)
            .expect("the built-in shortcuts are valid")
    };
    let screens = GROUPS.iter().flat_map(|(_, items)| items.iter());
    let mut keys: Vec<_> = screens
        .enumerate()
        .map(|(i, (screen, ..))| bind(&(i + 1).to_string(), Box::new(GoTo(*screen))))
        .collect();
    keys.push(bind(",", Box::new(GoTo(Screen::Settings))));
    keys.push(bind("w", Box::new(CloseWindow)));
    keys.push(bind("q", Box::new(Quit)));
    cx.bind_keys(keys);
    // The window that dispatches an action cannot be changed until it is done.
    cx.on_action(|_: &Quit, cx| cx.defer(app::request_quit));
    cx.on_action(|go: &GoTo, cx| {
        let screen = go.0;
        cx.defer(move |cx| app::show_window(cx, Some(screen)));
    });
    cx.on_action(|_: &CloseWindow, cx| cx.defer(app::close_window));
    cx.set_menus(vec![
        Menu::new("Frameport").items([
            MenuItem::action("Settings…", GoTo(Screen::Settings)),
            MenuItem::separator(),
            MenuItem::action("Quit Frameport", Quit),
        ]),
        Menu::new("Window").items([MenuItem::action("Close Window", CloseWindow)]),
    ]);
}

pub fn open(screen: Screen, cx: &mut App) -> Task<gpui_kit::Result<AnyWindowHandle>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1080.), px(720.)), cx))),
        window_min_size: Some(size(px(920.), px(540.))),
        titlebar: Some(TitlebarOptions { title: Some("Frameport".into()), ..Default::default() }),
        ..Default::default()
    };
    let opening =
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Shell::new(screen, window, cx)));
    cx.background_spawn(async move { opening.await.map(|(handle, _)| handle) })
}

pub struct Shell {
    screen: Screen,
    view: AnyView,
    onboarding: Entity<Onboarding>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    pub fn new(screen: Screen, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = app::store(cx);
        let subscriptions = vec![
            cx.observe_in(&store, window, |this, _, window, cx| {
                this.mark_seen(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| match event {
                StoreEvent::Navigate(screen) => this.show(*screen, window, cx),
                StoreEvent::AskQuit(work) => ask_quit(work.clone(), window, cx),
            }),
            cx.observe_window_appearance(window, |_, window, cx| theme::follow_system(Some(window), cx)),
            cx.observe_window_activation(window, |this, window, cx| this.mark_seen(window, cx)),
            // Restarts the clock and the animations that stopped while hidden.
            cx.observe_window_visibility(window, |_, _, _, cx| cx.notify()),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        if store.read(cx).quit == QuitFlow::Asking {
            let work = Work::of(&store.read(cx).model);
            cx.defer_in(window, move |_, window, cx| ask_quit(work, window, cx));
        }
        Self {
            screen,
            view: Self::view(screen, cx),
            onboarding: cx.new(Onboarding::new),
            focus,
            _subscriptions: subscriptions,
        }
    }

    fn view(screen: Screen, cx: &mut Context<Self>) -> AnyView {
        match screen {
            Screen::Overview => cx.new(Overview::new).into(),
            Screen::Queue => cx.new(Queue::new).into(),
            Screen::History => cx.new(History::new).into(),
            Screen::Profiles => cx.new(Profiles::new).into(),
            Screen::Library => cx.new(Library::new).into(),
            Screen::Devices => cx.new(Devices::new).into(),
            Screen::Storage => cx.new(Storage::new).into(),
            Screen::Settings => cx.new(SettingsScreen::new).into(),
            Screen::Support => cx.new(Support::new).into(),
        }
    }

    fn show(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        if screen != self.screen {
            self.screen = screen;
            self.view = Self::view(screen, cx);
            self.mark_seen(window, cx);
        }
        cx.notify();
    }

    fn mark_seen(&self, window: &Window, cx: &mut Context<Self>) {
        if self.screen == Screen::History && window.is_window_active() {
            app::store(cx).update(cx, |s, _| s.seen_failures());
        }
    }

    fn sidebar(&self, model: &AppModel, cx: &App) -> AnyElement {
        let count = |screen| match screen {
            Screen::Queue => model.waiting().count(),
            Screen::History => model.unseen_failures.len(),
            Screen::Devices => model.approvals.len(),
            _ => 0,
        };
        let groups = GROUPS.map(|(label, items)| {
            SidebarGroup::new(label).child(SidebarMenu::new().children(items.iter().map(
                |(screen, label, icon)| {
                    let (screen, n) = (*screen, count(*screen));
                    let item = SidebarMenuItem::new(*label)
                        .id(*label)
                        .icon(*icon)
                        .active(screen == self.screen)
                        .on_click(move |_, _, cx| app::navigate(cx, screen));
                    if n == 0 {
                        return item;
                    }
                    item.accessibility_label(format!("{label}, {n}")).suffix(move |_, cx| {
                        div().text_sm().text_color(cx.theme().muted_foreground).child(n.to_string())
                    })
                },
            )))
        });
        Sidebar::new("sidebar")
            .w(px(208.))
            .collapsible(SidebarCollapsible::None)
            .header(
                h_flex()
                    .gap_2()
                    .child(svg().path(theme::MARK).size_5().text_color(cx.theme().primary))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Frameport")),
            )
            .children(groups)
            .footer(overall(model, cx))
            .into_any_element()
    }
}

fn overall(model: &AppModel, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (icon, colour, label) = match model.overall() {
        OverallState::Offline => (IconName::Unplug, theme.muted_foreground, "Offline"),
        OverallState::Ready => (IconName::CircleCheck, theme.success, "Ready"),
        OverallState::Active => (IconName::CircleDashed, theme.primary, "Rendering"),
        OverallState::Paused => (IconName::CirclePause, theme.warning, "Paused"),
        OverallState::Attention => (IconName::TriangleAlert, theme.warning, "Needs attention"),
    };
    h_flex()
        .id("overall")
        .role(Role::Status)
        .aria_label(label)
        .gap_2()
        .child(Icon::new(icon).size_4().text_color(colour))
        .child(div().text_sm().child(label))
        .into_any_element()
}

fn connection(model: &AppModel, cx: &App) -> Option<AnyElement> {
    let Connection::Offline { error, final_ } = &model.connection else { return None };
    let retry = || {
        Button::new("reconnect")
            .outline()
            .small()
            .label("Try again")
            .on_click(|_, _, cx| app::send(cx, Command::Reconnect))
            .into_any_element()
    };
    let notice = if error.code == ErrorCode::StreamError && !final_ {
        // The message is written for clients that follow the stream themselves.
        let detail = v_flex()
            .gap_1()
            .child("Connecting again. What you see may be out of date.")
            .child(widgets::mono(format::error_code(error.code), cx))
            .into_any_element();
        widgets::warning("The connection to the Frameport service was lost", detail, None, cx)
    } else {
        widgets::error(error, final_.then(retry), cx)
    };
    Some(div().px_6().pt_4().child(notice).into_any_element())
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = app::store(cx);
        let s = store.read(cx);
        let root = h_flex()
            .id("shell")
            .key_context("Frameport")
            .track_focus(&self.focus)
            .size_full()
            .items_stretch()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground);
        if !s.local.onboarded {
            return root.child(self.onboarding.clone());
        }
        root.child(self.sidebar(&s.model, cx)).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .children(connection(&s.model, cx))
                .child(div().flex_1().min_h_0().child(self.view.clone())),
        )
    }
}

fn ask_quit(work: Work, window: &mut Window, cx: &mut App) {
    let title: SharedString = match (&work.shot, work.active) {
        (Some(shot), 1) => format!("{shot} is still rendering").into(),
        (_, 0) => "Shots are waiting to render".into(),
        _ => "Shots are still rendering".into(),
    };
    let queued = match work.next {
        0 => String::new(),
        1 => " 1 more shot is queued and continues the next time Frameport runs.".into(),
        n => format!(" {n} more shots are queued and continue the next time Frameport runs."),
    };
    let finish = if work.active == 0 { "Quit" } else { "Finish shot and quit" };
    window.close_all_dialogs(cx);
    window.open_dialog(cx, move |dialog, _, _| {
        let button = |id: &'static str, label: &'static str, choice| {
            Button::new(id).label(label).small().on_click(move |_, window, cx| {
                window.close_dialog(cx);
                app::choose_quit(cx, choice);
            })
        };
        dialog
            .title(title.clone())
            .w(px(520.))
            .overlay_closable(false)
            .on_cancel(|_, _, cx| {
                app::choose_quit(cx, Choice::Cancel);
                true
            })
            .child(format!(
                "Rendering can go on in the background without this app. If you stop, the current shot is \
                 finished and delivered first.{queued}"
            ))
            .footer(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(button("quit-cancel", "Cancel", Choice::Cancel).ghost())
                    .child(button("quit-keep", "Keep rendering", Choice::KeepRendering).outline())
                    .child(button("quit-finish", finish, Choice::FinishShot).primary()),
            )
    });
}
