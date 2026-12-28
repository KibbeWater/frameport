//! Decides whether a second game may load the next shot while one renders.

use crate::monitor::{Parts, Sample};
use frameport_core::{
    api::{Hardware, SpareGame},
    job::Usage,
};

const GIB: u64 = 1 << 30;
/// Graphics memory of a game that has loaded a shot and waits, until one was measured.
const SPARE_GPU: u64 = 5 * GIB / 2;
/// Left free for everything else on the screen.
const GPU_MARGIN: u64 = GIB / 2;
/// What the game needs beside its Java heap, and what the computer keeps.
const MEMORY_MARGIN: u64 = 4 * GIB;
/// A graphics card this full starts to move pictures to slower memory.
const FULL_PERCENT: u64 = 97;

/// What earlier exports have shown. Starts from nothing with every launch of
/// the worker.
#[derive(Debug, Default)]
pub struct Room {
    /// Most graphics memory in use during an export, without the other game.
    alone: Option<u64>,
    /// Most graphics memory that a game beside an export had.
    spare: Option<u64>,
    /// Two games were too much here.
    blocked: bool,
}

impl Room {
    /// `exporting` is the game that renders. Returns whether the card is now
    /// known to be too small for two.
    pub fn observe(&mut self, sample: &Sample, exporting: Option<u32>) -> bool {
        let Some(used) = sample.gpu_memory_used else { return false };
        let other = sample.games.iter().filter(|(pid, _)| Some(**pid) != exporting).map(|(_, b)| b).sum();
        self.alone = self.alone.max(Some(used.saturating_sub(other)));
        if other == 0 {
            return false;
        }
        self.spare = self.spare.max(Some(other));
        let full = sample.gpu_memory_total.is_some_and(|total| used >= total / 100 * FULL_PERCENT);
        full && !std::mem::replace(&mut self.blocked, true)
    }

    pub fn block(&mut self) {
        self.blocked = true;
    }

    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    /// `Err` says why not, once that is known for sure.
    pub fn check(
        &self,
        mode: SpareGame,
        sample: Option<&Sample>,
        heap: u64,
        games: usize,
    ) -> Result<bool, String> {
        match mode {
            SpareGame::Off => return Ok(false),
            _ if self.blocked => return Ok(false),
            SpareGame::On => return Ok(true),
            SpareGame::Automatic => {}
        }
        let Some(sample) = sample else { return Ok(false) };
        let (Some(total), Some(alone)) = (sample.gpu_memory_total, self.alone) else { return Ok(false) };
        let wanted = alone + self.spare.unwrap_or(SPARE_GPU) + GPU_MARGIN;
        if wanted > total {
            return Err(format!(
                "No spare game was started: it would take the graphics memory to {} of {} GB.",
                gigabytes(wanted),
                gigabytes(total)
            ));
        }
        let needed = heap + MEMORY_MARGIN;
        if games < 2 && sample.memory_free.is_none_or(|free| free < needed) {
            return Err(format!(
                "No spare game was started: it needs {} GB of free memory, and there are {}.",
                gigabytes(needed),
                sample.memory_free.map_or("unknown".into(), gigabytes)
            ));
        }
        Ok(true)
    }
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB as f64)
}

/// What to expect from this computer before anything was rendered.
pub fn advise(parts: Parts) -> Hardware {
    let Parts { gpu, gpu_memory, memory } = parts;
    // Cards are sold by round numbers and report slightly less.
    let whole = |bytes: u64| (bytes + GIB / 2) / GIB;
    let (recommended, advice) = match (gpu_memory.map(whole), memory.map(whole)) {
        (Some(gpu), _) if gpu < 6 => {
            (SpareGame::Off, format!("{gpu} GB of graphics memory is not enough for a second game."))
        }
        (_, Some(memory)) if memory < 20 => {
            (SpareGame::Off, format!("{memory} GB of memory is not enough for a second game."))
        }
        (Some(gpu), Some(_)) if gpu >= 12 => (
            SpareGame::On,
            format!("{gpu} GB of graphics memory has room for a second game, also with heavy shaders."),
        ),
        (Some(gpu), Some(_)) => (
            SpareGame::Automatic,
            format!(
                "{gpu} GB of graphics memory has room for a second game with some shaders and sizes. \
                 Frameport measures each shot and decides."
            ),
        ),
        _ => (SpareGame::Automatic, "Frameport cannot measure the graphics memory of this computer.".into()),
    };
    Hardware { gpu, gpu_memory_bytes: gpu_memory, memory_bytes: memory, spare_game: recommended, advice }
}

/// Averages and peaks of one export.
#[derive(Debug, Default)]
pub struct Record {
    gpu: Average,
    cpu: Average,
    usage: Usage,
}

#[derive(Debug, Default)]
struct Average {
    sum: f64,
    count: u32,
}

impl Average {
    fn add(&mut self, value: Option<f64>) {
        if let Some(value) = value {
            self.sum += value;
            self.count += 1;
        }
    }

    fn get(&self) -> Option<u32> {
        (self.count > 0).then(|| (self.sum / f64::from(self.count)).round() as u32)
    }
}

impl Record {
    pub fn add(&mut self, sample: &Sample) {
        self.gpu.add(sample.gpu_percent);
        self.cpu.add(sample.cpu_percent);
        let usage = &mut self.usage;
        usage.gpu_memory_bytes = sample.gpu_memory_total;
        usage.gpu_memory_peak_bytes = usage.gpu_memory_peak_bytes.max(sample.gpu_memory_used);
        usage.memory_bytes = sample.memory_total;
        let used =
            sample.memory_total.zip(sample.memory_free).map(|(total, free)| total.saturating_sub(free));
        usage.memory_peak_bytes = usage.memory_peak_bytes.max(used);
    }

    /// `None` if nothing was measured.
    pub fn finish(self) -> Option<Usage> {
        let usage = Usage { gpu_percent: self.gpu.get(), cpu_percent: self.cpu.get(), ..self.usage };
        (usage != Usage::default()).then_some(usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample(used: u64, total: u64, games: &[(u32, u64)]) -> Sample {
        Sample {
            gpu_percent: Some(80.0),
            gpu_memory_used: Some(used * GIB),
            gpu_memory_total: Some(total * GIB),
            cpu_percent: Some(30.0),
            memory_free: Some(40 * GIB),
            memory_total: Some(64 * GIB),
            games: games.iter().map(|(pid, gb)| (*pid, gb * GIB)).collect::<BTreeMap<_, _>>(),
        }
    }

    const HEAP: u64 = 6 * GIB;

    #[test]
    fn automatic_measures_before_it_decides() {
        let mut room = Room::default();
        let first = sample(4, 8, &[(1, 4)]);
        let auto = |room: &Room, s: &Sample| room.check(SpareGame::Automatic, Some(s), HEAP, 1);
        assert_eq!(auto(&room, &first), Ok(false), "nothing has rendered yet");
        assert_eq!(room.check(SpareGame::Automatic, None, HEAP, 1), Ok(false), "nothing can be measured");
        assert!(!room.observe(&first, Some(1)));
        assert_eq!(auto(&room, &first), Ok(true));

        // A heavier shot leaves no room, and that stays known.
        room.observe(&sample(6, 8, &[(1, 5)]), Some(1));
        assert!(auto(&room, &first).unwrap_err().contains("9.0 of 8.0 GB"));
        let mut bigger = first.clone();
        bigger.gpu_memory_total = Some(12 * GIB);
        assert_eq!(auto(&room, &bigger), Ok(true));
        bigger.memory_free = Some(8 * GIB);
        assert!(auto(&room, &bigger).unwrap_err().contains("10.0 GB of free memory"));
        // The second game runs already, so it needs nothing more.
        assert_eq!(room.check(SpareGame::Automatic, Some(&bigger), HEAP, 2), Ok(true));
    }

    #[test]
    fn a_measured_spare_replaces_the_guess() {
        let mut room = Room::default();
        let both = sample(7, 9, &[(1, 5), (2, 1)]);
        room.observe(&both, Some(1));
        assert_eq!((room.alone, room.spare), (Some(6 * GIB), Some(GIB)));
        assert_eq!(room.check(SpareGame::Automatic, Some(&both), HEAP, 2), Ok(true));
    }

    #[test]
    fn a_full_card_ends_it() {
        let mut room = Room::default();
        assert!(!room.observe(&sample(8, 8, &[(1, 8)]), Some(1)), "one game may fill the card");
        assert!(room.observe(&sample(8, 8, &[(1, 5), (2, 3)]), Some(1)));
        assert!(!room.observe(&sample(8, 8, &[(1, 5), (2, 3)]), Some(1)), "it is told once");
        assert_eq!(room.check(SpareGame::On, None, HEAP, 2), Ok(false));
    }

    #[test]
    fn the_owner_decides() {
        let room = Room::default();
        assert_eq!(room.check(SpareGame::On, None, HEAP, 1), Ok(true));
        assert_eq!(room.check(SpareGame::Off, Some(&sample(1, 24, &[])), HEAP, 1), Ok(false));
    }

    #[test]
    fn advice_follows_the_hardware() {
        let advice = |gpu: u64, memory: u64| {
            // Real cards report a little less than the box says.
            let gpu_memory = Some(gpu * GIB - GIB / 10);
            advise(Parts { gpu: None, gpu_memory, memory: Some(memory * GIB - GIB / 10) }).spare_game
        };
        assert_eq!(advice(4, 64), SpareGame::Off);
        assert_eq!(advice(24, 16), SpareGame::Off);
        assert_eq!(advice(8, 64), SpareGame::Automatic);
        assert_eq!(advice(12, 32), SpareGame::On);
        assert_eq!(advise(Parts::default()).spare_game, SpareGame::Automatic);
    }

    #[test]
    fn a_record_holds_averages_and_peaks() {
        let mut record = Record::default();
        record.add(&sample(4, 8, &[]));
        record.add(&Sample { gpu_percent: Some(100.0), ..sample(6, 8, &[]) });
        record.add(&Sample { gpu_percent: None, ..sample(5, 8, &[]) });
        let usage = record.finish().unwrap();
        assert_eq!((usage.gpu_percent, usage.cpu_percent), (Some(90), Some(30)));
        assert_eq!(usage.gpu_memory_peak_bytes, Some(6 * GIB));
        assert_eq!(usage.memory_peak_bytes, Some(24 * GIB));
        assert_eq!(Record::default().finish(), None);
    }
}
