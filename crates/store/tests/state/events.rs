use crate::fixture::*;
use frameport_core::{Cursor, ErrorCode, JobId, Timestamp, event::EventBody, job::JobState};
use frameport_store::{Change, EventFilter};

fn for_job(id: &JobId) -> EventFilter {
    EventFilter { job_id: Some(id.clone()), ..Default::default() }
}

#[test]
fn pages_cover_every_event_once() {
    let h = Home::new();
    for name in ["a", "b", "c", "d", "e"] {
        h.submit(name);
    }
    let mut cursor = Cursor(0);
    let mut seen = Vec::new();
    loop {
        let page = h.db.events_after(cursor, &EventFilter::default(), 2).unwrap();
        cursor = page.cursor;
        seen.extend(page.events.into_iter().map(|e| e.cursor.0));
        if !page.more {
            break;
        }
    }
    assert_eq!(seen, [1, 2, 3, 4, 5]);
    assert!(h.db.events_after(cursor, &EventFilter::default(), 2).unwrap().events.is_empty());
}

#[test]
fn filters_match_job_batch_and_outcome() {
    let h = Home::new();
    let other = h.submit("other");
    let s = h.db.submit_batch("p", "batch", &[h.shot("a", "a"), h.shot("b", "b")]).unwrap();
    h.complete(&s.jobs[0].id);
    h.db.change_job(&s.jobs[1].id, 1, Change::Failed(failure())).unwrap();
    h.set(&other.id, JobState::Rendering);

    let terminal = EventFilter { batch_id: s.batch_id.clone(), terminal_only: true, ..Default::default() };
    let page = h.db.events_after(Cursor(0), &terminal, 100).unwrap();
    assert!(matches!(
        page.events.iter().map(|e| &e.body).collect::<Vec<_>>()[..],
        [EventBody::JobCompleted { .. }, EventBody::JobFailed { .. }, EventBody::BatchFinished { .. }]
    ));
    // A filtered reader still advances past events meant for others.
    assert_eq!(page.cursor, h.db.latest_cursor().unwrap());
    assert_eq!(h.db.events_after(Cursor(0), &for_job(&other.id), 100).unwrap().events.len(), 2);
}

#[test]
fn cursors_outside_the_journal_expire() {
    let h = Home::new();
    let job = h.submit("a");
    h.set(&job.id, JobState::Rendering);
    let all = EventFilter::default();
    let expired = |h: &Home, c| h.db.events_after(c, &all, 10).unwrap_err().code == ErrorCode::CursorExpired;
    assert!(expired(&h, Cursor(3)));
    assert!(expired(&h, Cursor(u64::MAX)));

    assert_eq!(h.db.prune_events(&Timestamp::from_unix_millis(0)).unwrap(), 0);
    assert_eq!(h.db.oldest_cursor().unwrap(), Some(Cursor(1)));
    let future = Timestamp::from_unix_millis(4_000_000_000_000);
    assert_eq!(h.db.prune_events(&future).unwrap(), 2);
    let h = h.reopen();
    assert_eq!(h.db.oldest_cursor().unwrap(), None);
    // A reader that saw everything can continue. An older one has a gap.
    assert!(expired(&h, Cursor(1)));
    assert!(h.db.events_after(Cursor(2), &all, 10).unwrap().events.is_empty());
    // Cursors are never reused.
    h.set(&job.id, JobState::Returning);
    assert_eq!(h.db.events_after(Cursor(2), &all, 10).unwrap().events[0].cursor, Cursor(3));
}

#[test]
fn snapshot_includes_finished_outcomes_even_after_pruning() {
    let h = Home::new();
    let s = h.db.submit_batch("p", "batch", &[h.shot("a", "a"), h.shot("b", "b")]).unwrap();
    let batch = EventFilter { batch_id: s.batch_id.clone(), ..Default::default() };
    let mut expected = h.complete(&s.jobs[0].id);
    let part = h.db.snapshot(&batch).unwrap();
    assert_eq!((part.jobs.len(), &part.finished), (2, &expected));
    assert_eq!(part.cursor, h.db.latest_cursor().unwrap());

    expected.extend(h.db.change_job(&s.jobs[1].id, 1, Change::Cancelled(failure())).unwrap().1);
    h.db.prune_events(&Timestamp::from_unix_millis(4_000_000_000_000)).unwrap();
    assert_eq!(h.db.snapshot(&batch).unwrap().finished, expected);
    let one = h.db.snapshot(&for_job(&s.jobs[0].id)).unwrap();
    assert_eq!((one.jobs.len(), &one.finished[..]), (1, &expected[..1]));

    // A retry reopens the batch.
    h.db.retry_failed(s.batch_id.as_ref().unwrap()).unwrap();
    assert_eq!(h.db.snapshot(&batch).unwrap().finished, expected[..1]);
    assert_eq!(h.db.snapshot(&for_job(&JobId::generate())).unwrap_err().code, ErrorCode::NotFound);
    let unknown = EventFilter { batch_id: Some("batch_none".into()), ..Default::default() };
    assert_eq!(h.db.snapshot(&unknown).unwrap_err().code, ErrorCode::NotFound);
    assert!(h.db.snapshot(&EventFilter::default()).unwrap().finished.is_empty());
}

#[test]
fn an_unfiltered_snapshot_is_bounded() {
    let h = Home::new();
    h.submit("open");
    let shots: Vec<_> = (0..203).map(|n| h.shot(&format!("s{n}"), "s")).collect();
    h.db.submit_batch("p", "batch", &shots).unwrap();
    h.submit("last");
    // Counted by when a job ended, not by when it was submitted.
    let db = rusqlite::Connection::open(h.dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "UPDATE jobs SET state = 'cancelled', cursor = 1000 + seq WHERE external_id LIKE 's%';
         UPDATE jobs SET cursor = 2000 WHERE external_id = 's0';",
    )
    .unwrap();
    let jobs = h.db.snapshot(&EventFilter::default()).unwrap().jobs;
    let listed: Vec<_> = jobs.into_iter().map(|j| j.external_id).collect();
    let recent = (4..203).map(|n| format!("s{n}"));
    let expected: Vec<_> =
        ["open".into(), "s0".into()].into_iter().chain(recent).chain(["last".into()]).collect();
    assert_eq!(listed, expected);
}

#[test]
fn a_snapshot_and_its_cursor_never_miss_an_event() {
    let h = Home::new();
    let job = h.submit("a");
    let writer = h.db.clone();
    let id = job.id.clone();
    std::thread::scope(|s| {
        s.spawn(move || {
            for i in 0..60 {
                let state = if i % 2 == 0 { JobState::Paused } else { JobState::Queued };
                writer.change_job(&id, 1, Change::State(state)).unwrap();
            }
        });
        for _ in 0..60 {
            let snap = h.db.snapshot(&for_job(&job.id)).unwrap();
            assert_eq!(snap.jobs[0].cursor, snap.cursor);
        }
    });
}

#[test]
fn commits_wake_subscribers_and_failures_do_not() {
    let h = Home::new();
    let mut updates = h.db.cursor_updates();
    updates.mark_unchanged();
    let job = h.submit("a");
    assert!(updates.has_changed().unwrap());
    assert_eq!(*updates.borrow_and_update(), job.cursor);
    h.db.change_job(&job.id, 1, completed()).unwrap_err();
    h.db.set_value("test/key", &1).unwrap();
    assert!(!updates.has_changed().unwrap());
    // A new process starts from the stored position.
    let h = h.reopen();
    assert_eq!(*h.db.cursor_updates().borrow(), job.cursor);
}

#[test]
fn pausing_the_queue_is_journaled_once() {
    let h = Home::new();
    assert!(!h.db.queue_paused().unwrap());
    let event = h.db.set_queue_paused(true).unwrap().unwrap();
    assert_eq!(event.body, EventBody::QueueChanged { paused: true });
    assert!(h.db.set_queue_paused(true).unwrap().is_none());
    assert!(h.reopen().db.queue_paused().unwrap());
}

#[test]
fn settings_and_values_persist() {
    let h = Home::new();
    let mut settings = h.db.settings().unwrap();
    assert_eq!(settings, Default::default());
    settings.cache_limit_bytes = 7;
    h.db.set_settings(&settings).unwrap();
    h.db.set_value("net/seq", &42u64).unwrap();
    let h = h.reopen();
    assert_eq!(h.db.settings().unwrap(), settings);
    assert_eq!(h.db.value::<u64>("net/seq").unwrap(), Some(42));
    assert_eq!(h.objects.info().unwrap().limit_bytes, 7);
}
