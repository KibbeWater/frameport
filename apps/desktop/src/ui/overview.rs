use super::widgets::{
    dim, empty, job_progress, op_button, op_error, page, row, rows, section, state_icon, text, warning,
};
use crate::{
    app, format,
    model::{AppModel, Op, Screen},
};
use frameport_core::{
    api::{Request, WorkerEntry},
    job::{Job, WorkerTarget},
};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, IntoElement, ParentElement, Render, Styled, Subscription, Task,
    Window,
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex, v_flex,
    },
    div,
};
use std::time::Duration;

pub struct Overview {
    /// One pending second, so the elapsed time moves while it can be seen.
    tick: Option<Task<()>>,
    _store: Subscription,
}

impl Overview {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { tick: None, _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()) }
    }

    fn schedule_tick(&mut self, active: bool, window: &Window, cx: &mut Context<Self>) {
        if !active || !window.is_visible() {
            self.tick = None;
        } else if self.tick.is_none() {
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                // The window may have closed in the meantime.
                let _ = this.update(cx, |this, cx| {
                    this.tick = None;
                    cx.notify();
                });
            }));
        }
    }
}

pub fn go(id: &'static str, label: &'static str, screen: Screen) -> Button {
    Button::new(id).small().outline().label(label).on_click(move |_, _, cx| app::navigate(cx, screen))
}

pub fn pause_button(model: &AppModel, cx: &App) -> AnyElement {
    if model.paused {
        return op_button("resume", "Resume queue", &Op::Resume, cx)
            .primary()
            .icon(IconName::Play)
            .on_click(|_, _, cx| app::call(cx, Op::Resume, Request::QueueResume))
            .into_any_element();
    }
    let label = if model.active().next().is_some() { "Pause after this shot" } else { "Pause queue" };
    op_button("pause", label, &Op::Pause, cx)
        .outline()
        .icon(IconName::Pause)
        .on_click(|_, _, cx| app::call(cx, Op::Pause, Request::QueuePause))
        .into_any_element()
}

pub fn cancel_button(job: &Job, cx: &App) -> Button {
    let op = Op::Cancel(job.id.clone());
    let id = job.id.clone();
    let label = format!("Cancel {}", job.external_id);
    op_button(gpui_kit::SharedString::from(format!("cancel-{id}")), "Cancel", &op, cx)
        .ghost()
        .accessibility_label(label)
        .on_click(move |_, _, cx| {
            app::call(cx, Op::Cancel(id.clone()), Request::JobsCancel { job_id: id.clone() })
        })
}

/// Everything about the shot being worked on.
pub fn active_shot(job: &Job, model: &AppModel, window: &Window, cx: &App) -> AnyElement {
    let place = format::worker(&job.worker, &model.workers);
    let elapsed = format::elapsed(job, format::now_ms()).map(|e| format!("{e} elapsed"));
    let attempt = (job.attempt > 1).then(|| format!("attempt {}", job.attempt));
    let batch = job.batch_id.as_ref().map(|b| model.tally(b)).map(|t| {
        let mut line = format!("Batch: {} of {} shots finished", t.completed, t.total);
        if t.failed > 0 {
            line.push_str(&format!(", {} failed", t.failed));
        }
        line
    });
    let facts = [Some(job.project.clone()), Some(place), attempt, elapsed];
    v_flex()
        .w_full()
        .gap_3()
        .child(
            h_flex()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_lg().font_weight(FontWeight::MEDIUM).child(job.external_id.clone()))
                        .child(dim(facts.into_iter().flatten().collect::<Vec<_>>().join(" · "), cx)),
                )
                .child(cancel_button(job, cx)),
        )
        .child(job_progress(job, window, cx))
        .children(batch.map(|b| dim(b, cx)))
        .children((!job.worker_connected).then(|| {
            warning(
                "The rendering computer is not connected",
                text("It may still be working. Frameport asks it again when it is back."),
                None,
                cx,
            )
        }))
        .children(op_error(&Op::Cancel(job.id.clone()), model, cx))
        .into_any_element()
}

fn idle(model: &AppModel, cx: &App) -> AnyElement {
    let waiting = model.waiting().count();
    if model.paused && waiting > 0 {
        let detail = format!("{} will start when you resume.", format::count(waiting, "shot", "shots"));
        return empty(
            IconName::CirclePause,
            "The queue is paused",
            detail,
            vec![pause_button(model, cx)],
            cx,
        );
    }
    if model.hosted() > 0 {
        let detail = "Its progress is shown on the computer that sent the shot.";
        return empty(IconName::Film, "Rendering for another computer", detail, vec![], cx);
    }
    if model.is_online() && model.profiles.is_empty() {
        return empty(
            IconName::SlidersHorizontal,
            "Create a profile first",
            "A profile holds the mods, shaders and settings that every shot is rendered with.",
            vec![go("to-profiles", "Create a profile", Screen::Profiles).into_any_element()],
            cx,
        );
    }
    empty(
        IconName::Film,
        "Nothing is rendering",
        "Send a shot with the frameport command, or from an editor that uses Frameport. It shows up here.",
        vec![go("to-history", "Show finished shots", Screen::History).into_any_element()],
        cx,
    )
}

fn computer(entry: &WorkerEntry, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let local = entry.target == WorkerTarget::Local;
    let info = entry.info.as_ref();
    let problem = info.and_then(|i| {
        i.unavailable_reason
            .clone()
            .or_else(|| i.renderers.iter().flat_map(|r| &r.problems).next().map(|e| e.message.clone()))
    });
    let (icon, colour, state) = if !entry.connected {
        (IconName::Unplug, theme.muted_foreground, "Not connected")
    } else if info.is_some_and(|i| i.accepting_jobs && i.renderers.iter().any(|r| r.available)) {
        (IconName::CircleCheck, theme.success, "Ready")
    } else {
        (IconName::TriangleAlert, theme.warning, "Cannot render")
    };
    let detail = info.map(|i| {
        let renderer = i.renderers.first().map(|r| {
            let encoders = if r.encoders.is_empty() { "no encoder".into() } else { r.encoders.join(", ") };
            format!("{} {}, {encoders}", r.id, r.version)
        });
        [Some(i.platform.clone()), renderer, Some(format!("{} free", format::bytes(i.free_bytes)))]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    });
    row(
        if local { "This computer".to_owned() } else { entry.name.clone() },
        problem.or(detail).unwrap_or_default(),
        h_flex()
            .gap_2()
            .child(Icon::new(icon).size_4().text_color(colour))
            .child(div().text_sm().child(state)),
        cx,
    )
}

impl Render for Overview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = app::store(cx);
        let is_active = store.read(cx).model.active().next().is_some();
        self.schedule_tick(is_active, window, cx);
        let model = &store.read(cx).model;

        let mut body = Vec::new();
        if !model.approvals.is_empty() {
            body.push(warning(
                format!("{} for your decision", waits(model.approvals.len())),
                text("Another computer wants to install something here. Check what it is first."),
                Some(go("to-approvals", "Review", Screen::Devices).into_any_element()),
                cx,
            ));
        }
        if let Some(status) = &model.status {
            body.extend(status.problems.iter().map(|p| super::widgets::error(p, None, cx)));
        }
        body.extend(op_error(&Op::Pause, model, cx));
        body.extend(op_error(&Op::Resume, model, cx));

        let active: Vec<_> = model.active().map(|j| active_shot(j, model, window, cx)).collect();
        let now = if active.is_empty() { vec![idle(model, cx)] } else { active };
        body.push(section("Now", None, now, cx));

        let next: Vec<_> = model
            .waiting()
            .take(3)
            .map(|job| {
                h_flex()
                    .py_2()
                    .gap_3()
                    .child(state_icon(job.state, cx))
                    .child(div().flex_1().min_w_0().truncate().child(job.external_id.clone()))
                    .child(dim(format::worker(&job.worker, &model.workers), cx))
                    .into_any_element()
            })
            .collect();
        if !next.is_empty() {
            let more = model.waiting().count() - next.len();
            let mut children = vec![rows(next, cx)];
            if more > 0 {
                children.push(dim(format!("and {}", format::count(more, "more shot", "more shots")), cx));
            }
            body.push(section("Next", None, children, cx));
        }

        let workers = if model.workers.is_empty() {
            dim(
                if model.is_online() { "No computer can render yet." } else { "Waiting for the service." },
                cx,
            )
        } else {
            rows(model.workers.iter().map(|w| computer(w, cx)).collect(), cx)
        };
        let mut computers = vec![workers];
        if model.workers.iter().all(|w| w.target == WorkerTarget::Local) {
            computers.push(
                h_flex().child(go("pair", "Pair another computer", Screen::Devices)).into_any_element(),
            );
        }
        body.push(section("Computers", None, computers, cx));

        let actions = if is_active || model.paused { vec![pause_button(model, cx)] } else { vec![] };
        page("Overview", actions, body)
    }
}

fn waits(n: usize) -> String {
    if n == 1 { "1 request waits".into() } else { format!("{n} requests wait") }
}
