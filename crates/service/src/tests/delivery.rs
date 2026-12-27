use super::*;
use frameport_core::{
    job::MediaCheck,
    traits::{MediaExpectation, MediaVerifier},
};
use std::fs;

#[tokio::test]
async fn a_crash_at_any_step_leads_to_one_complete_delivery() {
    use Step::*;
    for step in [Received, Planned, LogPublished, ReportPublished, VideoPublished, Completed] {
        let desk = Device::new().await;
        desk.stop_at(step);
        let job = desk.submit(shot("intro")).await;
        desk.stops_at(step).await;
        let video = desk.renders().join("intro.mp4");
        assert_eq!(video.exists(), matches!(step, VideoPublished | Completed), "{step:?}");
        assert_eq!(desk.job(&job.id).await.state == JobState::Completed, step == Completed, "{step:?}");

        let desk = desk.crash().await;
        let done = desk.completes(&job.id).await;
        assert_eq!(done.attempt, 1, "{step:?} does not render again");
        assert_eq!(desk.delivered(), three("intro"), "{step:?} leaves nothing behind");
        let report = report(&desk.renders(), "intro");
        assert_eq!(report.media.info.digest, frameport_core::Digest::of(&fs::read(&video).unwrap()));
        let states = desk.states(&job.id);
        assert_eq!(states.iter().filter(|s| **s == JobState::Completed).count(), 1, "{step:?}");
        desk.settles().await;
    }
}

#[tokio::test]
async fn a_file_that_appears_meanwhile_is_never_replaced() {
    for taken in ["intro.mp4", "intro.json", "intro.log"] {
        let desk = Device::new().await;
        let job = desk.submit(simulated("intro", json!({"delay_ms_per_frame": 5}))).await;
        desk.reaches(&job.id, JobState::Rendering).await;
        fs::write(desk.renders().join(taken), b"mine").unwrap();
        assert_eq!(desk.fails(&job.id).await.code, ErrorCode::DestinationExists, "{taken}");
        assert_eq!(desk.delivered(), [taken], "only the foreign file is left");
        assert_eq!(fs::read(desk.renders().join(taken)).unwrap(), b"mine");

        // The export is still on the worker, so it is not rendered again.
        fs::remove_file(desk.renders().join(taken)).unwrap();
        let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
        assert_eq!(desk.completes(&job.id).await.attempt, 2);
        assert_eq!(desk.delivered(), three("intro"));
        let states = desk.states(&job.id);
        assert_eq!(states.iter().filter(|s| **s == JobState::Rendering).count(), 1, "{taken}: {states:?}");
        desk.settles().await;
    }
}

/// A shot that delivers another file besides its video.
fn tracked(name: &str) -> ShotManifest {
    let mut shot = shot(name);
    shot.settings.camera_track = true;
    shot
}

fn four(stem: &str) -> Vec<String> {
    ["files", "json", "log", "mp4"].map(|e| format!("{stem}.{e}")).to_vec()
}

#[tokio::test]
async fn further_files_arrive_with_the_video() {
    use Step::*;
    for step in [Received, Planned, LogPublished, ReportPublished, VideoPublished] {
        let desk = Device::new().await;
        desk.stop_at(step);
        let job = desk.submit(tracked("intro")).await;
        desk.stops_at(step).await;
        let track = desk.renders().join("intro.files").join("camera.json");
        assert_eq!(track.exists(), step == VideoPublished, "{step:?}");

        let desk = desk.crash().await;
        let done = desk.completes(&job.id).await;
        assert_eq!((done.attempt, desk.delivered()), (1, four("intro")), "{step:?}");
        let text = fs::read(&track).unwrap();
        let files = report(&desk.renders(), "intro").files;
        assert_eq!((files[0].name.as_str(), files.len()), ("camera.json", 1));
        assert_eq!(files[0].digest, frameport_core::Digest::of(&text));
        let track: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(track["frames"].as_array().unwrap().len(), 20);

        // Submitting again finds the same delivery with all of its files.
        let again: Submitted = desk.try_submit(desk.request(tracked("intro"))).await.unwrap();
        let artifacts = again.jobs[0].artifacts.clone().unwrap();
        let name = Path::new("intro.files").join("camera.json");
        assert!(Path::new(&artifacts.files[0]).ends_with(name), "{artifacts:?}");
        desk.settles().await;
    }
}

#[tokio::test]
async fn a_foreign_directory_is_never_changed() {
    let desk = Device::new().await;
    let mut manifest = tracked("intro");
    let data = json!({"delay_ms_per_frame": 5});
    let slow = Extension { version: 1, required: true, data, assets: Default::default() };
    manifest.extensions.insert(SIMULATION_EXTENSION.into(), slow);
    let job = desk.submit(manifest).await;
    desk.reaches(&job.id, JobState::Rendering).await;
    let foreign = desk.renders().join("intro.files");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("camera.json"), b"mine").unwrap();
    assert_eq!(desk.fails(&job.id).await.code, ErrorCode::DestinationExists);
    assert_eq!(desk.delivered(), ["intro.files"]);
    assert_eq!(fs::read(foreign.join("camera.json")).unwrap(), b"mine");
    let refused = desk.try_submit(desk.request(ShotManifest { external_id: "b".into(), ..tracked("intro") }));
    assert_eq!(code(refused.await), ErrorCode::DestinationExists);

    fs::remove_dir_all(&foreign).unwrap();
    let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
    desk.completes(&job.id).await;
    assert_eq!((desk.renders_started(&job.id), desk.delivered()), (1, four("intro")));

    let other = desk.dir.path().join("other");
    for _ in 0..2 {
        let artifacts: Artifacts = desk.call(fetch(&job, &other)).await;
        assert_eq!(Path::new(&artifacts.files[0]), other.join("intro.files").join("camera.json"));
        assert_eq!(names(&other), four("intro"));
    }
    fs::write(foreign.join("camera.json"), b"edited").unwrap();
    let third = desk.dir.path().join("third");
    assert_eq!(code(desk.try_call::<Artifacts>(fetch(&job, &third)).await), ErrorCode::NotFound);
    assert!(names(&third).is_empty());
}

#[tokio::test]
async fn an_undelivered_result_can_be_fetched_elsewhere() {
    let desk = Device::new().await;
    let job = desk.submit(simulated("intro", json!({"delay_ms_per_frame": 5}))).await;
    desk.reaches(&job.id, JobState::Rendering).await;
    fs::write(desk.renders().join("intro.mp4"), b"mine").unwrap();
    desk.fails(&job.id).await;
    let other = desk.dir.path().join("other");
    let fetch =
        |dir: &Path| Request::JobsFetch { job_id: job.id.clone(), output: dir.to_str().unwrap().into() };
    let artifacts: Artifacts = desk.call(fetch(&other)).await;
    assert_eq!(Path::new(&artifacts.video), other.join("intro.mp4"));
    assert_eq!(names(&other), three("intro"));
}

#[tokio::test]
async fn a_delivered_result_can_be_copied() {
    let desk = Device::new().await;
    let job = desk.submit(shot("intro")).await;
    desk.completes(&job.id).await;
    let other = desk.dir.path().join("other");
    let fetch =
        |dir: &Path| Request::JobsFetch { job_id: job.id.clone(), output: dir.to_str().unwrap().into() };
    for _ in 0..2 {
        let _: Artifacts = desk.call(fetch(&other)).await;
    }
    for file in three("intro") {
        assert_eq!(fs::read(other.join(&file)).unwrap(), fs::read(desk.renders().join(&file)).unwrap());
    }
    fs::write(other.join("intro.mp4"), b"mine").unwrap();
    assert_eq!(code(desk.try_call::<Artifacts>(fetch(&other)).await), ErrorCode::DestinationExists);
    fs::write(desk.renders().join("intro.mp4"), b"edited").unwrap();
    let third = desk.dir.path().join("third");
    assert_eq!(code(desk.try_call::<Artifacts>(fetch(&third)).await), ErrorCode::NotFound);
    assert!(names(&third).is_empty());
}

#[tokio::test]
async fn a_bad_video_is_not_published() {
    let desk = Device::new().await;
    for (name, fault) in [("a", "corrupt_output"), ("b", "wrong_dimensions")] {
        let job = desk.submit(simulated(name, json!({ fault: true }))).await;
        assert_eq!(desk.fails(&job.id).await.code, ErrorCode::OutputInvalid);
    }
    assert!(desk.delivered().is_empty());
}

#[tokio::test]
async fn a_shot_with_another_speed_is_delivered_with_its_own_length() {
    let desk = Device::new().await;
    let shot = simulated("a", json!({"speed": 0.5}));
    let planned = shot.settings.frame_count();
    let job = desk.submit(shot).await;
    desk.completes(&job.id).await;
    assert_eq!(report(&desk.renders(), "a").media.info.frames, Some(planned * 2));
}

#[tokio::test]
async fn a_damaged_partial_download_is_replaced() {
    let desk = Device::new().await;
    for (name, size) in [("a", 100), ("b", 50_000_000)] {
        let job = desk.submit(simulated(name, json!({"delay_ms_per_frame": 5}))).await;
        desk.reaches(&job.id, JobState::Rendering).await;
        let part = desk.renders().join(format!(".frameport-{}-1.part", job.id));
        fs::write(part, vec![7; size]).unwrap();
        assert_eq!(desk.completes(&job.id).await.attempt, 1);
        let digest = report(&desk.renders(), name).media.info.digest;
        let video = fs::read(desk.renders().join(format!("{name}.mp4"))).unwrap();
        assert_eq!(digest, frameport_core::Digest::of(&video));
    }
    assert_eq!(desk.delivered().len(), 6);
}

const PLANNED: &str = "NEW.published_at IS NULL";
const PUBLISHED: &str = "NEW.published_at IS NOT NULL";

#[tokio::test]
async fn a_failed_database_write_does_not_cost_the_export() {
    let desk = Device::with(Settings { max_retries: 0, ..settings("Desk") }).await;
    for (name, when) in [("a", PLANNED), ("b", PUBLISHED)] {
        desk.break_writes("INSERT ON deliveries", when);
        let job = desk.submit(shot(name)).await;
        assert_eq!(desk.fails(&job.id).await.code, ErrorCode::Internal, "{when}");
        // The lane settles earlier attempts before it starts the next shot.
        let next = desk.submit(simulated(&format!("{name}2"), json!({"fail_at_stage": "render"}))).await;
        desk.fails(&next.id).await;
        assert_eq!(desk.on_worker(&job.id, 1), Some(JobState::Returning), "{when}: the export is kept");

        desk.repair_writes();
        let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
        desk.completes(&job.id).await;
        assert_eq!(desk.renders_started(&job.id), 1, "{when}");
        for file in three(name) {
            assert!(desk.renders().join(&file).exists(), "{file}");
        }
        // The stored copy works for the new attempt too.
        let other = desk.dir.path().join("other").join(name);
        let fetch = Request::JobsFetch { job_id: job.id.clone(), output: other.to_str().unwrap().into() };
        let _: Artifacts = desk.call(fetch).await;
        assert_eq!(names(&other), three(name));
        desk.settles().await;
        assert_eq!(
            desk.on_worker(&job.id, 1),
            Some(JobState::Completed),
            "{when}: it is not needed any more"
        );
    }
}

#[tokio::test]
async fn an_unrecorded_delivery_is_repeated_without_the_user() {
    for when in [PLANNED, PUBLISHED] {
        let desk = Device::new().await;
        desk.break_writes("INSERT ON deliveries", &format!("NEW.attempt = 1 AND {when}"));
        let job = desk.submit(shot("a")).await;
        assert_eq!(desk.completes(&job.id).await.attempt, 2, "{when}");
        assert_eq!((desk.renders_started(&job.id), desk.delivered()), (1, three("a")), "{when}");
        desk.settles().await;
    }
}

/// Removes the received file during its first check, as another program might.
struct Vanishing(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl MediaVerifier for Vanishing {
    async fn verify(&self, file: &Path, expect: &MediaExpectation) -> Result<MediaCheck> {
        let received = file.file_name().unwrap().to_str().unwrap().starts_with(".frameport-");
        if received && !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
            fs::remove_file(file).unwrap();
        }
        Mp4Verifier::built_in_only().verify(file, expect).await
    }
}

#[tokio::test]
async fn a_received_file_that_vanished_does_not_condemn_the_export() {
    let Device { dir, mut options, service, .. } = Device::new().await;
    service.abandon().await;
    options.verifier = Arc::new(Vanishing(Default::default()));
    let desk = Device::open(dir, options).await;
    let job = desk.submit(shot("a")).await;
    desk.completes(&job.id).await;
    assert_eq!(desk.renders_started(&job.id), 1);
    assert_eq!(desk.delivered(), three("a"));
}

fn fetch(job: &Job, dir: &Path) -> Request {
    Request::JobsFetch { job_id: job.id.clone(), output: dir.to_str().unwrap().into() }
}

#[tokio::test]
async fn fetching_into_the_output_directory_waits_for_the_delivery() {
    let desk = Device::new().await;
    desk.stop_at(Step::Planned);
    let job = desk.submit(shot("a")).await;
    desk.stops_at(Step::Planned).await;
    let renders = desk.renders();
    let mut fetched = Box::pin(desk.try_call::<Artifacts>(fetch(&job, &renders)));
    let early = tokio::time::timeout(Duration::from_millis(500), &mut fetched).await;
    assert!(early.is_err(), "two deliveries at once: {early:?}");
    desk.go_on();
    soon(fetched).await.unwrap();
    assert_eq!(desk.completes(&job.id).await.attempt, 1);
    assert_eq!(desk.delivered(), three("a"));
}

/// A job whose export is still on the worker, because its delivery failed.
async fn undelivered(desk: &Device) -> Job {
    desk.break_writes("INSERT ON deliveries", PLANNED);
    let job = desk.submit(shot("a")).await;
    desk.fails(&job.id).await;
    desk.repair_writes();
    job
}

#[tokio::test]
async fn fetching_into_the_output_directory_can_be_followed_by_a_retry() {
    let desk = Device::with(Settings { max_retries: 0, ..settings("Desk") }).await;
    let job = undelivered(&desk).await;
    let _: Artifacts = desk.call(fetch(&job, &desk.renders())).await;
    let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
    desk.completes(&job.id).await;
    assert_eq!((desk.renders_started(&job.id), desk.delivered()), (1, three("a")));
}

#[tokio::test]
async fn a_retry_during_a_fetch_accepts_the_fetched_files() {
    let desk = Device::with(Settings { max_retries: 0, ..settings("Desk") }).await;
    let job = undelivered(&desk).await;
    desk.stop_at(Step::ReportPublished);
    let renders = desk.renders();
    let fetching = desk.call::<Artifacts>(fetch(&job, &renders));
    let retrying = async {
        desk.stops_at(Step::ReportPublished).await;
        let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
        desk.reaches(&job.id, JobState::Returning).await;
        desk.go_on();
    };
    tokio::join!(fetching, retrying);
    // The files in place name the first attempt.
    assert_eq!(desk.completes(&job.id).await.attempt, 2);
    assert_eq!((desk.renders_started(&job.id), desk.delivered()), (1, three("a")));
}
