//! Whose turn it is to use the graphics card.

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use tokio::sync::{Mutex, MutexGuard, watch};

/// How far a render has come. Read by the task that measures it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    /// The game starts, or the shot loads while another one renders.
    Waiting,
    /// The shot has the graphics card.
    Turn,
    /// Frames are kept.
    Exporting,
}

/// One render's place in the queue for the graphics card. Dropping it lets the
/// next one go on.
pub struct Card<'a> {
    queue: &'a Mutex<()>,
    room: &'a watch::Sender<bool>,
    turn: Option<Turn<'a>>,
}

struct Turn<'a> {
    room: &'a watch::Sender<bool>,
    _guard: MutexGuard<'a, ()>,
}

impl Drop for Turn<'_> {
    /// Only the render that has the card may let another one start early.
    fn drop(&mut self) {
        self.room.send_replace(false);
    }
}

impl<'a> Card<'a> {
    /// Takes the turn if nobody has it.
    pub fn new(queue: &'a Mutex<()>, room: &'a watch::Sender<bool>) -> Self {
        let turn = queue.try_lock().ok().map(|guard| Turn { room, _guard: guard });
        Self { queue, room, turn }
    }

    pub fn taken(&self) -> bool {
        self.turn.is_some()
    }

    /// Waits for the turn. May be dropped and called again.
    pub async fn take(&mut self) {
        if self.turn.is_none() {
            let guard = self.queue.lock().await;
            self.turn = Some(Turn { room: self.room, _guard: guard });
        }
    }
}

/// Shared with the measuring task, which runs beside the render.
#[derive(Default)]
pub struct Stage(AtomicU8);

impl Stage {
    pub fn set(&self, reach: Reach) {
        self.0.store(reach as u8, Relaxed);
    }

    pub fn get(&self) -> Reach {
        match self.0.load(Relaxed) {
            0 => Reach::Waiting,
            1 => Reach::Turn,
            _ => Reach::Exporting,
        }
    }
}
