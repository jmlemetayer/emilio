//! Wiring the classifier and the player to the tracker.
//!
//! Everything that decides anything is elsewhere and takes its times as arguments. This owns the
//! clock, drives the classifier's burst window, and passes what comes out to the tracker, along
//! with whatever the player asked for by hand.
//!
//! [`follow`] runs for as long as the application does, and the watchers underneath it do not. A
//! change of settings replaces them and leaves the [`Tracker`] where it is, because the runs
//! counted so far and the number the next one will take belong to the session rather than to the
//! directory being watched. Rebuilding the tracker to change a hotkey would restart the count at
//! one and throw away whatever run was under way.
//!
//! That is why the settings arrive as a [`Command`] rather than as an argument: there is nothing to
//! follow until the window says what to follow, and it may say so again later.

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
    /// A registered key never reaches the window: Windows delivers it to whoever registered it
    /// instead. So a player being asked to press the key they want cannot be heard pressing one
    /// Emilio already holds, which includes the one they are replacing.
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
    /// Not the same as entering a game. A run is timed from the end of the previous one, so this
    /// arrives while the player is still in the menu deciding what to do next.
    ///
    /// The instant is the whole of what a clock on screen needs: it counts forward on its own from
    /// there, rather than being told the count ten times a second.
    Started {
        /// Which run of the session it is.
        index: u32,

        /// Who it is for, when anything has said.
        character: Option<String>,

        /// The instant to count from.
        since: Instant,
    },

    /// The run's clock resumed after a hold, counting from this instant as if it had started here.
    ///
    /// Not a new run: the index and character are unchanged. Whatever had already elapsed before
    /// the hold is folded into where this instant sits, so counting forward from it picks up
    /// exactly where the hold began.
    Resumed(Instant),

    /// The run's clock is held, frozen at how long it had gone before the hold.
    Held(Duration),

    /// The game saved during a run.
    ///
    /// Forwarded for its own sake, for item tracking later. Only while a run is in progress: a save
    /// with nothing to attribute it to is not worth passing on.
    Saved {
        /// Who saved.
        character: String,

        /// How much the save grew or shrank, in bytes.
        size_delta: i64,
    },
}

/// Everything that has to be replaced together when the settings change.
///
/// The three watchers are held only to keep them alive; dropping this stops them, which is how a
/// hotkey gives its keys back before the same keys are bound again.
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
    /// Listening is turned off first so that the channel closing behind the watcher is read as
    /// what it is, rather than as the hotkeys having failed.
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
/// Sending is best-effort: a window that falls behind misses updates rather than holding the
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
            // Nothing is being watched yet, or the last thing failed to start. Only the window can
            // change that.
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
            // Prefer draining events: a write arriving now belongs to the burst being gathered,
            // and judging that burst early would split one action into two.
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

            // The old watchers go before the new ones arrive, so that a key being bound to what it
            // was already bound to is not refused by its own previous registration.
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
/// A window that is not keeping up misses the update rather than holding the tracker up, which is
/// the right way round: the clock ticks ten times a second and none of those ticks is worth waiting
/// on.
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

    // Taken before the tracker sees it: a save arriving as a run ends belongs to the run that is
    // ending, not the one about to start.
    let in_run = tracker.state().in_run();
    let saved = match &input {
        Input::Game(GameEvent::Saved {
            character,
            size_delta,
        }) if in_run => Some(Update::Saved {
            character: character.clone(),
            size_delta: *size_delta,
        }),
        _ => None,
    };

    let runs_before = tracker.runs().len();
    let clock_before = tracker.started();

    let moved = tracker.observe(&input, at);

    if let Some(saved) = saved {
        report(reports, saved)?;
    }

    // Reported in the order they happen: one run ends, the player is somewhere else, and the clock
    // of the next one is already going.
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

    // A hold does not move the clock's origin, so it is the one transition Started cannot see: the
    // window is told directly, once, rather than being left to work it out ten times a second.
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
