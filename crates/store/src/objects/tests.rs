use super::*;
use crate::Store;
use std::sync::Barrier;

struct Home {
    dir: tempfile::TempDir,
    store: Store,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        Self { dir, store }
    }
    /// Drops every handle and opens the same directory again.
    fn reopen(self) -> Self {
        let Self { dir, store } = self;
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        Self { dir, store }
    }
    fn objects(&self) -> &Objects {
        &self.store.objects
    }
    fn quarantined(&self) -> usize {
        fs::read_dir(&self.objects().0.quarantine).unwrap().count()
    }
    /// Files in `staging`, without the quarantine directory.
    fn staged(&self) -> usize {
        fs::read_dir(&self.objects().0.staging)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file())
            .count()
    }
    fn have(&self, data: &[u8]) -> Option<u64> {
        let need = self.objects().missing(&[(Digest::of(data), data.len() as u64)]).unwrap();
        need.first().map(|n| n.have)
    }
}

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

fn contents(o: &Objects, d: &Digest) -> Vec<u8> {
    let mut out = Vec::new();
    o.read(d).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn part_file(h: &Home, bytes: &[u8]) -> PathBuf {
    h.objects().part(&Digest::of(bytes))
}

#[test]
fn imports_are_content_addressed() {
    let h = Home::new();
    let bytes = data(700_000, 1);
    let (digest, size) = h.objects().import(&bytes[..]).unwrap();
    assert_eq!((digest.clone(), size), (Digest::of(&bytes), 700_000));
    let file = h.dir.path().join("in.bin");
    fs::write(&file, &bytes).unwrap();
    assert_eq!(h.objects().import_file(&file).unwrap(), (digest.clone(), size));
    assert_eq!(contents(h.objects(), &digest), bytes);
    assert_eq!(h.objects().info().unwrap().objects, 1);
    assert_eq!(h.staged(), 0);
    h.objects().verify(&digest).unwrap();

    let (empty, _) = h.objects().import(io::empty()).unwrap();
    assert_eq!(contents(h.objects(), &empty), b"");
}

#[test]
fn import_errors_name_the_file_but_not_its_directory() {
    let h = Home::new();
    let e = h.objects().import_file(&h.dir.path().join("secret-dir/replay.zip")).unwrap_err();
    assert_eq!(e.code, ErrorCode::InputMissing);
    assert!(e.message.contains("replay.zip") && !e.message.contains("secret-dir"));
}

#[test]
fn interrupted_transfer_resumes_after_a_restart() {
    let h = Home::new();
    let bytes = data(300_000, 2);
    let digest = Digest::of(&bytes);
    let e = h.objects().receive(&digest, 300_000, 0, &bytes[..100_000]).unwrap_err();
    assert_eq!((e.code, e.retryable), (ErrorCode::TransferInterrupted, true));
    assert!(!h.objects().contains(&digest, 300_000).unwrap());

    let h = h.reopen();
    assert_eq!(h.have(&bytes), Some(100_000));
    // The wrong offset is refused and does not lose the prefix.
    assert!(h.objects().receive(&digest, 300_000, 50, &bytes[50..]).is_err());
    h.objects().receive(&digest, 300_000, 100_000, &bytes[100_000..]).unwrap();
    assert_eq!(h.have(&bytes), None);
    assert_eq!(contents(h.objects(), &digest), bytes);
    assert_eq!(h.staged(), 0);
    // Repeating a finished transfer is harmless.
    h.objects().receive(&digest, 300_000, 0, io::empty()).unwrap();
}

/// A killed process can leave bytes that were never checkpointed.
#[test]
fn unconfirmed_tail_is_cut_before_resuming() {
    let h = Home::new();
    let bytes = data(10_000, 3);
    let digest = Digest::of(&bytes);
    h.objects().receive(&digest, 10_000, 0, &bytes[..4_000]).unwrap_err();
    let mut part = OpenOptions::new().append(true).open(part_file(&h, &bytes)).unwrap();
    part.write_all(b"garbage from a torn write").unwrap();
    drop(part);
    let h = h.reopen();
    assert_eq!(h.have(&bytes), Some(4_000));
    h.objects().receive(&digest, 10_000, 4_000, &bytes[4_000..]).unwrap();
    assert_eq!(contents(h.objects(), &digest), bytes);
}

#[test]
fn damaged_prefix_is_found_on_resume() {
    let h = Home::new();
    let bytes = data(10_000, 4);
    let digest = Digest::of(&bytes);
    h.objects().receive(&digest, 10_000, 0, &bytes[..4_000]).unwrap_err();
    fs::write(part_file(&h, &bytes), data(4_000, 99)).unwrap();
    let e = h.objects().receive(&digest, 10_000, 4_000, &bytes[4_000..]).unwrap_err();
    assert_eq!(e.code, ErrorCode::TransferInterrupted);
    assert_eq!((h.have(&bytes), h.quarantined()), (Some(0), 1));
    h.objects().receive(&digest, 10_000, 0, &bytes[..]).unwrap();
}

#[test]
fn shortened_partial_file_restarts() {
    let h = Home::new();
    let bytes = data(10_000, 5);
    h.objects().receive(&Digest::of(&bytes), 10_000, 0, &bytes[..4_000]).unwrap_err();
    fs::write(part_file(&h, &bytes), b"short").unwrap();
    assert_eq!(h.have(&bytes), Some(0));
}

#[test]
fn wrong_content_never_becomes_visible() {
    let h = Home::new();
    let bytes = data(5_000, 6);
    let digest = Digest::of(&bytes);
    let e = h.objects().receive(&digest, 5_000, 0, &data(5_000, 7)[..]).unwrap_err();
    assert_eq!(e.code, ErrorCode::DigestMismatch);
    assert_eq!((h.have(&bytes), h.quarantined(), h.staged()), (Some(0), 1, 0));
    // More bytes than announced.
    let e = h.objects().receive(&digest, 5_000, 0, &data(5_001, 6)[..]).unwrap_err();
    assert_eq!(e.code, ErrorCode::LimitExceeded);
    assert!(!h.objects().contains(&digest, 5_000).unwrap());
}

#[test]
fn verify_quarantines_a_damaged_object() {
    let h = Home::new();
    let bytes = data(5_000, 8);
    let (digest, _) = h.objects().import(&bytes[..]).unwrap();
    fs::write(h.objects().path(&digest).unwrap(), data(5_000, 9)).unwrap();
    assert_eq!(h.objects().verify(&digest).unwrap_err().code, ErrorCode::DigestMismatch);
    assert_eq!(h.objects().read(&digest).unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(h.quarantined(), 1);
    h.objects().import(&bytes[..]).unwrap();
    h.objects().verify(&digest).unwrap();
}

#[test]
fn concurrent_writers_of_one_object_all_succeed() {
    let h = Home::new();
    let bytes = data(400_000, 10);
    let digest = Digest::of(&bytes);
    let barrier = Barrier::new(8);
    std::thread::scope(|s| {
        for i in 0..8 {
            let (barrier, bytes, digest, objects) = (&barrier, &bytes, &digest, h.objects());
            s.spawn(move || {
                barrier.wait();
                if i % 2 == 0 {
                    objects.receive(digest, 400_000, 0, &bytes[..]).unwrap();
                } else {
                    objects.import(&bytes[..]).unwrap();
                }
            });
        }
    });
    assert_eq!(contents(h.objects(), &digest), bytes);
    assert_eq!((h.objects().info().unwrap().objects, h.staged()), (1, 0));
}

#[test]
fn second_writer_does_not_disturb_the_first() {
    let h = Home::new();
    let bytes = data(10_000, 11);
    let digest = Digest::of(&bytes);
    let mut first = h.objects().stage(&digest, 10_000, 0).unwrap();
    first.write(&bytes[..6_000]).unwrap();
    assert_eq!(h.have(&bytes), Some(0));
    assert!(h.objects().stage(&digest, 10_000, 6_000).is_err());
    // A losing private writer leaves nothing behind.
    drop(h.objects().stage(&digest, 10_000, 0).unwrap());
    let mut second = h.objects().stage(&digest, 10_000, 0).unwrap();
    second.write(&bytes).unwrap();
    second.commit().unwrap();
    first.write(&bytes[6_000..]).unwrap();
    first.commit().unwrap();
    assert_eq!(contents(h.objects(), &digest), bytes);
    assert_eq!(h.staged(), 0);
}

#[test]
fn evicts_by_last_use_and_respects_holds() {
    let h = Home::new();
    let o = h.objects();
    let digests: Vec<Digest> = (0..4).map(|i| o.import(&data(1_000, i)[..]).unwrap().0).collect();
    let later = now_ms() + 10 * LAST_USE_GRANULARITY_MS;
    for (i, order) in [(0, 3), (1, 0), (2, 1), (3, 2)] {
        o.touch_at(&digests[i], later + order * 2 * LAST_USE_GRANULARITY_MS).unwrap();
    }
    let present = || digests.iter().map(|d| o.contains(d, 1_000).unwrap()).collect::<Vec<_>>();

    let hold = o.hold(&digests[1..2]).unwrap();
    let info = o.evict(2_500).unwrap();
    assert_eq!((info.bytes, info.pinned_bytes, info.objects), (2_000, 1_000, 2));
    assert_eq!(present(), [true, true, false, false]);
    o.evict(0).unwrap();
    assert_eq!(present(), [false, true, false, false]);
    drop(hold);
    assert_eq!(o.evict(0).unwrap().bytes, 0);
    assert_eq!(o.hold(&digests[1..2]).err().unwrap().code, ErrorCode::InputMissing);
}

#[test]
fn reopening_repairs_the_index() {
    let h = Home::new();
    let (lost, _) = h.objects().import(&b"lost"[..]).unwrap();
    let (torn, _) = h.objects().import(&b"torn"[..]).unwrap();
    let (orphan, _) = h.objects().import(&b"orphan"[..]).unwrap();
    fs::remove_file(h.objects().path(&lost).unwrap()).unwrap();
    fs::write(h.objects().path(&torn).unwrap(), b"to").unwrap();
    h.objects().delete_rows(&[&orphan]).unwrap();
    fs::write(h.dir.path().join("staging/.import-abc"), b"x").unwrap();
    let h = h.reopen();
    assert!(!h.objects().contains(&lost, 4).unwrap());
    assert!(!h.objects().contains(&torn, 4).unwrap());
    assert!(h.objects().contains(&orphan, 6).unwrap());
    assert_eq!((h.objects().info().unwrap().objects, h.quarantined(), h.staged()), (1, 1, 0));
}

#[test]
fn old_partials_are_pruned_but_live_ones_stay() {
    let h = Home::new();
    let (a, b) = (data(100, 1), data(100, 2));
    h.objects().receive(&Digest::of(&a), 100, 0, &a[..50]).unwrap_err();
    h.objects().prune_staging(Duration::from_secs(3600)).unwrap();
    assert_eq!(h.have(&a), Some(50));
    let mut live = h.objects().stage(&Digest::of(&b), 100, 0).unwrap();
    live.write(&b).unwrap();
    h.objects().prune_staging(Duration::ZERO).unwrap();
    assert_eq!(h.have(&a), Some(0));
    live.commit().unwrap();
}

#[test]
fn disk_space_is_checked_before_staging() {
    let h = Home::new();
    let e = h.objects().stage(&Digest::of(b"x"), i64::MAX as u64, 0).err().unwrap();
    assert_eq!(e.code, ErrorCode::InsufficientDisk);
    assert!(e.required.is_some() && e.available.is_some());
    assert_eq!(h.staged(), 0);
}
