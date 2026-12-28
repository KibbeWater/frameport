use super::{
    overview::go,
    widgets::{
        busy, choice, dim, empty, error, facts, list_item, mono, op_button, op_error, section, split_page,
        state_icon, text, warning,
    },
};
use crate::{
    app, format,
    model::{AppModel, Op, Screen},
};
use frameport_core::{
    JobId,
    api::Request,
    job::{Job, JobState, RenderReport, Timing, Usage},
};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, PathPromptOptions,
    Render, SharedString, Styled, Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        scroll::ScrollableElement,
        v_flex,
    },
    div, px,
};
use std::path::Path;

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Completed,
    Unfinished,
}

pub struct History {
    selected: Option<JobId>,
    filter: Filter,
    _store: Subscription,
}

/// Long histories stay quick to draw. The CLI lists everything.
const SHOWN: usize = 200;

impl History {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = app::store(cx);
        let selected = store.read(cx).model.finished().first().map(|j| j.id.clone());
        let mut this =
            Self { selected: None, filter: Filter::All, _store: cx.observe(&store, |_, _, cx| cx.notify()) };
        if let Some(id) = selected {
            this.select(id, cx);
        }
        this
    }

    fn select(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.selected = Some(id.clone());
        app::store(cx).update(cx, |s, cx| {
            s.load_report(&id);
            cx.notify();
        });
        cx.notify();
    }
}

fn reveal(path: &str) -> Option<Button> {
    let path = Path::new(path).to_owned();
    path.is_absolute().then(|| {
        Button::new("reveal")
            .small()
            .primary()
            .icon(IconName::FolderOpen)
            .label("Show in folder")
            .on_click(move |_, _, cx| cx.reveal_path(&path))
    })
}

fn save_copy(job: &Job, cx: &App) -> AnyElement {
    let id = job.id.clone();
    op_button("save-copy", "Save a copy…", &Op::SaveCopy(id.clone()), cx)
        .outline()
        .icon(IconName::Download)
        .on_click(move |_, _, cx| {
            let choose = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Save here".into()),
            });
            let id = id.clone();
            cx.spawn(async move |cx| {
                let Ok(Ok(Some(folders))) = choose.await else { return };
                let Some(output) = folders.first().and_then(|f| f.to_str()).map(str::to_owned) else {
                    return;
                };
                cx.update(|cx| {
                    app::call(cx, Op::SaveCopy(id.clone()), Request::JobsFetch { job_id: id, output })
                });
            })
            .detach();
        })
        .into_any_element()
}

fn retry(job: &Job, model: &AppModel, cx: &App) -> Vec<AnyElement> {
    let id = job.id.clone();
    let mut buttons = vec![
        op_button("retry", "Retry", &Op::Retry(id.clone()), cx)
            .primary()
            .icon(IconName::RotateCcw)
            .on_click(move |_, _, cx| {
                app::call(cx, Op::Retry(id.clone()), Request::JobsRetry { job_id: id.clone() })
            })
            .into_any_element(),
    ];
    if let Some(batch) = job.batch_id.clone()
        && model.tally(&batch).failed + model.tally(&batch).cancelled > 1
    {
        buttons.push(
            op_button(
                "retry-batch",
                "Retry all unfinished shots of this batch",
                &Op::RetryBatch(batch.clone()),
                cx,
            )
            .outline()
            .on_click(move |_, _, cx| {
                let request = Request::BatchesRetryFailed { batch_id: batch.clone() };
                app::call(cx, Op::RetryBatch(batch.clone()), request)
            })
            .into_any_element(),
        );
    }
    buttons
}

fn check(report: &RenderReport, cx: &App) -> AnyElement {
    let info = &report.media.info;
    let theme = cx.theme();
    let (icon, colour, verdict) = if report.media.passed {
        (IconName::CircleCheck, theme.success, "The video matches the request")
    } else {
        (IconName::CircleX, theme.danger, "The video does not match the request")
    };
    let frames = info.frames.map_or(String::new(), |n| format!(", {n} frames"));
    let mut children = vec![
        h_flex().gap_2().child(Icon::new(icon).size_4().text_color(colour)).child(verdict).into_any_element(),
    ];
    children.extend(report.media.discrepancies.iter().map(|d| warning(d.clone(), text(""), None, cx)));
    children.extend(
        report.substitutions.iter().map(|s| warning("A setting was replaced", text(s.clone()), None, cx)),
    );
    let scene = report.scene.as_ref();
    for note in scene.iter().flat_map(|s| &s.warnings) {
        children.push(warning("The scene's mod reports", text(note.clone()), None, cx));
    }
    let shader = report.applied.as_ref().and_then(|a| a.shader_pack.clone());
    let files: Vec<_> = report.files.iter().map(|f| f.name.as_str()).collect();
    let extra = [
        ("Shader", shader),
        ("Scene", scene.map(|s| format!("{} by {} {}", s.provider, s.mod_id, s.mod_version))),
        ("Extra files", (!files.is_empty()).then(|| files.join(", "))),
    ];
    children.push(facts(
        [
            ("Picture", text(format!("{} × {} at {} fps", info.width, info.height, info.fps))),
            ("Length", text(format!("{:.2} s{frames}", info.duration_seconds))),
            ("Codec", text(format!("{}, encoded with {}", info.video_codec, report.encoder))),
            ("Sound", text(if info.audio { "Yes" } else { "No" })),
            ("Size", text(format::bytes(info.bytes))),
            (
                "Frames decoded",
                text(if info.decoded {
                    "Yes, sample frames were decoded"
                } else {
                    "No, only the index was read"
                }),
            ),
        ]
        .into_iter()
        .chain(extra.into_iter().filter_map(|(name, value)| Some((name, text(value?)))))
        .collect(),
        cx,
    ));
    section("Check", None, children, cx)
}

fn timing(t: &Timing, cx: &App) -> AnyElement {
    let items = [
        ("Sending files", t.transfer_ms),
        ("Starting", t.startup_ms),
        ("Loading", t.load_ms),
        ("Loaded early, waited", t.held_ms),
        ("Warm-up", t.warmup_ms),
        ("Exporting", t.export_ms),
        ("Checking", t.validation_ms),
        ("Returning", t.return_ms),
        ("Total", t.total_ms),
    ];
    let known = items.into_iter().filter_map(|(name, ms)| Some((name, text(format::duration(ms? as i64)))));
    section("Time", None, vec![facts(known.collect(), cx)], cx)
}

fn usage(u: &Usage, cx: &App) -> AnyElement {
    let percent = |p: Option<u32>| p.map(|p| format!("{p} %"));
    let memory = |peak: Option<u64>, total: Option<u64>| {
        let of = total.map_or(String::new(), |t| format!(" of {}", format::bytes(t)));
        peak.map(|p| format!("{}{of}", format::bytes(p)))
    };
    let items = [
        ("Graphics card", percent(u.gpu_percent)),
        ("Graphics memory", memory(u.gpu_memory_peak_bytes, u.gpu_memory_bytes)),
        ("Processor", percent(u.cpu_percent)),
        ("Memory", memory(u.memory_peak_bytes, u.memory_bytes)),
    ];
    let known = items.into_iter().filter_map(|(name, value)| Some((name, text(value?))));
    section("Load during the export", None, vec![facts(known.collect(), cx)], cx)
}

fn log(job: &Job, model: &AppModel, cx: &App) -> AnyElement {
    let op = Op::Logs(job.id.clone());
    let id = job.id.clone();
    let mut children: Vec<_> = op_error(&op, model, cx).into_iter().collect();
    match model.logs.get(&job.id) {
        None => children.push(
            h_flex()
                .child(op_button("load-log", "Show log", &op, cx).outline().on_click(move |_, _, cx| {
                    let request = Request::JobsLogs { job_id: id.clone(), attempt: None };
                    app::call(cx, Op::Logs(id.clone()), request)
                }))
                .into_any_element(),
        ),
        Some(logs) if logs.iter().all(|l| l.text.trim().is_empty()) => {
            children.push(dim("This shot has no log.", cx));
        }
        Some(logs) => {
            let whole: String = logs.iter().map(|l| l.text.as_str()).collect();
            for log in logs {
                let cut = if log.truncated { ", shortened" } else { "" };
                let lines = log.text.lines().map(|l| mono(l.to_owned(), cx));
                children.push(dim(format!("Attempt {}{cut}", log.attempt), cx));
                children.push(
                    v_flex()
                        .id(SharedString::from(format!("log-{}", log.attempt)))
                        .w_full()
                        .max_h(px(280.))
                        .p_3()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .overflow_y_scrollbar()
                        .children(lines)
                        .into_any_element(),
                );
            }
            children.push(
                h_flex()
                    .child(
                        Button::new("copy-log")
                            .small()
                            .ghost()
                            .icon(IconName::Copy)
                            .label("Copy log")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(whole.clone()))
                            }),
                    )
                    .into_any_element(),
            );
        }
    }
    section("Log", None, children, cx)
}

fn detail(job: &Job, model: &AppModel, cx: &App) -> AnyElement {
    let now = format::now_ms();
    let took = format::elapsed(job, now).map(|t| format!("took {t}"));
    let ended = job.finished_at.as_ref().map(|at| format::ago(at, now));
    let summary = [Some(format::state(job.state).to_owned()), took, ended].into_iter().flatten();
    let mut body = vec![
        v_flex()
            .child(div().text_lg().font_weight(FontWeight::MEDIUM).child(job.external_id.clone()))
            .child(
                h_flex()
                    .gap_2()
                    .child(state_icon(job.state, cx))
                    .child(dim(summary.collect::<Vec<_>>().join(", "), cx)),
            )
            .into_any_element(),
    ];
    if let Some(failure) = job.error.as_ref().filter(|_| job.state == JobState::Failed) {
        body.push(error(failure, None, cx));
    }

    let mut buttons: Vec<AnyElement> = Vec::new();
    if job.state == JobState::Completed {
        let copy = model.copies.get(&job.id).or(job.artifacts.as_ref());
        buttons.extend(copy.and_then(|a| reveal(&a.video)).map(IntoElement::into_any_element));
        buttons.push(save_copy(job, cx));
    } else {
        buttons.extend(retry(job, model, cx));
    }
    body.push(h_flex().gap_2().flex_wrap().children(buttons).into_any_element());
    let mut ops = vec![Op::Retry(job.id.clone()), Op::SaveCopy(job.id.clone()), Op::Report(job.id.clone())];
    ops.extend(job.batch_id.clone().map(Op::RetryBatch));
    body.extend(ops.iter().filter_map(|op| op_error(op, model, cx)));

    if let Some(report) = model.reports.get(&job.id) {
        body.push(check(report, cx));
        body.push(timing(&report.timing, cx));
        body.extend(report.usage.as_ref().map(|u| usage(u, cx)));
    } else if busy(cx, &Op::Report(job.id.clone())) {
        body.push(dim("Reading the report…", cx));
    }
    let profile = model.profile_label(&job.profile_revision).unwrap_or_else(|| {
        format!("An earlier revision, {}", format::short_digest(job.profile_revision.as_str()))
    });
    body.push(section(
        "Shot",
        None,
        vec![facts(
            vec![
                ("Project", text(job.project.clone())),
                ("Rendered on", text(format::worker(&job.worker, &model.workers))),
                ("Profile", text(profile)),
                ("Attempts", text(job.attempt.to_string())),
                ("Input", mono(format::short_digest(job.input_digest.as_str()), cx)),
            ],
            cx,
        )],
        cx,
    ));
    body.push(log(job, model, cx));
    v_flex().gap_6().children(body).into_any_element()
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let finished = model.finished();
        if finished.is_empty() {
            let action = go("to-queue", "Open queue", Screen::Queue).into_any_element();
            let body = empty(
                IconName::Archive,
                "No finished shots yet",
                "Every finished shot stays here with its video, its check and its log.",
                vec![action],
                cx,
            );
            return super::widgets::page("History", vec![], vec![body]);
        }
        let now = format::now_ms();
        let matching: Vec<_> = finished
            .iter()
            .filter(|j| match self.filter {
                Filter::All => true,
                Filter::Completed => j.state == JobState::Completed,
                Filter::Unfinished => j.state != JobState::Completed,
            })
            .collect();
        let hidden = matching.len().saturating_sub(SHOWN);
        let list = v_flex()
            .w_full()
            .gap_px()
            .children(matching.into_iter().take(SHOWN).map(|job| {
                let (id, this) = (job.id.clone(), this.clone());
                let ended = job.finished_at.as_ref().map(|at| format::ago(at, now)).unwrap_or_default();
                list_item(
                    SharedString::from(format!("job-{id}")),
                    format!("{}, {}, {ended}", job.external_id, format::state(job.state)),
                    self.selected.as_ref() == Some(&job.id),
                    h_flex()
                        .gap_2()
                        .items_start()
                        .child(div().mt(px(3.)).child(state_icon(job.state, cx)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(job.external_id.clone()))
                                .child(dim(ended, cx)),
                        )
                        .into_any_element(),
                    move |_, cx| this.update(cx, |this, cx| this.select(id.clone(), cx)),
                    cx,
                )
            }))
            .children((hidden > 0).then(|| dim(format!("{hidden} older shots are not listed."), cx)))
            .into_any_element();
        let detail =
            match self.selected.as_ref().and_then(|id| model.job(id)).filter(|j| j.state.is_terminal()) {
                Some(job) => detail(job, model, cx),
                None => dim("Choose a shot to see its result.", cx),
            };
        let filter = choice(
            "filter",
            "Show",
            &self.filter,
            vec![
                (Filter::All, "All shots".into()),
                (Filter::Completed, "Completed".into()),
                (Filter::Unfinished, "Failed or cancelled".into()),
            ],
            move |filter, _, cx| {
                this.update(cx, |this, cx| {
                    this.filter = filter;
                    cx.notify();
                })
            },
        );
        split_page("History", vec![filter], list, detail, cx)
    }
}
