//! Gathers the writes that belong to one action.
//!
//! One thing the player does can produce several writes. Judging them one at a time says
//! nothing -- which file moved *with* which is the real signal. So writes are collected until
//! they stop, then judged together.

use std::ffi::OsStr;
use std::path::Path;

/// The kind of file a path points at, as far as the classifier cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FileKind {
    /// A character's own save, naming the character.
    Character(String),

    /// A character's controls, written when that character leaves a game, naming the character.
    Controls(String),

    /// Something nothing here has a use for.
    Other,
}

impl FileKind {
    /// Classifies a path by its extension, naming the character a save or controls file belongs
    /// to.
    ///
    /// Save files and controls files are both named after their character, which is what lets
    /// the two be matched up.
    pub(super) fn of(path: &Path) -> Self {
        let extension = path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();

        let build: fn(String) -> Self = match extension.as_str() {
            "d2s" => Self::Character,
            "ctl" | "ctlo" => Self::Controls,
            _ => return Self::Other,
        };

        match path.file_stem() {
            Some(stem) => build(stem.to_string_lossy().into_owned()),
            None => Self::Other,
        }
    }
}

/// What was written together, and what changed while it was.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Burst {
    /// Whose save was written, if one was.
    pub(super) character: Option<String>,

    /// That save's contents actually changed, rather than it merely being rewritten.
    pub(super) character_changed: bool,

    /// Whose controls file was written, if one was.
    pub(super) controls_for: Option<String>,
}

impl Burst {
    /// Adds one written path to the burst.
    ///
    /// `changed` means nothing for a file that is not a character's own save.
    pub(super) fn add(&mut self, kind: FileKind, changed: bool) {
        match kind {
            FileKind::Character(character) => {
                self.character = Some(character);
                self.character_changed |= changed;
            }
            FileKind::Controls(character) => self.controls_for = Some(character),
            FileKind::Other => {}
        }
    }

    /// Whether this burst says a character left a game.
    ///
    /// The controls file has to belong to the same character whose save moved. Files that are
    /// not tied to a character get written during ordinary play too: changing an audio setting
    /// rewrites the settings file, changing a keybind writes the keybind profile. Counting those
    /// would wrongly report a game being left, any time one of them happened to land in the same
    /// burst as an autosave.
    ///
    /// This is checked at the end, not as files arrive, so the order they arrive in does not
    /// matter.
    pub(super) fn is_leaving(&self) -> bool {
        self.character.is_some() && self.character == self.controls_for
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn kind_of(name: &str) -> FileKind {
        FileKind::of(&PathBuf::from(name))
    }

    #[test]
    fn recognises_the_files_that_carry_signal() {
        assert_eq!(kind_of("Kate.d2s"), FileKind::Character("Kate".to_owned()));
        assert_eq!(kind_of("Kate.ctl"), FileKind::Controls("Kate".to_owned()));
        assert_eq!(kind_of("Kate.ctlo"), FileKind::Controls("Kate".to_owned()));
    }

    /// Windows does not care about case in filenames, so case is ignored here too.
    #[test]
    fn ignores_case() {
        assert_eq!(kind_of("KATE.D2S"), FileKind::Character("KATE".to_owned()));
        assert_eq!(kind_of("KATE.CTL"), FileKind::Controls("KATE".to_owned()));
    }

    /// These are all written during ordinary play. Treating any of them as a boundary would end
    /// a run that had not really ended, any time the write landed near an autosave.
    #[test]
    fn ignores_the_files_that_change_during_play() {
        assert_eq!(kind_of("Settings.json"), FileKind::Other);
        assert_eq!(kind_of("Custom.key"), FileKind::Other);
        assert_eq!(kind_of("Kate.key"), FileKind::Other);
        assert_eq!(kind_of("lootfilter.json"), FileKind::Other);
        assert_eq!(kind_of("WiseMammoth.fltr"), FileKind::Other);
    }

    /// A map file records going deeper into an area, not entering a game. So it says nothing
    /// about runs.
    #[test]
    fn ignores_maps() {
        assert_eq!(kind_of("Kate.ma0"), FileKind::Other);
        assert_eq!(kind_of("Kate.map"), FileKind::Other);
    }

    /// A save written with no real change must stay distinguishable from one that did change.
    #[test]
    fn separates_a_write_from_a_change() {
        let mut burst = Burst::default();
        burst.add(FileKind::Character("Kate".to_owned()), false);

        assert_eq!(burst.character.as_deref(), Some("Kate"));
        assert!(!burst.character_changed);
    }

    #[test]
    fn a_changed_write_is_recorded_as_a_change() {
        let mut burst = Burst::default();
        burst.add(FileKind::Character("Kate".to_owned()), true);

        assert!(burst.character_changed);
    }

    #[test]
    fn a_save_and_its_own_controls_mean_leaving() {
        let mut burst = Burst::default();
        burst.add(FileKind::Character("Kate".to_owned()), false);
        burst.add(FileKind::Controls("Kate".to_owned()), false);

        assert!(burst.is_leaving());
    }

    /// The files can arrive in either order.
    #[test]
    fn the_order_the_files_arrive_in_does_not_matter() {
        let mut burst = Burst::default();
        burst.add(FileKind::Controls("Kate".to_owned()), false);
        burst.add(FileKind::Character("Kate".to_owned()), false);

        assert!(burst.is_leaving());
    }

    /// Someone else's controls file says nothing about this character's game.
    #[test]
    fn controls_for_another_character_do_not_mean_leaving() {
        let mut burst = Burst::default();
        burst.add(FileKind::Character("Kate".to_owned()), false);
        burst.add(FileKind::Controls("Daphne".to_owned()), false);

        assert!(!burst.is_leaving());
    }

    #[test]
    fn controls_with_no_save_do_not_mean_leaving() {
        let mut burst = Burst::default();
        burst.add(FileKind::Controls("Kate".to_owned()), false);

        assert!(!burst.is_leaving());
    }
}
