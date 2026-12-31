//! The first run: what this computer does, then pairing.

use super::{
    devices::Pairing,
    settings::{device_name, roles},
    widgets::{dim, error, op_error, row, rows, section, toggle},
};
use crate::{
    app,
    backend::Command,
    model::{Connection, Op},
    theme,
};
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, Role, StatefulInteractiveElement, Styled, Subscription, Window,
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        scroll::ScrollableElement,
        v_flex,
    },
    div, px, svg,
};

pub struct Onboarding {
    pairing: Entity<Pairing>,
    choosing_roles: bool,
    _store: Subscription,
}

impl Onboarding {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            pairing: cx.new(Pairing::new),
            choosing_roles: true,
            _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()),
        }
    }

    fn step(
        &self,
        title: &'static str,
        intro: &'static str,
        body: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_1()
                    .child(dim(if self.choosing_roles { "Step 1 of 2" } else { "Step 2 of 2" }, cx))
                    .child(
                        div()
                            .id("onboarding-title")
                            .role(Role::Heading)
                            .aria_label(title)
                            .aria_level(1)
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().text_color(cx.theme().muted_foreground).child(intro)),
            )
            .children(body)
            .into_any_element()
    }

    fn roles(&self, cx: &Context<Self>) -> AnyElement {
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let mut body = Vec::new();
        let ready = match &model.settings {
            Some(s) => {
                body.push(section(
                    "What does this computer do?",
                    None,
                    vec![rows(roles(s, cx).into(), cx)],
                    cx,
                ));
                let login =
                    toggle("onboarding-login", "Start when I sign in", s.launch_at_login, |on, cx| {
                        app::edit_settings(cx, move |s| s.launch_at_login = on)
                    });
                body.push(rows(
                    vec![
                        device_name(s, cx),
                        row(
                            "Start when I sign in",
                            "Hidden, so that shots can arrive at any time",
                            login,
                            cx,
                        ),
                    ],
                    cx,
                ));
                body.extend(op_error(&Op::SaveSettings, model, cx));
                s.roles.controller || s.roles.worker
            }
            None => {
                body.push(match &model.connection {
                    Connection::Offline { error: failure, final_ } => {
                        let retry = final_.then(|| {
                            Button::new("onboarding-retry")
                                .small()
                                .outline()
                                .label("Try again")
                                .on_click(|_, _, cx| app::send(cx, Command::Reconnect))
                                .into_any_element()
                        });
                        error(failure, retry, cx)
                    }
                    _ => dim("Starting the Frameport service…", cx),
                });
                false
            }
        };
        if !ready && model.settings.is_some() {
            body.push(dim("Choose at least one.", cx));
        }
        let next = Button::new("next").primary().label("Continue").disabled(!ready).on_click(cx.listener(
            |this, _, _, cx| {
                this.choosing_roles = false;
                cx.notify();
            },
        ));
        body.push(h_flex().child(next).into_any_element());
        self.step(
            "Set up Frameport",
            "Render Minecraft shots on this computer, or send them to another one and get the videos back.",
            body,
            cx,
        )
    }

    fn pairing(&self, cx: &Context<Self>) -> AnyElement {
        let store = app::store(cx);
        let paired = store.read(cx).model.paired.is_some();
        let back = Button::new("back").ghost().label("Back").on_click(cx.listener(|this, _, _, cx| {
            this.choosing_roles = true;
            cx.notify();
        }));
        let finish = Button::new("finish").label(if paired { "Finish" } else { "Skip for now" });
        let finish = if paired { finish.primary() } else { finish.outline() };
        let finish = finish.on_click(|_, _, cx| app::finish_onboarding(cx));
        let body = vec![
            self.pairing.clone().into_any_element(),
            h_flex().gap_2().child(back).child(finish).into_any_element(),
        ];
        self.step(
            "Join your other computers",
            "Open Frameport on both computers. If the other one is already in a network, this computer joins all of \
             it. With only one computer, skip this step. You can add computers later under Devices.",
            body,
            cx,
        )
    }
}

impl Render for Onboarding {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = if self.choosing_roles { self.roles(cx) } else { self.pairing(cx) };
        v_flex().id("onboarding").size_full().overflow_y_scrollbar().child(
            v_flex().w_full().items_center().child(
                v_flex()
                    .w_full()
                    .max_w(px(600.))
                    .p_6()
                    .gap_6()
                    .child(svg().path(theme::MARK).size_8().text_color(cx.theme().primary))
                    .child(step),
            ),
        )
    }
}
