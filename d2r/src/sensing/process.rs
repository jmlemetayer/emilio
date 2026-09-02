//! Watches for the game process starting and stopping.
//!
//! This is a poller, not a subscriber. WMI was the other option: it would let Windows push
//! process notifications instead of polling for them. That idea was dropped because a WMI
//! connection is `!Send`, so it cannot be owned by an async task -- it would need its own thread
//! and its own runtime anyway. Polling was measured as good enough. It also keeps the crate
//! portable, and 250ms of delay does not matter for an event that only says whether the game is
//! up.
//!
//! Asking the operating system for the process list blocks the caller, so the poll runs on its
//! own thread instead of on the async runtime.

use std::collections::HashSet;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sysinfo::{ProcessesToUpdate, System};
use tokio::sync::mpsc::UnboundedSender;

use super::OsEvent;
use crate::Result;

/// The name the game runs under.
const PROCESS_NAME: &str = "D2R.exe";

/// How often to look, unless the caller asks for something else.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// A running watch over the game process.
///
/// The watch stops on its own once the receiving end of the channel is dropped. It notices
/// within one poll interval. Keeping this handle around is only needed if you want to
/// [`join`](Self::join) it.
pub struct ProcessWatcher {
    handle: JoinHandle<()>,
}

impl ProcessWatcher {
    /// Blocks until the watch has stopped.
    pub fn join(self) -> thread::Result<()> {
        self.handle.join()
    }
}

/// Starts watching for the game process, reporting into `sender`.
///
/// A game that is already running when the watch starts is still reported as having started, so
/// a caller never has to check for itself.
pub fn watch(sender: UnboundedSender<OsEvent>, interval: Duration) -> Result<ProcessWatcher> {
    let handle = thread::Builder::new()
        .name("d2r-process".to_owned())
        .spawn(move || run(&sender, interval))?;

    Ok(ProcessWatcher { handle })
}

/// The poll loop, until the receiving end goes away.
fn run(sender: &UnboundedSender<OsEvent>, interval: Duration) {
    let mut system = System::new();
    let mut previous = HashSet::new();

    tracing::debug!(?interval, "watching for the game process");

    while !sender.is_closed() {
        let current = running_pids(&mut system);

        for event in diff(&previous, &current) {
            tracing::debug!(?event, "the game process moved");

            if sender.send(event).is_err() {
                return;
            }
        }

        previous = current;
        thread::sleep(interval);
    }
}

/// Asks the operating system which game processes exist right now.
fn running_pids(system: &mut System) -> HashSet<u32> {
    system.refresh_processes(ProcessesToUpdate::All, true);

    system
        .processes_by_exact_name(PROCESS_NAME.as_ref())
        .map(|process| process.pid().as_u32())
        .collect()
}

/// Turns the difference between two observations into the events that difference means.
fn diff(previous: &HashSet<u32>, current: &HashSet<u32>) -> Vec<OsEvent> {
    let started = current
        .difference(previous)
        .copied()
        .map(OsEvent::ProcessStarted);

    let stopped = previous
        .difference(current)
        .copied()
        .map(OsEvent::ProcessStopped);

    started.chain(stopped).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pids(pids: &[u32]) -> HashSet<u32> {
        pids.iter().copied().collect()
    }

    #[test]
    fn reports_nothing_when_nothing_changed() {
        assert!(diff(&pids(&[42]), &pids(&[42])).is_empty());
        assert!(diff(&pids(&[]), &pids(&[])).is_empty());
    }

    #[test]
    fn reports_a_process_that_appeared() {
        assert_eq!(
            diff(&pids(&[]), &pids(&[42])),
            vec![OsEvent::ProcessStarted(42)]
        );
    }

    #[test]
    fn reports_a_process_that_went_away() {
        assert_eq!(
            diff(&pids(&[42]), &pids(&[])),
            vec![OsEvent::ProcessStopped(42)]
        );
    }

    /// A game that was already running before the watch starts still has to be reported. That
    /// is why the first poll compares against nothing, instead of quietly using it as a baseline.
    #[test]
    fn reports_a_process_that_was_already_running() {
        assert_eq!(
            diff(&HashSet::new(), &pids(&[42])),
            vec![OsEvent::ProcessStarted(42)]
        );
    }

    /// Restarting the game between two polls looks like one process leaving and a different one
    /// arriving. Both halves have to survive.
    #[test]
    fn reports_both_halves_of_a_restart() {
        let events = diff(&pids(&[42]), &pids(&[43]));

        assert_eq!(events.len(), 2);
        assert!(events.contains(&OsEvent::ProcessStarted(43)));
        assert!(events.contains(&OsEvent::ProcessStopped(42)));
    }
}
