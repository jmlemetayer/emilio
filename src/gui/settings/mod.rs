//! What the player can change, and capturing a hotkey by pressing it rather than typing it.

use std::path::PathBuf;

use iced::keyboard::{self, key};
use iced::widget::{button, column, row, space, text, text_input};
use iced::{Center, Element, Fill};

use crate::hotkeys::{self, Intent};

use super::{Emilio, Message};

mod draft;

pub use draft::Draft;

/// The keys that are only ever half of a combination.
const MODIFIERS: [key::Code; 8] = [
    key::Code::ControlLeft,
    key::Code::ControlRight,
    key::Code::ShiftLeft,
    key::Code::ShiftRight,
    key::Code::AltLeft,
    key::Code::AltRight,
    key::Code::SuperLeft,
    key::Code::SuperRight,
];

/// What came of listening for a key.
pub enum Heard {
    /// A modifier, which is half of a combination rather than one.
    Modifier,

    /// A binding, written the way the settings file writes them.
    Binding(String),

    /// A key that cannot be bound, and why.
    Impossible(String),

    /// Escape, which means leave the binding alone.
    Cancelled,
}

/// Reads a key press as a binding.
///
/// The names line up: what iced calls a physical key, and what a hotkey is parsed from, are
/// both the same W3C names. So `KeyQ` means `KeyQ` in both, and the text goes to the same
/// reader the settings file uses. Anything that reader refuses is refused here too, in the same
/// words.
pub fn pressed(physical: key::Physical, modifiers: keyboard::Modifiers) -> Heard {
    let key::Physical::Code(code) = physical else {
        return Heard::Impossible("that key has no name this can write down".to_owned());
    };

    if code == key::Code::Escape {
        return Heard::Cancelled;
    }

    if MODIFIERS.contains(&code) {
        return Heard::Modifier;
    }

    let mut written = String::new();

    for (held, name) in [
        (modifiers.control(), "ctrl"),
        (modifiers.alt(), "alt"),
        (modifiers.shift(), "shift"),
        (modifiers.logo(), "super"),
    ] {
        if held {
            written.push_str(name);
            written.push('+');
        }
    }

    written.push_str(&format!("{code:?}"));

    match hotkeys::read(&written) {
        Ok(_) => Heard::Binding(written),
        Err(why) => Heard::Impossible(why),
    }
}

/// Asks the operating system for a directory, opening wherever the field already points.
///
/// A path that is not there is no use as a starting point, so `rfd` falls back to somewhere
/// sensible instead of opening on nothing.
pub async fn browse(from: PathBuf) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Where Diablo II: Resurrected keeps its saves")
        .set_directory(from)
        .pick_folder()
        .await
        .map(|picked| picked.path().to_owned())
}

/// What the player can change, and a button that changes it.
pub fn view(emilio: &Emilio) -> Element<'_, Message> {
    let field =
        |label: &'static str, note: &'static str, value: &str, on_type: fn(String) -> Message| {
            column![
                text(label).size(12),
                row![
                    text_input("", value).on_input(on_type).width(420),
                    button(text("Browse")).on_press(Message::Browse),
                ]
                .spacing(8)
                .align_y(Center),
                text(note).size(11),
            ]
            .spacing(4)
        };

    let binding = |label: &'static str, which: Intent| {
        let waiting = emilio.listening == Some(which);

        // No handler while waiting. This leaves the field unable to take the keypress -- that
        // keypress is meant for the binding, not for the text.
        let mut typed = text_input("", emilio.draft.typed(which)).width(150);

        if !waiting {
            typed = typed.on_input(move |text| Message::BindingTyped(which, text));
        }

        column![
            text(label).size(12),
            row![
                typed,
                button(text(if waiting { "Press a key" } else { "Set" }))
                    .on_press_maybe((!waiting).then_some(Message::Listen(which))),
            ]
            .spacing(8)
            .align_y(Center),
        ]
        .spacing(4)
    };

    // Nothing to apply until something has been typed. A button that does nothing is worse
    // than a button that is simply unavailable.
    let pending = emilio.draft != Draft::of(&emilio.settings);

    let mut screen = column![
        text("Settings").size(22),
        text("Nothing here takes effect until Apply is pressed.").size(13),
        field(
            "SAVE DIRECTORY",
            "Where the game keeps its saves. Detected on a first start.",
            &emilio.draft.saves,
            Message::SavesTyped,
        ),
        column![
            text("HOTKEYS").size(12),
            row![
                binding("Start or restart a run", Intent::Start),
                binding("Stop counting", Intent::Stop),
                binding("Hold the clock", Intent::Pause),
            ]
            .spacing(16),
            text("Modifiers first, then one key: alt+Q, ctrl+shift+F1.").size(11),
        ]
        .spacing(8),
    ]
    .spacing(20)
    .padding(24)
    .width(Fill)
    .height(Fill);

    if let Some(trouble) = &emilio.trouble {
        screen = screen.push(text(trouble.clone()).size(13));
    }

    screen = screen.push(space::vertical());
    screen = screen.push(button(text("Apply")).on_press_maybe(pending.then_some(Message::Apply)));

    screen.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a key press is written down as. This has to match what the settings file would
    /// write. Both iced and global-hotkey use the W3C names, and this test is what would
    /// notice if either one stopped.
    #[test]
    fn a_press_is_written_the_way_a_binding_is_written() {
        let heard = pressed(
            key::Physical::Code(key::Code::KeyQ),
            keyboard::Modifiers::ALT,
        );

        assert!(matches!(heard, Heard::Binding(text) if text == "alt+KeyQ"));
    }

    /// Modifiers are written in the order the reader expects them, however they were held.
    #[test]
    fn several_modifiers_are_written_in_one_order() {
        let heard = pressed(
            key::Physical::Code(key::Code::F9),
            keyboard::Modifiers::SHIFT | keyboard::Modifiers::CTRL,
        );

        assert!(matches!(heard, Heard::Binding(text) if text == "ctrl+shift+F9"));
    }

    /// Holding a modifier is somebody reaching for a key, not the key they reached for.
    #[test]
    fn a_modifier_on_its_own_is_not_a_binding() {
        let heard = pressed(
            key::Physical::Code(key::Code::ControlLeft),
            keyboard::Modifiers::CTRL,
        );

        assert!(matches!(heard, Heard::Modifier));
    }

    /// Escape is the way out of listening, so it can never become a binding.
    #[test]
    fn escape_leaves_the_binding_alone() {
        let heard = pressed(
            key::Physical::Code(key::Code::Escape),
            keyboard::Modifiers::empty(),
        );

        assert!(matches!(heard, Heard::Cancelled));
    }

    /// A key with no name cannot be written into the settings file, so it cannot be bound.
    #[test]
    fn a_nameless_key_is_refused() {
        let heard = pressed(
            key::Physical::Unidentified(key::NativeCode::Windows(0)),
            keyboard::Modifiers::empty(),
        );

        assert!(matches!(heard, Heard::Impossible(_)));
    }
}
