use super::{
    overview::{active_shot, cancel_button, go, pause_button},
    widgets::{dim, empty, op_error, page, rows, section, state_icon, text, warning},
};
use crate::{
    app, format,
    model::{AppModel, Op, Screen},
};
use frameport_core::job::{Job, JobState};
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, Styled, Subscription, Window,
    assets::IconName,
    component::{h_flex, v_flex},
    div,
};

pub struct Queue {
    _store: Subscription,
}

impl Queue {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()) }
    }
}

fn waiting(position: usize, job: &Job, model: &AppModel, cx: &App) -> AnyElement {
    let mut about = vec![job.project.clone(), format::worker(&job.worker, &model.workers)];
    if job.state != JobState::Queued {
        about.push(format::state(job.state).into());
    }
    if job.attempt > 1 {
        about.push(format!("attempt {}", job.attempt));
    }
    v_flex()
        .py_2()
        .gap_2()
        .child(
            h_flex()
                .gap_3()
                .child(div().w_6().child(dim(position.to_string(), cx)))
                .child(state_icon(job.state, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(job.external_id.clone()))
                        .child(dim(about.join(" · "), cx)),
                )
                .child(cancel_button(job, cx)),
        )
        .children(op_error(&Op::Cancel(job.id.clone()), model, cx))
        .into_any_element()
}

impl Render for Queue {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let active: Vec<_> = model.active().map(|j| active_shot(j, model, window, cx)).collect();
        let next: Vec<_> = model.waiting().enumerate().map(|(i, j)| waiting(i + 1, j, model, cx)).collect();

        let mut body: Vec<_> =
            [Op::Pause, Op::Resume].iter().filter_map(|op| op_error(op, model, cx)).collect();
        if model.paused {
            let detail = if active.is_empty() {
                "Nothing starts until you resume."
            } else {
                "The current shot is finished first. Nothing starts after it until you resume."
            };
            body.push(warning("The queue is paused", text(detail), None, cx));
        }
        if active.is_empty() && next.is_empty() {
            body.push(empty(
                IconName::ListVideo,
                "The queue is empty",
                "Shots wait here in the order they were sent. Failed shots can be retried from the history.",
                vec![go("to-history", "Open history", Screen::History).into_any_element()],
                cx,
            ));
        }
        if !active.is_empty() {
            body.push(section("Now", None, active, cx));
        }
        if !next.is_empty() {
            body.push(section(format!("Waiting ({})", next.len()), None, vec![rows(next, cx)], cx));
        }
        page("Queue", vec![pause_button(model, cx)], body)
    }
}
