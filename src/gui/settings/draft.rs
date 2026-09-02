//! The settings as they are being typed, before Apply has agreed they make sense.

use std::path::PathBuf;

use crate::hotkeys::{self, Bindings, Intent};
use crate::settings::Settings;

/// The settings as they are being typed, before anything has agreed they make sense.
///
/// This is text, not [`Settings`], because half of a key combination is not a binding, and a
/// directory being typed is not yet a real directory. Nothing here reaches the rest of the
/// application until [`Draft::settle`] accepts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// Where the saves are said to be.
    pub saves: String,

    /// What was typed for each binding, in the order the screen shows them.
    bindings: [(Intent, String); 3],
}

impl Draft {
    /// The settings as they currently stand, ready to be edited.
    pub fn of(settings: &Settings) -> Self {
        Self {
            saves: settings.saves.display().to_string(),
            bindings: [
                (Intent::Start, settings.hotkeys.start.to_string()),
                (Intent::Stop, settings.hotkeys.stop.to_string()),
                (Intent::Pause, settings.hotkeys.pause.to_string()),
            ],
        }
    }

    /// What was typed for one binding.
    pub fn typed(&self, which: Intent) -> &str {
        self.bindings
            .iter()
            .find(|(intent, _)| *intent == which)
            .map_or("", |(_, text)| text.as_str())
    }

    /// Replaces what was typed for one binding.
    pub fn retype(&mut self, which: Intent, text: String) {
        if let Some(slot) = self
            .bindings
            .iter_mut()
            .find(|(intent, _)| *intent == which)
        {
            slot.1 = text;
        }
    }

    /// Turns what was typed into settings, or says what is wrong with the typing.
    ///
    /// Whether the directory really exists is a question for somebody else. This only reads
    /// what was written, and reading it does not need the disk to agree.
    pub fn settle(&self) -> Result<Settings, String> {
        Ok(Settings {
            saves: PathBuf::from(self.saves.trim()),
            hotkeys: Bindings {
                start: hotkeys::read(self.typed(Intent::Start).trim())?,
                stop: hotkeys::read(self.typed(Intent::Stop).trim())?,
                pause: hotkeys::read(self.typed(Intent::Pause).trim())?,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings the screen was opened on, without asking the machine anything.
    fn settled() -> Settings {
        Settings {
            saves: PathBuf::from(r"C:\saves"),
            hotkeys: Bindings::default(),
        }
    }

    /// What the screen starts from has to match what is already in force. Otherwise, just
    /// opening the screen and pressing Apply would change something.
    #[test]
    fn a_draft_starts_as_the_settings_it_was_taken_from() {
        let settings = settled();

        assert_eq!(Draft::of(&settings).settle(), Ok(settings));
    }

    /// The player retypes one binding and the other two are left alone.
    #[test]
    fn retyping_one_binding_leaves_the_others() {
        let mut draft = Draft::of(&settled());

        draft.retype(Intent::Stop, "ctrl+shift+F9".to_owned());

        let settled = draft.settle().expect("should settle");

        assert_eq!(settled.hotkeys.start, Bindings::default().start);
        assert_eq!(settled.hotkeys.pause, Bindings::default().pause);
        assert_eq!(
            settled.hotkeys.stop,
            hotkeys::read("ctrl+shift+F9").expect("should read")
        );
    }

    /// A key nobody can press must not become a binding. The error message has to name what
    /// was typed, not just which field it was typed into.
    #[test]
    fn a_draft_with_an_impossible_binding_will_not_settle() {
        let mut draft = Draft::of(&settled());

        draft.retype(Intent::Start, "contro+alt+KeyQ".to_owned());

        let refused = draft.settle().expect_err("should refuse");

        assert!(refused.contains("contro+alt+KeyQ"), "{refused}");
    }

    /// Typing can leave spaces behind. A path or a binding with extra spaces around it is still
    /// the same one.
    #[test]
    fn a_draft_ignores_the_spaces_around_what_was_typed() {
        let mut draft = Draft::of(&settled());

        draft.saves = format!("  {}  ", draft.saves);
        draft.retype(Intent::Pause, "  control+Space  ".to_owned());

        assert_eq!(draft.settle(), Ok(settled()));
    }
}
