//! Wires the classifier and the player to the tracker.
//!
//! Everything that decides anything lives elsewhere and takes its times as arguments. This
//! module owns the clock, drives the classifier's burst window, and passes what comes out to
//! the tracker -- along with whatever the player asked for by hand.
//!
//! [`follow`] runs for as long as the application does, but the watchers underneath it do not.
//! A change of settings replaces the watchers and leaves the [`Tracker`] where it is. That is
//! because the runs counted so far, and the number the next one will take, belong to the
//! session, not to the directory being watched. Rebuilding the tracker to change a hotkey would
//! restart the count at one and throw away whatever run was in progress.
//!
//! That is why the settings arrive as a [`Command`], not as a plain argument: there is nothing
//! to follow until the window says what to follow, and it may say so again later.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use d2r::classifier::{Classifier, FileFingerprints, GameEvent};
use d2r::sensing::{OsEvent, file, process};
use futures::SinkExt;
use futures::channel::mpsc::Sender;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant as Deadline, sleep_until};

use super::{Input, Run, State, Tracker};
use crate::hotkeys::{self, Bindings, HotkeyWatcher, Intent};
use crate::settings::Settings;

/// What the window can ask of the tracking.
#[derive(Debug, Clone)]
pub enum Command {
    /// Watch this directory and bind these keys, dropping whatever was being watched before.
    Follow(Settings),

    /// Give the keys back for a moment, and go on watching the saves.
    ///
    /// A registered key never reaches the window -- Windows delivers it to whoever registered
    /// it instead. So if a player is asked to press the key they want, pressing one Emilio
    /// already holds cannot be heard. That includes the key they are about to replace.
    Release,

    /// Take these keys, having given the last ones back.
    Bind(Bindings),
}

/// What the tracking has to say for itself.
#[derive(Debug, Clone)]
pub enum Report {
    /// Where to send [`Command`]s. Sent once, before anything is being watched.
    Ready(UnboundedSender<Command>),

    /// Something happened.
    Saw(Update),
}

/// Something worth telling the rest of the application about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// A run finished.
    Finished(Run),

    /// The player moved somewhere else.
    Moved(State),

    /// A run's clock started, or started again, counting from this instant.
    ///
    /// Not the same as entering a game. A run is timed from the end of the previous one, so
    /// this event arrives while the player is still in the menu, deciding what to do next.
    ///
    /// The instant is all a clock on screen needs. It counts forward on its own from there,
    /// instead of being told the current count ten times a second.
    Started {
        /// Which run of the session it is.
        index: u32,

        /// Who it is for, when anything has said.
        character: Option<String>,

        /// The instant to count from.
        since: Instant,
    },

    /// The run's clock resumed after a hold, counting from this instant as if the run had
    /// started here.
    ///
    /// Not a new run -- the index and character are unchanged. Whatever time had already
    /// passed before the hold is folded into where this instant sits. So counting forward from
    /// it picks up exactly where the hold began.
    Resumed(Instant),

    /// The run's clock is held, frozen at how long it had gone before the hold.
    Held(Duration),

    /// The game saved during a run.
    ///
    /// Forwarded on its own, for item tracking later. Only sent while a run is in progress -- a
    /// save with nothing to attribute it to is not worth passing on.
    Saved {
        /// Who saved.
        character: String,
    },
}

/// Everything that has to be replaced together when the settings change.
///
/// The three watchers are held only to keep them alive. Dropping this struct stops them -- that
/// is how a hotkey gives its keys back before the same keys get bound again.
struct Watching {
    _processes: process::ProcessWatcher,
    _files: file::FileWatcher,
    hotkeys: Option<HotkeyWatcher>,
    events: UnboundedReceiver<OsEvent>,
    intents: UnboundedReceiver<Intent>,
    classifier: Classifier,
    fingerprints: FileFingerprints,
    listening: bool,
}

impl Watching {
    /// Gives the keys back, and stops listening for what they would have said.
    ///
    /// Listening is turned off first, so that the channel closing behind the watcher is read as
    /// what it really is -- not as the hotkeys having failed.
    fn release(&mut self) {
        self.listening = false;
        self.hotkeys = None;
    }

    /// Takes a set of keys, having first given back whatever was held before.
    fn bind(&mut self, bindings: Bindings) {
        self.release();

        let (presses, intents) = unbounded_channel();

        match hotkeys::watch(presses, bindings) {
            Ok(watcher) => {
                self.hotkeys = Some(watcher);
                self.intents = intents;
                self.listening = true;
            }
            Err(error) => {
                tracing::error!(%error, "cannot bind the hotkeys, so nothing can be said by hand");
            }
        }
    }
}

/// What the loop found to do next.
enum Next {
    /// The tracker has something to take.
    Take(Input),

    /// Watch something else from now on.
    Follow(Settings),

    /// Give the keys back, or take a new set.
    Rekey(Option<Bindings>),

    /// Nothing, but go round again.
    Again,

    /// The window has gone.
    Done,
}

/// Follows the game until the window closes, reporting anything that changes.
///
/// Sending is best-effort. A window that falls behind misses updates, instead of holding the
/// tracker up.
pub async fn follow(reports: &mut Sender<Report>) {
    let (orders, mut commands) = unbounded_channel();

    if reports.send(Report::Ready(orders)).await.is_err() {
        return;
    }

    let mut tracker = Tracker::new();
    let mut watching: Option<Watching> = None;

    loop {
        let Some(active) = watching.as_mut() else {
            // Nothing is being watched yet, or the last thing failed to start. Only the window
            // can change that.
            match commands.recv().await {
                Some(Command::Follow(settings)) => {
                    watching = bind(&settings);
                    continue;
                }

                // There are no keys to give back or take while nothing is being watched.
                Some(Command::Release | Command::Bind(_)) => continue,
                None => return,
            }
        };

        let deadline = active.classifier.deadline();

        let next = tokio::select! {
            // Drain events first. `biased` is tokio::select!'s own keyword, not a Rust one: it
            // checks branches in the order written instead of at random. A write arriving now
            // belongs to the burst being gathered, and judging that burst too early would split
            // one action into two.
            biased;

            event = active.events.recv() => match event {
                Some(event) => active
                    .classifier
                    .observe(&event, Instant::now(), &mut active.fingerprints)
                    .map_or(Next::Again, |event| Next::Take(Input::Game(event))),
                None => Next::Done,
            },

            intent = active.intents.recv(), if active.listening => match intent {
                Some(intent) => Next::Take(asked(intent)),
                None => {
                    tracing::warn!("the hotkeys have stopped, so nothing can be said by hand now");
                    active.listening = false;
                    Next::Again
                }
            },

            command = commands.recv() => match command {
                Some(Command::Follow(settings)) => Next::Follow(settings),
                Some(Command::Release) => Next::Rekey(None),
                Some(Command::Bind(bindings)) => Next::Rekey(Some(bindings)),
                None => Next::Done,
            },

            // Guarded because wait_until(None) resolves at once. Without the guard, this
            // branch would win every time no burst is open, instead of waiting for one.
            () = wait_until(deadline), if deadline.is_some() => active
                .classifier
                .flush(Instant::now())
                .map_or(Next::Again, |event| Next::Take(Input::Game(event))),
        };

        match next {
            Next::Take(input) => {
                if apply(&mut tracker, input, reports).is_err() {
                    return;
                }
            }

            // The old watchers are dropped before the new ones start. Otherwise, binding a key
            // to what it was already bound to would be refused by its own earlier registration.
            Next::Follow(settings) => {
                drop(watching.take());
                watching = bind(&settings);
            }

            Next::Rekey(bindings) => {
                if let Some(active) = watching.as_mut() {
                    match bindings {
                        Some(bindings) => active.bind(bindings),
                        None => active.release(),
                    }
                }
            }

            Next::Again => {}
            Next::Done => return,
        }
    }
}

/// Starts watching what the settings describe, or says why nothing is being watched.
fn bind(settings: &Settings) -> Option<Watching> {
    let (raw, events) = unbounded_channel();
    let (presses, intents) = unbounded_channel();

    let processes = match process::watch(raw.clone(), process::DEFAULT_POLL_INTERVAL) {
        Ok(watcher) => watcher,
        Err(error) => {
            tracing::error!(%error, "cannot watch for the game, so nothing will be tracked");
            return None;
        }
    };

    let files = match file::watch(raw.clone(), &settings.saves) {
        Ok(watcher) => watcher,
        Err(error) => {
            tracing::error!(
                %error,
                directory = %settings.saves.display(),
                "cannot watch the saves, so nothing will be tracked"
            );
            return None;
        }
    };

    let hotkeys = match hotkeys::watch(presses, settings.hotkeys) {
        Ok(watcher) => watcher,
        Err(error) => {
            tracing::error!(%error, "cannot bind the hotkeys, so nothing can be said by hand");
            return None;
        }
    };

    let mut fingerprints = FileFingerprints;
    let mut classifier = Classifier::new();

    classifier.prime(existing_files(&settings.saves), &mut fingerprints);
    tracing::debug!(directory = %settings.saves.display(), "following the game");

    Some(Watching {
        _processes: processes,
        _files: files,
        hotkeys: Some(hotkeys),
        events,
        intents,
        classifier,
        fingerprints,
        listening: true,
    })
}

/// There is no window left to report to, so there is nothing left to do.
struct Gone;

/// Passes one update to the window.
///
/// A window that is not keeping up misses the update, instead of holding the tracker up -- and
/// that is the right way round. The clock ticks ten times a second, and none of those ticks is
/// worth waiting on.
fn report(reports: &mut Sender<Report>, update: Update) -> std::result::Result<(), Gone> {
    match reports.try_send(Report::Saw(update)) {
        Ok(()) => Ok(()),
        Err(error) if error.is_full() => {
            tracing::warn!("the window is not keeping up, so it missed an update");
            Ok(())
        }
        Err(_) => Err(Gone),
    }
}

/// What the tracker calls the thing the player pressed.
fn asked(intent: Intent) -> Input {
    match intent {
        Intent::Start => Input::StartRequested,
        Intent::Stop => Input::StopRequested,
        Intent::Pause => Input::PauseRequested,
    }
}

/// Hands one input to the tracker and reports whatever it changed.
fn apply(
    tracker: &mut Tracker,
    input: Input,
    reports: &mut Sender<Report>,
) -> std::result::Result<(), Gone> {
    let at = Instant::now();

    // Read before the tracker sees this input. A save that arrives as a run ends belongs to the
    // run that is ending, not the one about to start.
    let in_run = tracker.state().in_run();
    let saved = match &input {
        Input::Game(GameEvent::Saved { character }) if in_run => Some(Update::Saved {
            character: character.clone(),
        }),
        _ => None,
    };

    let runs_before = tracker.runs().len();
    let clock_before = tracker.started();

    let moved = tracker.observe(&input, at);

    if let Some(saved) = saved {
        report(reports, saved)?;
    }

    // Reported in the order these things happen: one run ends, the player is somewhere else,
    // and the clock of the next run is already going.
    if tracker.runs().len() > runs_before
        && let Some(run) = tracker.runs().last()
    {
        report(reports, Update::Finished(run.clone()))?;
    }

    if let Some(state) = moved {
        report(reports, Update::Moved(state))?;
    }

    if tracker.started() != clock_before
        && let Some(index) = tracker.state().index()
    {
        report(
            reports,
            Update::Started {
                index,
                character: tracker.character().map(str::to_owned),
                since: at,
            },
        )?;
    }

    // A hold does not move where the clock counts from, so it is the one change that Started
    // cannot show. The window is told about it directly, once, instead of working it out ten
    // times a second.
    if matches!(input, Input::PauseRequested)
        && let Some(elapsed) = tracker.elapsed(at)
    {
        match tracker.state() {
            State::Paused { .. } => report(reports, Update::Held(elapsed))?,
            State::Running { .. } => report(reports, Update::Resumed(at - elapsed))?,
            State::NoProcess | State::Stopped => {}
        }
    }

    Ok(())
}

/// Sleeps until an instant that is known to be there.
async fn wait_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        sleep_until(Deadline::from_std(deadline)).await;
    }
}

/// Lists the files sitting in a directory, so the classifier knows what they looked like first.
fn existing_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        tracing::warn!(
            directory = %directory.display(),
            "could not read the save directory, so the first save may be misread"
        );
        return Vec::new();
    };

    entries.flatten().map(|entry| entry.path()).collect()
}
