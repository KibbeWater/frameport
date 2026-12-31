use super::widgets::{
    Field, choice, dim, error, meter, number, op_error, page, row, rows, section, text, toggle,
};
use crate::{
    app::{self, Store},
    format,
    model::{Offer, Op, UpdateState},
    updates::UpdateCommand,
};
use frameport_core::api::{FlashbackSetup, Hardware, Settings, SpareGame, UpdateChannel};
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement, PathPromptOptions, Render, SharedString, Styled,
    Subscription, Window,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        h_flex, v_flex,
    },
};

pub struct SettingsScreen {
    _store: Subscription,
}

impl SettingsScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()) }
    }
}

/// A switch for one setting.
fn switch(
    id: &'static str,
    label: &'static str,
    hint: &'static str,
    on: bool,
    set: fn(&mut Settings, bool),
    cx: &App,
) -> AnyElement {
    row(label, hint, toggle(id, label, on, move |on, cx| app::edit_settings(cx, move |s| set(s, on))), cx)
}

pub fn roles(s: &Settings, cx: &App) -> [AnyElement; 2] {
    [
        switch(
            "controller",
            "Direct renders",
            "Send shots from this computer and collect the finished videos",
            s.roles.controller,
            |s, on| s.roles.controller = on,
            cx,
        ),
        switch(
            "worker",
            "Render shots",
            "Run Minecraft here for shots from this computer and from paired ones",
            s.roles.worker,
            |s, on| s.roles.worker = on,
            cx,
        ),
    ]
}

pub fn device_name(s: &Settings, cx: &App) -> AnyElement {
    row(
        "Device name",
        "The other computers of your network see this name",
        Field::new("device-name", "Device name", s.device_name.clone(), |t, cx| {
            if t.is_empty() || t.chars().count() > 64 {
                return Err("Use 1 to 64 characters.".into());
            }
            let name = t.to_owned();
            app::edit_settings(cx, move |s| s.device_name = name.clone());
            Ok(())
        })
        .width(220.),
        cx,
    )
}

fn flashback(s: &Settings, cx: &App) -> AnyElement {
    let setup = s.flashback.as_ref();
    let path = setup.map(|f| f.source_instance.clone()).unwrap_or_default();
    let change = |apply: fn(&mut FlashbackSetup, String)| {
        move |t: &str, cx: &mut App| -> Result<(), SharedString> {
            let value = t.to_owned();
            app::edit_settings(cx, move |s| {
                let empty = FlashbackSetup {
                    source_instance: String::new(),
                    java_executable: None,
                    extra_jvm_args: Vec::new(),
                };
                let setup = s.flashback.get_or_insert(empty);
                apply(setup, value.clone());
                if setup.source_instance.is_empty() {
                    s.flashback = None;
                }
            });
            Ok(())
        }
    };
    let choose =
        Button::new("choose-instance").small().outline().label("Choose…").on_click(move |_, _, cx| {
            let chosen = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Use this instance".into()),
            });
            cx.spawn(async move |cx| {
                let Ok(Ok(Some(paths))) = chosen.await else { return };
                let Some(path) = paths.first().and_then(|p| p.to_str()).map(str::to_owned) else { return };
                cx.update(|cx| change(|f, v| f.source_instance = v)(&path, cx)).ok();
            })
            .detach();
        });
    let mut items = vec![row(
        "Minecraft instance",
        "A Fabric instance with Flashback that already starts. Frameport copies it and never changes it",
        h_flex()
            .gap_2()
            .items_start()
            .child(
                Field::new(
                    "instance",
                    "Minecraft instance folder",
                    path,
                    change(|f, v| f.source_instance = v),
                )
                .placeholder("No folder chosen")
                .width(240.),
            )
            .child(choose),
        cx,
    )];
    if let Some(setup) = setup {
        items.push(row(
            "Java",
            "Path of the java program. Empty finds it automatically",
            Field::new(
                "java-path",
                "Java program",
                setup.java_executable.clone().unwrap_or_default(),
                change(|f, v| f.java_executable = (!v.is_empty()).then_some(v)),
            )
            .placeholder("Automatic")
            .width(240.),
            cx,
        ));
        items.push(row(
            "Extra JVM arguments",
            "Separated by spaces",
            Field::new(
                "jvm-args",
                "Extra JVM arguments",
                setup.extra_jvm_args.join(" "),
                change(|f, v| f.extra_jvm_args = v.split_whitespace().map(str::to_owned).collect()),
            )
            .width(240.),
            cx,
        ));
    }
    items.push(switch(
        "simulated",
        "Simulated renderer",
        "Makes test videos without Minecraft, to try out the whole workflow",
        s.simulated_renderer,
        |s, on| s.simulated_renderer = on,
        cx,
    ));
    rows(items, cx)
}

fn update_state(store: &Store, cx: &App) -> Vec<AnyElement> {
    let model = &store.model;
    let button = |id: &'static str, label: &'static str, command: UpdateCommand| {
        Button::new(id).small().label(label).disabled(model.is_busy(&Op::Update)).on_click(move |_, _, cx| {
            app::store(cx).update(cx, |s, cx| {
                s.update(command);
                cx.notify();
            })
        })
    };
    let offered = |offer: &Offer, state: String, buttons: Vec<Button>| {
        let notes = offer.notes.clone().map(|url| {
            Button::new("notes")
                .small()
                .ghost()
                .label("Release notes")
                .on_click(move |_, _, cx| cx.open_url(&url))
        });
        v_flex()
            .gap_2()
            .child(state)
            .children(offer.hold.clone().map(|h| dim(h, cx)))
            .child(h_flex().gap_2().children(buttons).children(notes))
            .into_any_element()
    };
    let size =
        |offer: &Offer| format!("Version {} is available, {}.", offer.version, format::bytes(offer.size));
    let state = match &model.updates {
        // The line above says when it was checked, and the button shows progress.
        UpdateState::NotChecked | UpdateState::Checking => {
            return op_error(&Op::Update, model, cx).into_iter().collect();
        }
        UpdateState::NotConfigured => dim(
            "This is a development build. It has no update source, so it is updated by building it again.",
            cx,
        ),
        UpdateState::Offline => {
            dim("The update server could not be reached. Frameport tries again later.", cx)
        }
        UpdateState::UpToDate => text("Frameport is up to date."),
        UpdateState::Available(offer) => offered(
            offer,
            size(offer),
            vec![
                button("download", "Download", UpdateCommand::Download).primary(),
                button("defer", "Remind me in a week", UpdateCommand::Defer).outline(),
            ],
        ),
        UpdateState::Downloading { offer, received } => {
            let label = format!("{} of {}", format::bytes(*received), format::bytes(offer.size));
            let share = *received as f64 / offer.size.max(1) as f64;
            v_flex()
                .gap_2()
                .child(format!("Downloading version {}", offer.version))
                .child(meter("update-progress", label.clone(), share))
                .child(dim(format!("{label}. Renders are not interrupted."), cx))
                .into_any_element()
        }
        UpdateState::Ready(offer) => offered(
            offer,
            format!(
                "Version {} is ready. Installing restarts Frameport and waits for the current shot.",
                offer.version
            ),
            vec![button("install", "Install and restart", UpdateCommand::Install).primary()],
        ),
        UpdateState::Installing(offer) => dim(format!("Installing version {}…", offer.version), cx),
    };
    let mut body = vec![state];
    if !matches!(model.updates, UpdateState::NotConfigured) && !crate::updates::checks_publisher() {
        body.push(dim(
            "This app has no Apple or Microsoft publisher signature yet. Its updates are checked with \
             Frameport's own key.",
            cx,
        ));
    }
    body.extend(op_error(&Op::Update, model, cx));
    body
}

fn updates(s: &Settings, store: &Store, cx: &App) -> AnyElement {
    let model = &store.model;
    let checked = model
        .last_update_check
        .as_ref()
        .map_or("Not checked yet".into(), |at| format!("Last checked {}", format::ago(at, format::now_ms())));
    let channel = s.update_channel;
    let check = Button::new("check-updates")
        .small()
        .outline()
        .label("Check now")
        .loading(matches!(model.updates, UpdateState::Checking))
        .disabled(model.is_busy(&Op::Update))
        .on_click(move |_, _, cx| {
            app::store(cx).update(cx, |s, cx| {
                s.update(UpdateCommand::Check(channel));
                cx.notify();
            })
        });
    let mut children = vec![rows(
        vec![
            row(format!("Version {}", env!("CARGO_PKG_VERSION")), checked, check, cx),
            switch(
                "auto-updates",
                "Update automatically",
                "Looks for a new version once a day and downloads it. You choose when to restart",
                s.automatic_updates,
                |s, on| s.automatic_updates = on,
                cx,
            ),
            row(
                "Channel",
                "Beta gets new versions earlier",
                choice(
                    "channel",
                    "Update channel",
                    &s.update_channel,
                    vec![(UpdateChannel::Stable, "Stable".into()), (UpdateChannel::Beta, "Beta".into())],
                    |channel, _, cx| app::edit_settings(cx, move |s| s.update_channel = channel),
                ),
                cx,
            ),
        ],
        cx,
    )];
    children.extend(update_state(store, cx));
    section("Updates", None, children, cx)
}

fn spare_game(s: &Settings, hardware: Option<&Hardware>, cx: &App) -> AnyElement {
    let name = |value| match value {
        SpareGame::Automatic => "Automatic",
        SpareGame::On => "Always",
        SpareGame::Off => "Never",
    };
    let recommended = hardware.map(|h| h.spare_game);
    let options = [SpareGame::Automatic, SpareGame::On, SpareGame::Off].map(|value| {
        let hint = if recommended == Some(value) { " (recommended)" } else { "" };
        (value, format!("{}{hint}", name(value)).into())
    });
    let advice = hardware.map_or(String::new(), |h| format!(". {}", h.advice.trim_end_matches('.')));
    row(
        "Load the next shot early",
        format!("A second Minecraft gets it ready while the current shot renders{advice}"),
        choice("spare-game", "Load the next shot early", &s.spare_game, options.into(), |value, _, cx| {
            app::edit_settings(cx, move |s| s.spare_game = value)
        }),
        cx,
    )
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = app::store(cx);
        let app_state = store.read(cx);
        let Some(s) = &app_state.model.settings else {
            return page("Settings", vec![], vec![dim("Waiting for the service.", cx)]);
        };
        let login = if app_state.can_start_at_login() {
            "Starts hidden in the menu bar or system tray"
        } else {
            "Takes effect in an installed copy of Frameport"
        };
        let mut start = vec![rows(
            vec![
                switch(
                    "login",
                    "Start when I sign in",
                    login,
                    s.launch_at_login,
                    |s, on| s.launch_at_login = on,
                    cx,
                ),
                switch(
                    "notifications",
                    "Notifications",
                    "When a batch is finished, a shot fails or an approval is needed",
                    s.notifications,
                    |s, on| s.notifications = on,
                    cx,
                ),
            ],
            cx,
        )];
        start.extend(app_state.login_error.as_ref().map(|e| error(e, None, cx)));

        let minutes =
            Field::new("idle", "Idle minutes", (s.idle_timeout_seconds / 60).to_string(), |t, cx| {
                let minutes = number(t, 0, 1440)?;
                app::edit_settings(cx, move |s| s.idle_timeout_seconds = minutes * 60);
                Ok(())
            });
        let retries = Field::new("retries", "Automatic retries", s.max_retries.to_string(), |t, cx| {
            let n = number(t, 0, 10)?;
            app::edit_settings(cx, move |s| s.max_retries = n);
            Ok(())
        });
        let port = Field::new("port", "Network port", s.listen_port.to_string(), |t, cx| {
            let port = number(t, 0, u16::MAX)?;
            app::edit_settings(cx, move |s| s.listen_port = port);
            Ok(())
        });

        let mut body: Vec<_> = op_error(&Op::SaveSettings, &app_state.model, cx).into_iter().collect();
        body.push(section(
            "This computer",
            None,
            vec![rows([device_name(s, cx)].into_iter().chain(roles(s, cx)).collect(), cx)],
            cx,
        ));
        body.push(section("App", None, start, cx));
        let mut rendering = vec![
            row(
                "Keep Minecraft open for",
                "Minutes without work before it is closed. The next shot starts faster while it is open",
                minutes.width(100.),
                cx,
            ),
            switch(
                "sleep",
                "Stay awake while rendering",
                "The computer sleeps again when the queue is done",
                s.prevent_sleep_while_rendering,
                |s, on| s.prevent_sleep_while_rendering = on,
                cx,
            ),
            row(
                "Automatic retries",
                "For crashes and lost connections, not for wrong input",
                retries.width(100.),
                cx,
            ),
        ];
        if s.roles.worker {
            let hardware = app_state.model.status.as_ref().and_then(|s| s.hardware.as_ref());
            rendering.push(spare_game(s, hardware, cx));
        }
        if cfg!(windows) {
            rendering.push(switch(
                "hide-window",
                "Hide the game window while rendering",
                "Turn this off to watch Minecraft work. It restarts when the current shot is done",
                s.hide_game_window,
                |s, on| s.hide_game_window = on,
                cx,
            ));
        }
        body.push(section("Rendering", None, vec![rows(rendering, cx)], cx));
        if s.roles.worker {
            body.push(section("Flashback", None, vec![flashback(s, cx)], cx));
        }
        body.push(section(
            "Network",
            None,
            vec![rows(
                vec![
                    switch(
                        "discovery",
                        "Let nearby computers find this one",
                        "Shows an address, not a name. Pairing still needs a code",
                        s.discovery,
                        |s, on| s.discovery = on,
                        cx,
                    ),
                    switch(
                        "internet",
                        "Internet pairing",
                        "Use the coordinator and Cloudflare STUN for devices paired by internet invitation. Shares public IP addresses.",
                        s.internet,
                        |s,on|s.internet=on,
                        cx,
                    ),
                    row("Port", "UDP. 0 picks a free one", port.width(100.), cx),
                ],
                cx,
            )],
            cx,
        ));
        body.push(updates(s, app_state, cx));
        page("Settings", vec![], body)
    }
}
