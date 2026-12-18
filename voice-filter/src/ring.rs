//! One producer and one consumer. Only the worker can clear both queues,
//! after the audio thread has handed them back for reinitialization.
use std::sync::atomic::{
    AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

const SIZE: usize = 65536;
pub struct Ring {
    data: Vec<AtomicU32>,
    read: AtomicUsize,
    write: AtomicUsize,
}

impl Ring {
    pub fn new() -> Self {
        Self {
            data: (0..SIZE).map(|_| AtomicU32::default()).collect(),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
        }
    }

    pub fn clear(&self) {
        self.read.store(self.write.load(Acquire), Release);
    }

    // Called by either endpoint. Only the opposite cursor may advance
    // during the snapshot, and neither endpoint runs during clear().
    pub fn queued(&self) -> usize {
        let read = self.read.load(Acquire);
        self.write.load(Acquire).wrapping_sub(read)
    }

    pub fn push(&self, samples: &[f32]) -> bool {
        let w = self.write.load(Relaxed);
        let used = w.wrapping_sub(self.read.load(Acquire));
        if samples.len() > SIZE.saturating_sub(used) {
            return false;
        }
        for (i, s) in samples.iter().enumerate() {
            self.data[w.wrapping_add(i) % SIZE].store(s.to_bits(), Relaxed);
        }
        self.write.store(w.wrapping_add(samples.len()), Release);
        true
    }

    pub fn pop(&self, samples: &mut [f32]) -> bool {
        let r = self.read.load(Relaxed);
        if self.write.load(Acquire).wrapping_sub(r) < samples.len() {
            return false;
        }
        for (i, s) in samples.iter_mut().enumerate() {
            *s = f32::from_bits(self.data[r.wrapping_add(i) % SIZE].load(Relaxed));
        }
        self.read.store(r.wrapping_add(samples.len()), Release);
        true
    }
}

#[test]
fn wraps_without_overwriting_or_partial_reads() {
    let ring = Ring::new();
    ring.read.store(usize::MAX - 1, Relaxed);
    ring.write.store(usize::MAX - 1, Relaxed);
    assert!(ring.push(&vec![1.0; SIZE]));
    assert_eq!(ring.queued(), SIZE);
    assert!(!ring.push(&[99.0]));
    assert!(ring.pop(&mut vec![0.0; SIZE - 1]));
    assert!(ring.push(&[2.0, 3.0]));
    let mut block = [0.0; 3];
    assert!(!ring.pop(&mut [0.0; 4]));
    assert!(ring.pop(&mut block));
    assert_eq!(block, [1.0, 2.0, 3.0]);
    assert_eq!(ring.queued(), 0);
}
