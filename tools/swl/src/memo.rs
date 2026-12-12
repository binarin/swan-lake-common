//! Answers kept for one run, shared between threads, and work spread over a
//! few threads. Nothing is kept on disk.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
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

    /// Forgets every answer: each key is computed again.
    pub fn clear(&self) {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// `f` of each of `items` on up to `workers` threads, the answers in the
/// order of `items`, whichever finishes first.
pub fn parallel_map<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let answers: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    thread::scope(|s| {
        for _ in 0..workers.clamp(1, items.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let answer = f(item);
                    *answers[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
                }
            });
        }
    });
    answers
        .into_iter()
        .map(|a| {
            a.into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .expect("every item is answered")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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

    #[test]
    fn answers_keep_the_order_of_the_items_whichever_finishes_first() {
        let items: Vec<u64> = (0..6).collect();
        // The first items take longest.
        let answers = parallel_map(&items, 3, |i| {
            thread::sleep(Duration::from_millis(60 - 10 * i));
            i * 10
        });
        assert_eq!(answers, [0, 10, 20, 30, 40, 50]);
        assert!(parallel_map(&[] as &[u8], 8, |_| ()).is_empty());
    }
}
