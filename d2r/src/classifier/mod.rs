//! Works out what the game did when it wrote to disk.
//!
//! The sensors report two things: files that moved, and the game process starting or stopping.
//! This module turns those into what happened: the game appeared, a save happened during play, a
//! character left a game, the game went away. It stops there. Whether leaving a game ends a *run*
//! is a question for whatever is counting runs, not for this module.
//!
//! **Only report what is certain.** A signal that is usually right is worse than no signal at all,
//! because everything downstream learns to trust it. Game entry is the one signal left out on
//! purpose: tried against real play and found unreliable both ways -- a map write can mean going
//! deeper into an area instead of entering a game, and the click that starts a game is missing
//! from whole sessions.
//!
//! Nothing here owns a clock or opens a file. Times come in as arguments, and file contents come
//! in through [`Fingerprints`]. This lets every rule be tested with a made-up sequence of events,
//! with no real game and no real filesystem. [`stream`] is the part that supplies the real ones.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::sensing::OsEvent;

mod burst;
pub mod fingerprint;
pub mod stream;

#[cfg(test)]
mod tests;

use burst::{Burst, FileKind};
pub use fingerprint::{FileFingerprints, Fingerprint, Fingerprints};

/// How long the writes from one action can be spread out over time.
///
/// Long enough to catch a save that touches several files. Short enough that two separate actions
/// never merge into one.
pub const BURST_WINDOW: Duration = Duration::from_millis(300);

/// What the game did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameEvent {
    /// The game appeared. This also fires for a game that was already running when watching
    /// started.
    Started,

    /// A character left a game, either back to the menu or by quitting.
    ///
    /// This is the one signal that can be trusted. A character's own controls file gets written
    /// when that character leaves, and it has never been seen written at any other time.
    Left {
        /// Who left.
        character: String,
    },

    /// A save happened during play.
    Saved {
        /// Who saved.
        character: String,
    },

    /// The game went away, either by quitting or by crashing.
    ///
    /// The two are not told apart. Doing that needs save-timing checks that nothing uses yet,
    /// and a wrong guess would be worse than no answer at all.
    Quit,
}

/// Turns raw observations into [`GameEvent`]s.
///
/// Feed it every [`OsEvent`] through [`observe`](Self::observe), then call
/// [`flush`](Self::flush) once [`deadline`](Self::deadline) has passed.
#[derive(Debug, Default)]
pub struct Classifier {
    /// The writes gathered so far, and when the most recent one arrived.
    ///
    /// The window is measured from the *last* write, not the first. This way, a slow save
    /// spread over half a second is still gathered as one thing.
    pending: Option<(Instant, Burst)>,

    /// The last known contents of each save file, by filename.
    known: HashMap<OsString, Fingerprint>,
}

impl Classifier {
    /// A classifier that knows nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records what the save files look like before anything has happened.
    ///
    /// Without this, the first real save cannot be told apart from a rewrite: there is nothing
    /// yet to compare it against. Paths that are not save files are skipped, so a caller can
    /// pass in a whole directory listing.
    pub fn prime<I>(&mut self, paths: I, fingerprints: &mut impl Fingerprints)
    where
        I: IntoIterator<Item = PathBuf>,
    {
        for path in paths {
            if matches!(FileKind::of(&path), FileKind::Character(_)) {
                self.remember(&path, fingerprints);
            }
        }
    }

    /// When to judge the burst being gathered, if there is one.
    ///
    /// The caller must wake up at this time and call [`flush`](Self::flush). Nothing happens on
    /// its own -- this type has no timer of its own.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|(last_write, _)| *last_write + BURST_WINDOW)
    }

    /// Takes in one observation, at the time it was observed.
    ///
    /// A file write is only gathered, not answered right away -- the answer comes later, from
    /// [`flush`](Self::flush). The game starting or stopping is answered right away, because
    /// nothing more is coming for it.
    pub fn observe(
        &mut self,
        event: &OsEvent,
        at: Instant,
        fingerprints: &mut impl Fingerprints,
    ) -> Option<GameEvent> {
        match event {
            OsEvent::FileCreated(path) | OsEvent::FileModified(path) => {
                self.gather(path, at, fingerprints);
                None
            }

            // A deleted save says nothing about play. But keeping its fingerprint could make a
            // later file with the same name wrongly look unchanged.
            OsEvent::FileRemoved(path) => {
                self.forget(path);
                None
            }

            OsEvent::ProcessStarted(_) => Some(GameEvent::Started),

            OsEvent::ProcessStopped(_) => {
                // Whatever was being gathered belongs to a game that is gone now.
                self.pending = None;
                Some(GameEvent::Quit)
            }
        }
    }

    /// Judges the gathered writes, if their window has closed.
    ///
    /// Safe to call at any time. It reports nothing unless a burst's deadline has passed.
    pub fn flush(&mut self, now: Instant) -> Option<GameEvent> {
        if self.deadline().is_some_and(|deadline| now < deadline) {
            return None;
        }

        let (_, burst) = self.pending.take()?;
        let event = judge(&burst);

        tracing::debug!(
            character = ?burst.character,
            changed = burst.character_changed,
            controls_for = ?burst.controls_for,
            ?event,
            "judged a burst"
        );

        event
    }

    /// Adds one written path to the burst being gathered.
    fn gather(&mut self, path: &Path, at: Instant, fingerprints: &mut impl Fingerprints) {
        let kind = FileKind::of(path);

        // A controls file has nothing worth reading inside it. Only who it belongs to matters.
        let changed = match &kind {
            FileKind::Character(_) => self.changed(path, fingerprints),
            FileKind::Controls(_) | FileKind::Other => false,
        };

        let (last_write, burst) = self.pending.get_or_insert_with(|| (at, Burst::default()));

        *last_write = at;
        burst.add(kind, changed);
    }

    /// Fingerprints a save and reports whether its contents changed at all.
    fn changed(&mut self, path: &Path, fingerprints: &mut impl Fingerprints) -> bool {
        let Some(name) = path.file_name().map(ToOwned::to_owned) else {
            return false;
        };

        let Some(current) = fingerprints.fingerprint(path) else {
            // The save changed, but it could not be read to see how. That cannot be told apart
            // from it not changing at all, so whatever really happened is lost.
            tracing::warn!(
                path = %path.display(),
                "a save changed but could not be read, so it will be ignored"
            );

            return false;
        };

        // A file never seen before counts as changed. It could be a new character, or one that
        // failed to be read while priming. Calling it "unchanged" would hide a real save, and
        // that mistake is worse than the alternative.
        match self.known.insert(name, current) {
            Some(previous) if previous == current => {
                tracing::trace!(path = %path.display(), "rewritten with identical contents");
                false
            }
            Some(_) => {
                tracing::trace!(path = %path.display(), "contents changed");
                true
            }
            None => {
                tracing::debug!(path = %path.display(), "never seen before, so counted as changed");
                true
            }
        }
    }

    /// Fingerprints a save and remembers it, without judging anything.
    fn remember(&mut self, path: &Path, fingerprints: &mut impl Fingerprints) {
        if let (Some(name), Some(fingerprint)) = (path.file_name(), fingerprints.fingerprint(path))
        {
            self.known.insert(name.to_owned(), fingerprint);
        }
    }

    /// Drops what was known about a file that no longer exists.
    fn forget(&mut self, path: &Path) {
        if let Some(name) = path.file_name() {
            self.known.remove(name);
        }
    }
}

/// The rules, applied to a finished burst.
///
/// A real save always changes the file contents, because its header carries a checksum and a
/// timestamp. So a byte-identical rewrite is never a save, no matter what else was written with
/// it. This is also true when nothing about the character itself changed: a save that only moved
/// something in the shared stash still changes the character file's header. That is why watching
/// the character file alone is enough to catch every save.
fn judge(burst: &Burst) -> Option<GameEvent> {
    if !burst.character_changed {
        return None;
    }

    // The contents cannot change without a save happening, so a name is set by now.
    let character = burst.character.clone()?;

    if burst.is_leaving() {
        return Some(GameEvent::Left { character });
    }

    Some(GameEvent::Saved { character })
}
