use super::widgets::{Field, dim, meter, number, op_button, op_error, page, row, rows, section};
use crate::{app, format, model::Op};
use frameport_core::api::{CacheInfo, Request};
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, Styled, Subscription, Window,
    component::{Disableable, WindowExt, h_flex, v_flex},
};

pub struct Storage {
    _store: Subscription,
}

impl Storage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = app::store(cx);
        app::call(cx, Op::Load(crate::model::Topic::Cache), Request::CacheInfo);
        Self { _store: cx.observe(&store, |_, _, cx| cx.notify()) }
    }
}

const GB: f64 = 1e9;

fn usage(cache: &CacheInfo, cx: &App) -> AnyElement {
    let label = format!("{} of {} used", format::bytes(cache.bytes), format::bytes(cache.limit_bytes));
    let share = cache.bytes as f64 / cache.limit_bytes.max(1) as f64;
    let about = format!(
        "{}, {} of them needed by profiles and queued shots",
        format::count(cache.objects as usize, "file", "files"),
        format::bytes(cache.pinned_bytes)
    );
    v_flex()
        .gap_2()
        .child(label.clone())
        .child(meter("cache-use", label, share.clamp(0.0, 1.0)))
        .child(dim(about, cx))
        .into_any_element()
}

impl Render for Storage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let Some(cache) = &model.cache else {
            let mut body: Vec<_> =
                op_error(&Op::Load(crate::model::Topic::Cache), model, cx).into_iter().collect();
            body.push(dim("Waiting for the service.", cx));
            return page("Storage", vec![], body);
        };
        let removable = cache.bytes.saturating_sub(cache.pinned_bytes);
        let pinned = cache.pinned_bytes;
        let evict = op_button("evict", "Clear unused files…", &Op::Evict, cx)
            .outline()
            .disabled(removable == 0 || !model.is_online() || model.is_busy(&Op::Evict))
            .on_click(move |_, window, cx| {
                window.open_alert_dialog(cx, move |dialog, _, _| {
                    dialog
                        .confirm()
                        .title(format!("Remove up to {}?", format::bytes(removable)))
                        .description(
                            "Files that a profile or a waiting shot needs are kept. Others are sent again when a shot needs them.",
                        )
                        .ok_text("Remove")
                        .on_ok(move |_, _, cx| {
                            app::call(cx, Op::Evict, Request::CacheEvict { target_bytes: pinned });
                            true
                        })
                });
            });
        let mut body = vec![section(
            "Cache",
            Some("Mods, packs, replays and other inputs, kept once by content."),
            vec![usage(cache, cx)],
            cx,
        )];
        let limit = model.settings.as_ref().map(|s| {
            row(
                "Size limit",
                "In GB. The files used longest ago are removed first",
                Field::new(
                    "limit",
                    "Cache size limit in GB",
                    trim(s.cache_limit_bytes as f64 / GB),
                    |t, cx| {
                        let gb = number(t, 1.0, 100_000.0)?;
                        app::edit_settings(cx, move |s| s.cache_limit_bytes = (gb * GB) as u64);
                        Ok(())
                    },
                )
                .width(120.),
                cx,
            )
        });
        let clear = row(
            "Unused files",
            if removable == 0 {
                "Nothing to remove".to_owned()
            } else {
                format!("{} can be removed", format::bytes(removable))
            },
            h_flex().child(evict),
            cx,
        );
        body.push(rows(limit.into_iter().chain([clear]).collect(), cx));
        body.extend([Op::Evict, Op::SaveSettings].iter().filter_map(|op| op_error(op, model, cx)));
        page("Storage", vec![], body)
    }
}

fn trim(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
}
