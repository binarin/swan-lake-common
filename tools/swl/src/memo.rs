//! Answers kept for one run, shared between threads. Nothing is kept on
//! disk.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Mutex, OnceLock},
};

/// One answer per key, computed once: a second asker of a key whose answer
/// is being computed waits for that answer rather than asking again.
pub struct Memo<K, V> {
    slots: Mutex<HashMap<K, Arc<OnceLock<V>>>>,
}

impl<K, V> Default for Memo<K, V> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash, V: Clone> Memo<K, V> {
    /// The answer for `key`, from `compute` the first time.
    pub fn get_or(&self, key: K, compute: impl FnOnce() -> V) -> V {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .clone();
        slot.get_or_init(compute).clone()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::Duration,
    };

    use super::*;

    #[test]
    fn a_key_is_computed_once_and_a_second_asker_waits_for_it() {
        let memo: Memo<&str, usize> = Memo::default();
        let computed = AtomicUsize::new(0);
        let answers: Vec<usize> = thread::scope(|s| {
            let askers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        memo.get_or("k", || {
                            thread::sleep(Duration::from_millis(50));
                            computed.fetch_add(1, Ordering::SeqCst) + 7
                        })
                    })
                })
                .collect();
            askers.into_iter().map(|a| a.join().unwrap()).collect()
        });
        assert_eq!(answers, [7; 8]);
        assert_eq!(computed.load(Ordering::SeqCst), 1);
        assert_eq!(memo.get_or("other", || 1), 1);
    }
}
