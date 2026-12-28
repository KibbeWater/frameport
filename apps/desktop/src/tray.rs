//! The menu bar and system tray item. `view` decides what it says; the rest
//! puts that on screen.

use crate::{format, model::AppModel, quit::QuitFlow};
use frameport_core::{Error, JobId, Result, Timestamp, api::OverallState, job::JobState};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayView {
    pub state: OverallState,
    /// Read out by screen readers and shown on hover.
    pub tooltip: String,
    pub headline: String,
    pub counts: String,
    pub errors: Option<String>,
    pub can_pause: bool,
    pub can_resume: bool,
    /// The active shot that Cancel applies to.
    pub cancel: Option<JobId>,
    pub quit: &'static str,
}

const DAY_MS: i64 = 86_400_000;

pub fn view(model: &AppModel, quit: QuitFlow, now: i64) -> TrayView {
    let state = model.overall();
    let online = state != OverallState::Offline;
    let active = model.active().next();
    let waiting = model.waiting().count();

    let mut headline = match active {
        _ if !online => "Offline".to_owned(),
        Some(job) => format!("{}: {}", format::state(job.state), job.external_id),
        None if model.hosted() > 0 => "Rendering for another computer".into(),
        None if waiting > 0 && !model.paused => {
            format!("{} waiting", format::count(waiting, "shot", "shots"))
        }
        None => "Nothing is rendering".into(),
    };
    let status = match state {
        _ if quit == QuitFlow::Draining => "finishing the current shot, then quitting",
        OverallState::Offline => "offline",
        OverallState::Ready => "ready",
        OverallState::Active => "rendering",
        OverallState::Paused if active.is_some() => "pausing after this shot",
        OverallState::Paused => "paused",
        OverallState::Attention if !model.approvals.is_empty() => "approval needed",
        OverallState::Attention => "needs attention",
    };

    // The current batch if there is one, otherwise the last day.
    let batch = active.and_then(|j| j.batch_id.as_ref()).map(|b| model.tally(b));
    let (counts, failed) = match batch {
        Some(t) => (format!("{} of {} shots finished", t.completed, t.total), t.failed),
        None => {
            let recent = |state: JobState| {
                let within = |at: &Timestamp| at.unix_millis().is_some_and(|at| now - at < DAY_MS);
                let is = |j: &&frameport_core::job::Job| {
                    j.state == state && j.finished_at.as_ref().is_some_and(within)
                };
                model.jobs.iter().filter(is).count()
            };
            let done = format::count(recent(JobState::Completed), "shot", "shots");
            (format!("{done} finished today"), recent(JobState::Failed))
        }
    };
    let errors = if !model.approvals.is_empty() {
        Some(format!("{} waiting", format::count(model.approvals.len(), "approval", "approvals")))
    } else if failed > 0 {
        Some(format!("{failed} failed"))
    } else {
        model.status.as_ref().filter(|_| online).and_then(|s| s.problems.first()).map(|e| e.message.clone())
    };
    // Menus grow as wide as their longest item.
    truncate(&mut headline, 60);

    TrayView {
        state,
        tooltip: format!("Frameport, {status}"),
        headline,
        counts,
        errors: errors.map(|mut e| {
            truncate(&mut e, 60);
            e
        }),
        can_pause: online && !model.paused,
        can_resume: online && model.paused,
        cancel: active.filter(|j| online && j.state != JobState::Cancelling).map(|j| j.id.clone()),
        quit: if quit == QuitFlow::Draining { "Quit Now, Finish in Background" } else { "Quit Frameport" },
    }
}

fn truncate(text: &mut String, max: usize) {
    if let Some((end, _)) = text.char_indices().nth(max) {
        text.truncate(end);
        text.push('…');
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Pause,
    Resume,
    CancelShot,
    Open,
    Settings,
    Quit,
}

impl TrayAction {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Pause, "pause"),
        (Self::Resume, "resume"),
        (Self::CancelShot, "cancel"),
        (Self::Open, "open"),
        (Self::Settings, "settings"),
        (Self::Quit, "quit"),
    ];
    fn id(self) -> &'static str {
        Self::ALL.iter().find(|(a, _)| *a == self).map_or("", |(_, id)| id)
    }
    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, known)| *known == id).map(|(a, _)| *a)
    }
}

/// The glyph differs by shape, so it works without colour.
fn glyph(state: OverallState) -> (&'static str, &'static str) {
    match state {
        OverallState::Offline => (include_str!("../assets/tray/offline.svg"), "#8c9199"),
        OverallState::Ready => (include_str!("../assets/tray/ready.svg"), "#2a9db0"),
        OverallState::Active => (include_str!("../assets/tray/active.svg"), "#2fa866"),
        OverallState::Paused => (include_str!("../assets/tray/paused.svg"), "#d99a21"),
        OverallState::Attention => (include_str!("../assets/tray/attention.svg"), "#e0533d"),
    }
}

/// Straight RGBA. macOS tints a template image itself, so it only needs alpha.
fn rasterize(state: OverallState, size: u32, template: bool) -> Result<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    let failed = |_| Error::internal("The tray icon could not be drawn.");
    let (svg, colour) = glyph(state);
    let svg = if template { svg.to_owned() } else { svg.replace("\"#000\"", &format!("\"{colour}\"")) };
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).map_err(|e| failed(e.to_string()))?;
    let mut pixels =
        tiny_skia::Pixmap::new(size, size).ok_or_else(|| Error::internal("The tray icon has no size."))?;
    let scale = size as f32 / tree.size().width();
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixels.as_mut());
    Ok(pixels
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect())
}

fn icon(state: OverallState) -> Result<Icon> {
    // Twice the point size, for high-density screens.
    const SIZE: u32 = 36;
    let rgba = rasterize(state, SIZE, cfg!(target_os = "macos"))?;
    Icon::from_rgba(rgba, SIZE, SIZE).map_err(|_| Error::internal("The tray icon could not be created."))
}

#[cfg(target_os = "macos")]
fn with_icon(builder: TrayIconBuilder, icon: Icon) -> TrayIconBuilder {
    builder.with_icon_templated(icon)
}
#[cfg(not(target_os = "macos"))]
fn with_icon(builder: TrayIconBuilder, icon: Icon) -> TrayIconBuilder {
    builder.with_icon(icon)
}

#[cfg(target_os = "macos")]
fn set_icon(tray: &TrayIcon, icon: Icon) -> tray_icon::Result<()> {
    tray.set_icon_templated(Some(icon))
}
#[cfg(not(target_os = "macos"))]
fn set_icon(tray: &TrayIcon, icon: Icon) -> tray_icon::Result<()> {
    tray.set_icon(Some(icon))
}

/// Belongs to the main thread, like every native menu.
pub struct Tray {
    icon: TrayIcon,
    headline: MenuItem,
    counts: MenuItem,
    errors: MenuItem,
    pause: MenuItem,
    resume: MenuItem,
    cancel: MenuItem,
    quit: MenuItem,
    menu: Menu,
    shown: TrayView,
}

impl Tray {
    pub fn new(view: TrayView, on_action: impl Fn(TrayAction) + Send + Sync + 'static) -> Result<Self> {
        let failed = |e: String| {
            tracing::warn!(error = %e, "tray unavailable");
            Error::internal("The tray icon could not be created.")
        };
        let item = |action: TrayAction, text: &str| MenuItem::with_id(action.id(), text, true, None);
        let info = |text: &str| MenuItem::new(text, false, None);
        let tray = Self {
            icon: with_icon(TrayIconBuilder::new().with_tooltip(&view.tooltip), icon(view.state)?)
                .build()
                .map_err(|e| failed(e.to_string()))?,
            headline: info(&view.headline),
            counts: info(&view.counts),
            errors: info(""),
            pause: item(TrayAction::Pause, "Pause After This Shot"),
            resume: item(TrayAction::Resume, "Resume Queue"),
            cancel: item(TrayAction::CancelShot, "Cancel This Shot"),
            quit: item(TrayAction::Quit, view.quit),
            menu: Menu::new(),
            shown: view,
        };
        let line = PredefinedMenuItem::separator;
        tray.menu
            .append_items(&[
                &tray.headline,
                &tray.counts,
                &line(),
                &tray.pause,
                &tray.resume,
                &tray.cancel,
                &line(),
                &item(TrayAction::Open, "Open Frameport"),
                &item(TrayAction::Settings, "Settings…"),
                &line(),
                &tray.quit,
            ])
            .map_err(|e| failed(e.to_string()))?;
        tray.fill()?;
        tray.icon.set_menu(Some(Box::new(tray.menu.clone())));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            if let Some(action) = TrayAction::from_id(event.id().as_ref()) {
                on_action(action);
            }
        })));
        Ok(tray)
    }

    /// Touches the native item only when something visible changed.
    pub fn show(&mut self, view: TrayView) -> Result<()> {
        if view == self.shown {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.shown, view);
        if old.state != self.shown.state {
            set_icon(&self.icon, icon(self.shown.state)?)
                .map_err(|_| Error::internal("The tray icon could not be changed."))?;
        }
        self.fill()
    }

    fn fill(&self) -> Result<()> {
        let v = &self.shown;
        let _ = self.icon.set_tooltip(Some(&v.tooltip));
        self.headline.set_text(&v.headline);
        self.counts.set_text(&v.counts);
        let has_errors = self.menu.items().iter().any(|i| i.id() == self.errors.id());
        let changed = match &v.errors {
            Some(text) => {
                self.errors.set_text(text);
                if has_errors { Ok(()) } else { self.menu.insert(&self.errors, 2) }
            }
            None if has_errors => self.menu.remove(&self.errors),
            None => Ok(()),
        };
        self.pause.set_enabled(v.can_pause);
        self.resume.set_enabled(v.can_resume);
        self.cancel.set_enabled(v.cancel.is_some());
        self.quit.set_text(v.quit);
        changed.map_err(|_| Error::internal("The tray menu could not be changed."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Connection, Msg};
    use frameport_core::{
        Cursor, ErrorCode, Stage,
        api::{Status, WatchSnapshot},
        job::Job,
    };
    use frameport_ipc::{Update, testing::job};

    const STATES: [OverallState; 5] = [
        OverallState::Offline,
        OverallState::Ready,
        OverallState::Active,
        OverallState::Paused,
        OverallState::Attention,
    ];

    fn model(jobs: Vec<Job>) -> AppModel {
        let mut model = AppModel::default();
        model.apply(Msg::Watch(Update::Snapshot(WatchSnapshot { cursor: Cursor(1), jobs })));
        model
    }
    fn show(model: &AppModel) -> TrayView {
        view(model, QuitFlow::Running, 0)
    }
    fn in_batch(id: &str, state: JobState) -> Job {
        Job { batch_id: Some("batch_1".into()), ..job(id, state) }
    }

    #[test]
    fn each_state_has_its_own_label() {
        let mut m = model(vec![]);
        assert_eq!(show(&m).tooltip, "Frameport, ready");
        m.paused = true;
        assert_eq!((show(&m).state, show(&m).tooltip.as_str()), (OverallState::Paused, "Frameport, paused"));
        m.approvals = crate::demo::approvals();
        let v = show(&m);
        assert_eq!((v.state, v.tooltip.as_str()), (OverallState::Attention, "Frameport, approval needed"));
        assert_eq!(v.errors.as_deref(), Some("1 approval waiting"));
        m.connection = Connection::Connecting;
        let v = show(&m);
        assert_eq!((v.state, v.headline.as_str()), (OverallState::Offline, "Offline"));
        assert!(!v.can_pause && !v.can_resume);
    }

    #[test]
    fn the_current_take_and_its_batch_are_shown() {
        let m = model(vec![
            in_batch("a", JobState::Completed),
            in_batch("b", JobState::Failed),
            in_batch("c", JobState::Rendering),
            in_batch("d", JobState::Queued),
            job("other", JobState::Completed),
        ]);
        let v = show(&m);
        assert_eq!(v.state, OverallState::Active);
        assert_eq!(v.headline, "Rendering: shot-c");
        assert_eq!(v.counts, "1 of 4 shots finished");
        assert_eq!(v.errors.as_deref(), Some("1 failed"));
        assert_eq!(v.cancel, Some("c".into()));
    }

    #[test]
    fn pausing_with_an_active_shot_says_so() {
        let mut m = model(vec![job("a", JobState::Rendering)]);
        m.paused = true;
        let v = show(&m);
        assert_eq!(v.tooltip, "Frameport, pausing after this shot");
        assert!(v.can_resume && !v.can_pause);
        assert!(v.cancel.is_some());
    }

    #[test]
    fn draining_changes_the_quit_item() {
        let m = model(vec![job("a", JobState::Rendering)]);
        let v = view(&m, QuitFlow::Draining, 0);
        assert_eq!(v.tooltip, "Frameport, finishing the current shot, then quitting");
        assert_ne!(v.quit, show(&m).quit);
    }

    #[test]
    fn service_problems_need_attention_and_long_text_is_cut() {
        let mut m = model(vec![]);
        m.status = Some(Status {
            app_version: "1.0.0".into(),
            api_version: 1,
            state: OverallState::Ready,
            roles: Default::default(),
            queue_paused: false,
            queued: 0,
            active: vec![],
            hosted: 0,
            pending_approvals: 0,
            cursor: Cursor(0),
            problems: vec![Error::new(ErrorCode::RendererUnavailable, Stage::Render, "é".repeat(80))],
            hardware: None,
        });
        let v = show(&m);
        assert_eq!(v.state, OverallState::Attention);
        assert_eq!(v.errors.unwrap().chars().count(), 61);
    }

    #[test]
    fn only_the_last_day_counts_without_a_batch() {
        let mut old = job("old", JobState::Completed);
        old.finished_at = Some(Timestamp::from_unix_millis(0));
        let mut new = job("new", JobState::Completed);
        new.finished_at = Some(Timestamp::from_unix_millis(DAY_MS));
        assert_eq!(
            view(&model(vec![old, new]), QuitFlow::Running, DAY_MS + 1).counts,
            "1 shot finished today"
        );
    }

    #[test]
    fn glyphs_differ_by_shape() {
        let alpha =
            |s| -> Vec<bool> { rasterize(s, 36, true).unwrap().chunks(4).map(|p| p[3] > 127).collect() };
        for (i, a) in STATES.iter().enumerate() {
            let a = alpha(*a);
            assert!(a.iter().filter(|on| **on).count() > 100);
            for b in &STATES[i + 1..] {
                let different = a.iter().zip(alpha(*b)).filter(|(x, y)| **x != *y).count();
                assert!(different > 40, "{different}");
            }
        }
    }

    #[test]
    fn menu_ids_round_trip() {
        for (action, _) in TrayAction::ALL {
            assert_eq!(TrayAction::from_id(action.id()), Some(action));
        }
    }
}
