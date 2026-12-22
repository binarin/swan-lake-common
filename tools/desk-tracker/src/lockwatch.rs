//! Lock and unlock from the screen locker's lifetime. The lock script opens
//! a pipe to `watch-lock` before starting swaylock, which inherits it and
//! keeps it open while it runs, daemonized or not. Once swaylock reports the
//! lock held, the script writes "locked" and closes its own end; end of file
//! then means every swaylock process has exited: the session was unlocked.

use std::io::BufRead;

use crate::event::Kind;

/// Reads the pipe until end of file and passes the lock and the unlock to
/// `record`. Without "locked" swaylock did not lock (it failed, or another
/// locker holds the session), so nothing is recorded.
pub fn watch(reader: impl BufRead, mut record: impl FnMut(Kind)) {
    let mut locked = false;
    for line in reader.lines() {
        match line {
            Ok(line) if line.trim() == "locked" && !locked => {
                locked = true;
                record(Kind::Lock);
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!("reading the lock pipe: {e}");
                break;
            }
        }
    }
    if locked {
        record(Kind::Unlock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &str) -> Vec<Kind> {
        let mut seen = Vec::new();
        watch(input.as_bytes(), |kind| seen.push(kind));
        seen
    }

    #[test]
    fn a_held_lock_records_lock_then_unlock_at_eof() {
        assert_eq!(kinds("locked\n"), [Kind::Lock, Kind::Unlock]);
        assert_eq!(kinds("locked"), [Kind::Lock, Kind::Unlock]);
        assert_eq!(kinds("locked\nlocked\n"), [Kind::Lock, Kind::Unlock]);
    }

    #[test]
    fn a_failed_lock_records_nothing() {
        assert!(kinds("").is_empty());
        assert!(kinds("something else\n").is_empty());
    }
}
