use super::widgets::{dim, facts, mono, op_button, op_error, page, section, text};
use crate::{app, model::Op};
use frameport_core::api::Request;
use gpui_kit::{
    ClipboardItem, Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Subscription,
    Window,
    assets::IconName,
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        h_flex, v_flex,
    },
};

pub struct Support {
    _store: Subscription,
}

impl Support {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()) }
    }
}

impl Render for Support {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let status = model.status.as_ref();
        let known = |value: Option<String>| text(value.unwrap_or_else(|| "Not connected".into()));
        let mut body = vec![section(
            "Versions",
            None,
            vec![facts(
                vec![
                    ("App", text(env!("CARGO_PKG_VERSION"))),
                    ("Service", known(status.map(|s| s.app_version.clone()))),
                    ("API", known(status.map(|s| s.api_version.to_string()))),
                ],
                cx,
            )],
            cx,
        )];

        let label = if model.support.is_some() { "Refresh" } else { "Create preview" };
        let create = op_button("preview", label, &Op::Support, cx)
            .outline()
            .on_click(|_, _, cx| app::call(cx, Op::Support, Request::SupportPreview));
        let copy =
            model.support.clone().map(|bundle| {
                Button::new("copy-bundle").small().primary().icon(IconName::Copy).label("Copy text").on_click(
                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(bundle.clone())),
                )
            });
        let mut bundle = vec![h_flex().gap_2().child(create).children(copy).into_any_element()];
        bundle.extend(op_error(&Op::Support, model, cx));
        match &model.support {
            Some(text) => bundle.push(
                v_flex()
                    .id("bundle")
                    .w_full()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .children(text.lines().map(|l| {
                        // An empty line has no height of its own.
                        mono(if l.is_empty() { " ".to_owned() } else { l.to_owned() }, cx)
                    }))
                    .into_any_element(),
            ),
            None => bundle.push(dim("Nothing is sent. You decide whom to give the text to.", cx)),
        }
        let hint = "Versions, settings and recent errors as plain text, without names, paths or keys. \
                    Read it before you share it.";
        body.push(section("Support bundle", Some(hint), bundle, cx));
        page("Support", vec![], body)
    }
}
