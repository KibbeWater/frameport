//! What an explicit quit does. Closing the window is not a quit.

use crate::model::AppModel;

/// Work that a quit would affect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// The shot being worked on, if there is one name to show.
    pub shot: Option<String>,
    pub active: usize,
    /// Shots that would start next. Zero while the queue is paused.
    pub next: usize,
}

impl Work {
    pub fn of(model: &AppModel) -> Self {
        Self {
            shot: model.active().next().map(|j| j.external_id.clone()),
            active: model.active().count() + model.hosted(),
            next: if model.paused { 0 } else { model.waiting().count() },
        }
    }
    fn is_none(&self) -> bool {
        self.active + self.next == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    FinishShot,
    KeepRendering,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Ask(Work),
    /// Ask the service to drain, and do not start it again.
    StopService,
    /// The quit was called off. The service may be started again.
    Resume,
    Exit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuitFlow {
    #[default]
    Running,
    Asking,
    /// Nothing was running, so the service stops at once.
    Stopping,
    /// The service finishes the active shot and its delivery, then stops.
    Draining,
}

impl QuitFlow {
    pub fn request(&mut self, online: bool, work: Work) -> Step {
        match self {
            // The service finishes on its own. Nothing is lost by not waiting.
            Self::Stopping | Self::Draining => Step::Exit,
            Self::Asking => Step::Ask(work),
            Self::Running if !online => Step::Exit,
            Self::Running if work.is_none() => {
                *self = Self::Stopping;
                Step::StopService
            }
            Self::Running => {
                *self = Self::Asking;
                Step::Ask(work)
            }
        }
    }

    pub fn choose(&mut self, choice: Choice) -> Step {
        if *self != Self::Asking {
            return Step::Nothing;
        }
        match choice {
            Choice::FinishShot => {
                *self = Self::Draining;
                Step::StopService
            }
            Choice::KeepRendering => Step::Exit,
            Choice::Cancel => {
                *self = Self::Running;
                Step::Nothing
            }
        }
    }

    /// The service answered the stop request.
    pub fn stop_accepted(&mut self) -> Step {
        if *self == Self::Stopping { Step::Exit } else { Step::Nothing }
    }

    pub fn stop_refused(&mut self) -> Step {
        *self = Self::Running;
        Step::Resume
    }

    pub fn service_gone(&mut self) -> Step {
        match self {
            Self::Stopping | Self::Draining => Step::Exit,
            Self::Running | Self::Asking => Step::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Msg;
    use frameport_core::{Cursor, api::WatchSnapshot, job::JobState};
    use frameport_ipc::{Update, testing::job};

    fn work(active: usize, next: usize) -> Work {
        Work { shot: None, active, next }
    }

    #[test]
    fn an_idle_quit_stops_the_service_without_asking() {
        let mut flow = QuitFlow::default();
        assert_eq!(flow.request(true, work(0, 0)), Step::StopService);
        assert_eq!(flow.stop_accepted(), Step::Exit);
    }

    #[test]
    fn active_work_is_finished_only_when_asked_for() {
        let mut flow = QuitFlow::default();
        assert_eq!(flow.request(true, work(1, 2)), Step::Ask(work(1, 2)));
        assert_eq!(flow.choose(Choice::FinishShot), Step::StopService);
        // Accepting is not finishing.
        assert_eq!(flow.stop_accepted(), Step::Nothing);
        assert_eq!(flow.service_gone(), Step::Exit);
    }

    #[test]
    fn a_second_quit_while_draining_leaves_the_service_to_it() {
        let mut flow = QuitFlow::Draining;
        assert_eq!(flow.request(true, work(1, 0)), Step::Exit);
    }

    #[test]
    fn keeping_or_cancelling_never_stops_the_service() {
        let mut flow = QuitFlow::Asking;
        assert_eq!(flow.choose(Choice::KeepRendering), Step::Exit);
        let mut flow = QuitFlow::Asking;
        assert_eq!(flow.choose(Choice::Cancel), Step::Nothing);
        assert_eq!(flow, QuitFlow::Running);
        // A disconnect during normal use does not close the app.
        assert_eq!(flow.service_gone(), Step::Nothing);
        // A late click on a closed dialog does nothing.
        assert_eq!(flow.choose(Choice::FinishShot), Step::Nothing);
    }

    #[test]
    fn offline_quits_and_a_refused_stop_keeps_running() {
        assert_eq!(QuitFlow::default().request(false, work(1, 0)), Step::Exit);
        let mut flow = QuitFlow::Draining;
        assert_eq!(flow.stop_refused(), Step::Resume);
        assert_eq!(flow, QuitFlow::Running);
    }

    #[test]
    fn queued_shots_count_unless_the_queue_is_paused() {
        let mut model = AppModel::default();
        let jobs = vec![job("a", JobState::Queued), job("b", JobState::Completed)];
        model.apply(Msg::Watch(Update::Snapshot(WatchSnapshot { cursor: Cursor(1), jobs })));
        assert_eq!(Work::of(&model), work(0, 1));
        model.paused = true;
        assert_eq!(Work::of(&model), work(0, 0));
    }
}
