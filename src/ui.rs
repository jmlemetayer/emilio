//! The window.
//!
//! Emilio is a thing you glance at while playing something else, so the window answers one
//! question without being read: whether a run is being counted, and how long it has been going.
//! That lives in the bar across the top, which never changes with the screen underneath it.
//!
//! Nothing here decides anything. The tracker says what is happening and this shows it, which is
//! why there is no clock arithmetic in this module: a run's elapsed time arrives already worked
//! out, holds subtracted, and is only ever displayed.
//!
//! The tracking runs beside the window rather than inside it, and is spoken to rather than rebuilt:
//! it hands over a [`Command`] channel when it starts, and Apply sends the new settings down that.
//! The window therefore holds no watcher and no tracker, and a change of settings costs neither the
//! runs already counted nor the one under way.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, Datelike, Local};
#[cfg(test)]
use chrono::{Duration as ChronoDuration, TimeZone};
use iced::keyboard::{self, key};
use iced::widget::{
    button, column, container, row, rule, scrollable, space, svg, text, text_input, tooltip,
};
use iced::window::{self, icon};
use iced::{Center, Color, Element, Fill, Subscription, Task, border};
use tokio::sync::mpsc::UnboundedSender;

use crate::errors::Result;
use crate::hotkeys::{self, Bindings, Intent};
use crate::run::stream::{Command, Report};
use crate::run::{Run, State, Update, stream};
use crate::settings::Settings;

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

/// How wide the status dot is.
const DOT: f32 = 10.0;

/// How tall the logo in the bar is.
const LOGO: f32 = 86.0;

/// The logo, shipped inside the binary so that an installed Emilio cannot lose it.
///
/// Drawn from the shapes rather than from pixels, so [`LOGO`] can be any size on any display
/// without a second copy of the picture existing to suit it.
///
/// Built once. The handle is cheap to clone and hashes its own contents, but the contents are
/// thirteen kilobytes and the view runs ten times a second while a run is under way.
static BADGE: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(include_bytes!("../assets/images/emilio.svg").as_slice())
});

/// The same logo again, as the pixels Windows wants for a window's icon.
const BADGE_BYTES: &[u8] = include_bytes!("../assets/images/emilio.ico");

/// The largest icon worth handing to a title bar.
const BADGE_SIZE: u32 = 64;

/// How long ago still counts as a distance rather than as a time of day.
const RECENT: Duration = Duration::from_secs(60 * 60);

/// How often the Runs table is drawn again so that its ages keep up.
///
/// A second, because the youngest ages are counted in seconds and a row that says one thing while
/// the clock says another is worse than one that is a second behind.
const AGEING: Duration = Duration::from_secs(1);

/// How many updates a subscriber may fall behind before it starts missing them.
const UPDATE_BACKLOG: usize = 64;

/// Which screen is in the content pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// What is happening right now.
    Dashboard,

    /// Every run counted this session.
    Runs,

    /// What the player can change.
    Settings,
}

/// The settings as they are being typed, before anything has agreed they make sense.
///
/// Text rather than [`Settings`], because half of a key combination is not a binding and a
/// directory being typed is not yet a directory. Nothing here reaches the rest of the application
/// until [`Draft::settle`] accepts it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Draft {
    /// Where the saves are said to be.
    saves: String,

    /// What was typed for each binding, in the order the screen shows them.
    bindings: [(Intent, String); 3],
}

impl Draft {
    /// The settings as they currently stand, ready to be edited.
    fn of(settings: &Settings) -> Self {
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
    fn typed(&self, which: Intent) -> &str {
        self.bindings
            .iter()
            .find(|(intent, _)| *intent == which)
            .map_or("", |(_, text)| text.as_str())
    }

    /// Replaces what was typed for one binding.
    fn retype(&mut self, which: Intent, text: String) {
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
    /// Whether the directory is really there is somebody else's question: this only reads what was
    /// written, and reading it does not require the disk to agree.
    fn settle(&self) -> std::result::Result<Settings, String> {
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

/// Everything the window knows.
pub struct Emilio {
    /// Where the saves are and which keys do what.
    settings: Settings,

    /// The file the settings came from, and where Apply puts them back.
    configured: PathBuf,

    /// The settings as they are being typed on the settings screen.
    draft: Draft,

    /// Why the last Apply was refused, if it was.
    trouble: Option<String>,

    /// Which binding is waiting to hear the key it should be, if any.
    listening: Option<Intent>,

    /// Which screen is showing.
    screen: Screen,

    /// Where the player is, as far as the tracker can tell.
    state: State,

    /// How long the run in progress has been going, as the tracker last reported it.
    elapsed: Duration,

    /// Every run counted since the application started.
    runs: Vec<Run>,

    /// Where to send a command, once the tracking has said where that is.
    orders: Option<UnboundedSender<Command>>,
}

/// Something happened, either to the game or to the window.
#[derive(Debug, Clone)]
pub enum Message {
    /// The player asked for a different screen.
    Show(Screen),

    /// The tracking said something.
    Sensed(Report),

    /// The save directory is being typed.
    SavesTyped(String),

    /// The player asked to set a binding by pressing it rather than by spelling it.
    Listen(Intent),

    /// Something happened at the keyboard while a binding was listening for it.
    Keyed(keyboard::Event),

    /// The player asked to go looking for the save directory instead of typing it.
    Browse,

    /// They picked one, or closed the dialog without picking.
    Browsed(Option<PathBuf>),

    /// One of the bindings is being typed.
    BindingTyped(Intent, String),

    /// The player asked for what they typed to take effect.
    Apply,

    /// Time has passed, which is enough to change what the Runs table should say.
    Aged,
}

/// Opens the window and does not return until it closes.
pub fn run(settings: Settings, configured: PathBuf) -> Result<()> {
    iced::application(
        move || Emilio::new(settings.clone(), configured.clone()),
        update,
        view,
    )
    .subscription(subscription)
    .window(window::Settings {
        icon: badge(),
        ..window::Settings::default()
    })
    .title("Emilio")
    .run()?;

    Ok(())
}

/// The icon Windows puts in the title bar and on the taskbar button.
///
/// The same file the executable carries, read again here because a window is given its icon
/// rather than inheriting the one belonging to the program behind it.
///
/// A missing or unreadable icon is not worth refusing to start over, so it is a warning and the
/// window opens with whatever Windows uses for an application that did not say.
fn badge() -> Option<icon::Icon> {
    let icons = match ico::IconDir::read(Cursor::new(BADGE_BYTES)) {
        Ok(icons) => icons,
        Err(error) => {
            tracing::warn!(%error, "the icon could not be read, so the window will go without one");
            return None;
        }
    };

    // The largest that is not the 256, which is meant for a page of thumbnails rather than for a
    // title bar, and which Windows would only shrink again.
    let entry = icons
        .entries()
        .iter()
        .filter(|entry| entry.width() <= BADGE_SIZE)
        .max_by_key(|entry| entry.width())?;

    let image = entry.decode().ok()?;

    icon::from_rgba(image.rgba_data().to_vec(), image.width(), image.height()).ok()
}

impl Emilio {
    /// A window that has not heard anything yet.
    fn new(settings: Settings, configured: PathBuf) -> Self {
        Self {
            draft: Draft::of(&settings),
            settings,
            configured,
            trouble: None,
            listening: None,
            screen: Screen::Dashboard,
            state: State::default(),
            elapsed: Duration::ZERO,
            runs: Vec::new(),
            orders: None,
        }
    }

    /// Who is playing, if anything has said.
    fn character(&self) -> Option<&str> {
        self.state.character()
    }

    /// Tells the tracking something, when it has said where to tell it.
    fn order(&self, command: Command) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(command);
        }
    }

    /// Stops waiting for a key and gives the bindings in force back to the tracking.
    ///
    /// The bindings in force rather than the drafted ones: nothing typed on this screen is real
    /// until Apply, and that includes the key just pressed.
    fn stop_listening(&mut self) {
        self.listening = None;
        self.order(Command::Bind(self.settings.hotkeys));
    }
}

/// What came of listening for a key.
enum Heard {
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
/// The names line up: what iced calls a physical key and what a hotkey is parsed from are both the
/// W3C names, so `KeyQ` is `KeyQ` in both and the text goes to the same reader the settings file
/// uses. Anything that reader refuses is refused here, in the same words.
fn pressed(physical: key::Physical, modifiers: keyboard::Modifiers) -> Heard {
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

/// Takes one thing that happened and moves the window on.
fn update(emilio: &mut Emilio, message: Message) -> Task<Message> {
    match message {
        Message::Show(screen) => emilio.screen = screen,

        // The tracking has nothing to watch until it is told what, and this is the only chance to
        // tell it: nothing else knows where to send a command.
        Message::Sensed(Report::Ready(orders)) => {
            let _ = orders.send(Command::Follow(emilio.settings.clone()));
            emilio.orders = Some(orders);
        }

        Message::Sensed(Report::Saw(Update::Moved(state))) => {
            // A clock that is not running has nothing to show, and leaving the last run's time on
            // screen would read as if it were still going.
            if !state.in_run() {
                emilio.elapsed = Duration::ZERO;
            }

            emilio.state = state;
        }

        Message::Sensed(Report::Saw(Update::Started { .. })) => emilio.elapsed = Duration::ZERO,
        Message::Sensed(Report::Saw(Update::Elapsed(elapsed))) => emilio.elapsed = elapsed,
        Message::Sensed(Report::Saw(Update::Finished(run))) => emilio.runs.push(run),

        // Nothing shows saves yet. They are what item tracking will be built on.
        Message::Sensed(Report::Saw(Update::Saved { .. })) => {}

        // Nothing to change. Arriving at all is the point: the view is drawn again, and the ages
        // in the Runs table are worked out afresh against a clock that has moved on.
        Message::Aged => {}

        Message::SavesTyped(saves) => emilio.draft.saves = saves,

        // The keys have to be given back before they can be heard: Windows sends a registered key
        // to whoever registered it, so Emilio's own bindings are deaf to themselves.
        Message::Listen(which) => {
            emilio.listening = Some(which);
            emilio.trouble = None;
            emilio.order(Command::Release);
        }

        Message::Keyed(keyboard::Event::KeyPressed {
            physical_key,
            modifiers,
            ..
        }) => {
            if let Some(which) = emilio.listening {
                match pressed(physical_key, modifiers) {
                    // A modifier on its own is somebody still reaching for the key.
                    Heard::Modifier => {}

                    Heard::Cancelled => emilio.stop_listening(),

                    Heard::Binding(text) => {
                        emilio.draft.retype(which, text);
                        emilio.stop_listening();
                    }

                    Heard::Impossible(why) => {
                        emilio.trouble = Some(why);
                        emilio.stop_listening();
                    }
                }
            }
        }

        // Releases and modifier changes say nothing about which key was wanted.
        Message::Keyed(_) => {}

        // Asked for rather than waited on, so that the clock in the bar keeps running while the
        // dialog is open.
        Message::Browse => {
            return Task::perform(browse(emilio.draft.saves.trim().into()), Message::Browsed);
        }

        Message::Browsed(Some(directory)) => {
            emilio.draft.saves = directory.display().to_string();
        }

        // Closing the dialog without choosing is an answer: leave the field alone.
        Message::Browsed(None) => {}
        Message::BindingTyped(which, text) => emilio.draft.retype(which, text),

        Message::Apply => match emilio.draft.settle() {
            // Said here rather than left to the watch, which fails where only a log can see it.
            Ok(settings) if !settings.saves.is_dir() => {
                emilio.trouble = Some(format!("{} is not a directory", settings.saves.display()));
            }

            Ok(settings) => match settings.write(&emilio.configured) {
                Ok(()) => {
                    // The tracking swaps its watchers for these and keeps everything else,
                    // including the runs counted so far and the number the next one will take.
                    if let Some(orders) = &emilio.orders {
                        let _ = orders.send(Command::Follow(settings.clone()));
                    }

                    emilio.settings = settings;
                    emilio.trouble = None;
                }
                Err(error) => emilio.trouble = Some(error.to_string()),
            },
            Err(why) => emilio.trouble = Some(why),
        },
    }

    Task::none()
}

/// Follows the game, for the whole life of the window.
///
/// Keyed on nothing, so iced never rebuilds it. Everything that has to change when the settings
/// change is changed by sending it a [`Command`], which leaves the tracker and its count of runs
/// where they are.
fn subscription(emilio: &Emilio) -> Subscription<Message> {
    let mut listening_to = vec![Subscription::run(sensing).map(Message::Sensed)];

    // Only while a binding is waiting to hear one, so that keys pressed at any other time belong
    // to whatever the player is really doing.
    if emilio.listening.is_some() {
        listening_to.push(keyboard::listen().map(Message::Keyed));
    }

    // The Runs table says how long ago, and how long ago goes stale on its own. Nothing else here
    // does: a clock that is running reports itself, and everything else waits to be told.
    if emilio.screen == Screen::Runs {
        listening_to.push(iced::time::every(AGEING).map(|_| Message::Aged));
    }

    Subscription::batch(listening_to)
}

/// Asks the operating system for a directory, opening wherever the field already points.
///
/// A path that is not there is no use as a starting point, and rfd falls back to somewhere sensible
/// rather than opening on nothing.
async fn browse(from: PathBuf) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Where Diablo II: Resurrected keeps its saves")
        .set_directory(from)
        .pick_folder()
        .await
        .map(|picked| picked.path().to_owned())
}

/// The tracking, wrapped in the stream iced wants.
fn sensing() -> impl futures::Stream<Item = Report> {
    iced::stream::channel(UPDATE_BACKLOG, async move |mut output| {
        stream::follow(&mut output).await;
    })
}

/// The whole window: a bar that never changes, and a screen that does.
fn view(emilio: &Emilio) -> Element<'_, Message> {
    let bar = row![
        svg(BADGE.clone()).width(LOGO).height(LOGO),
        column![text("EMILIO").size(20), text("D2R Best Buddy").size(12)],
        space::horizontal(),
        status(emilio),
        space::horizontal(),
        text(env!("CARGO_PKG_VERSION")).size(12),
    ]
    .align_y(Center)
    .padding(14)
    .spacing(12);

    let screen = match emilio.screen {
        Screen::Dashboard => dashboard(emilio),
        Screen::Runs => runs(emilio),
        Screen::Settings => settings(emilio),
    };

    column![
        bar,
        rule::horizontal(1),
        row![navigation(emilio), rule::vertical(1), screen].height(Fill),
    ]
    .into()
}

/// Where the player is, in a dot, a word and a clock.
fn status(emilio: &Emilio) -> Element<'_, Message> {
    let (colour, said) = match &emilio.state {
        State::NoProcess => (Color::from_rgb(0.4, 0.4, 0.4), "the game is not running"),
        State::Stopped => (Color::from_rgb(0.9, 0.3, 0.3), "not counting"),
        State::Running { .. } => (Color::from_rgb(0.3, 0.8, 0.4), "counting"),
        State::Paused { .. } => (Color::from_rgb(0.4, 0.6, 1.0), "held"),
    };

    let mut said = row![dot(colour), text(said)].align_y(Center).spacing(8);

    if emilio.state.in_run() {
        said = said.push(text(chrono(emilio.elapsed)).size(18));
    }

    if let Some(character) = emilio.character() {
        said = said.push(text(format!("as {character}")).size(13));
    }

    said.into()
}

/// A filled circle of the given colour, which is the whole of the status at a glance.
fn dot(colour: Color) -> Element<'static, Message> {
    container(space::Space::new().width(DOT).height(DOT))
        .style(move |_theme| container::Style {
            background: Some(colour.into()),
            border: border::rounded(DOT / 2.0),
            ..container::Style::default()
        })
        .into()
}

/// The screens, with the one being shown marked.
fn navigation(emilio: &Emilio) -> Element<'_, Message> {
    let entry = |label: &'static str, screen: Screen| {
        button(text(label))
            .style(if emilio.screen == screen {
                button::primary
            } else {
                button::text
            })
            .width(Fill)
            .on_press(Message::Show(screen))
    };

    column![
        entry("Dashboard", Screen::Dashboard),
        entry("Runs", Screen::Runs),
        space::vertical(),
        entry("Settings", Screen::Settings),
    ]
    .spacing(8)
    .padding(16)
    .width(180)
    .into()
}

/// What is happening right now.
fn dashboard(emilio: &Emilio) -> Element<'_, Message> {
    let card = |label: &'static str, big: String, sub: Option<String>| {
        let mut stack = column![text(label).size(12), text(big).size(24)].spacing(6);

        if let Some(sub) = sub {
            stack = stack.push(text(sub).size(12));
        }

        container(stack).padding(16).width(Fill)
    };

    let (run, since) = match emilio.state.index() {
        Some(index) if emilio.state.in_run() => {
            (format!("run {index}"), Some(chrono(emilio.elapsed)))
        }
        _ => ("no run".to_owned(), None),
    };

    let counted = emilio.runs.len();
    let total: Duration = emilio.runs.iter().map(|run| run.duration).sum();

    column![
        text("Dashboard").size(22),
        row![
            card(
                "CURRENT CHARACTER",
                emilio.character().unwrap_or("unknown").to_owned(),
                None,
            ),
            card("CURRENT RUN", run, since),
            card(
                "THIS SESSION",
                format!("{counted} runs"),
                Some(format!("{} in total", spoken(total))),
            ),
        ]
        .spacing(16),
    ]
    .spacing(20)
    .padding(24)
    .width(Fill)
    .height(Fill)
    .into()
}

/// Every run counted this session, newest last.
fn runs(emilio: &Emilio) -> Element<'_, Message> {
    let heading = row![
        text("RUN").size(12).width(60),
        text("CHARACTER").size(12).width(Fill),
        text("ENDED").size(12).width(140),
        text("TOOK").size(12).width(100),
    ]
    .spacing(8);

    let mut table = column![heading, rule::horizontal(1)].spacing(10);

    let now = Local::now();

    // Newest first: the run that just ended is the one being looked for.
    for run in emilio.runs.iter().rev() {
        let ended = DateTime::<Local>::from(run.ended);

        table = table.push(
            row![
                text(run.index).size(13).width(60),
                text(run.character.as_deref().unwrap_or("nobody").to_owned())
                    .size(13)
                    .width(Fill),
                tooltip(
                    text(when(ended, now)).size(13).width(140),
                    container(text(exactly(ended)).size(12))
                        .padding(6)
                        .style(container::rounded_box),
                    tooltip::Position::Top,
                ),
                text(spoken(run.duration)).size(13).width(100),
            ]
            .spacing(8),
        );
    }

    if emilio.runs.is_empty() {
        table = table.push(text("Nothing counted yet.").size(13));
    }

    let counted = emilio.runs.len();
    let total: Duration = emilio.runs.iter().map(|run| run.duration).sum();
    let average = total.checked_div(counted.try_into().unwrap_or(u32::MAX));

    let summary = match average {
        Some(average) => format!(
            "{counted} runs, {} in total, {} on average",
            spoken(total),
            spoken(average)
        ),
        None => "No runs yet.".to_owned(),
    };

    column![
        text("Runs").size(22),
        text(summary).size(13),
        scrollable(table).height(Fill),
    ]
    .spacing(20)
    .padding(24)
    .width(Fill)
    .height(Fill)
    .into()
}

/// What the player can change, and a button that changes it.
fn settings(emilio: &Emilio) -> Element<'_, Message> {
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

        // No handler while waiting, which leaves the field unable to take the keypress that is
        // meant for the binding rather than for the text.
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

    // Nothing to apply until something has been typed, and a button that does nothing is worse
    // than one that says so by being unavailable.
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

/// When a run ended, said as briefly as the distance from now allows.
///
/// Inside the hour it is a distance rather than a time, because somebody looking down a list of
/// this session's runs wants to know how long ago, not what the clock said. Further back it says
/// only what tells one run from another: the time today, the date this year, the whole thing
/// before that. Whatever is left out is a hover away, in [`exactly`].
fn when(ended: DateTime<Local>, now: DateTime<Local>) -> String {
    if let Ok(since) = (now - ended).to_std()
        && since < RECENT
    {
        return timeago::Formatter::new().convert(since);
    }

    if ended.date_naive() == now.date_naive() {
        return ended.format("%H:%M").to_string();
    }

    if ended.year() == now.year() {
        return ended.format("%d %b %H:%M").to_string();
    }

    ended.format("%d %b %Y %H:%M").to_string()
}

/// The whole of a moment, for the hover, where nothing is left out and nothing is relative.
fn exactly(ended: DateTime<Local>) -> String {
    ended.format("%A %d %B %Y, %H:%M:%S").to_string()
}

/// A run in progress, read as a stopwatch: minutes, seconds and tenths.
///
/// The minutes keep counting past sixty rather than rolling into an hours field, because a run that
/// long is a number to notice rather than one to read comfortably.
fn chrono(elapsed: Duration) -> String {
    let tenths = elapsed.as_millis() / 100;

    format!(
        "{:02}:{:02}:{}",
        tenths / 600,
        (tenths / 10) % 60,
        tenths % 10
    )
}

/// A duration that is over, in the units a person would use to compare it with another.
fn spoken(duration: Duration) -> String {
    let seconds = duration.as_secs();

    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clock a player watches while deciding whether this run is going badly.
    #[test]
    fn the_chrono_reads_as_minutes_seconds_and_tenths() {
        assert_eq!(chrono(Duration::ZERO), "00:00:0");
        assert_eq!(chrono(Duration::from_millis(1_600)), "00:01:6");
        assert_eq!(chrono(Duration::from_millis(61_200)), "01:01:2");
        assert_eq!(chrono(Duration::from_millis(1_654_700)), "27:34:7");
    }

    /// Minutes keep counting rather than rolling over, so an hour does not read as no time at all.
    #[test]
    fn the_chrono_counts_past_an_hour() {
        assert_eq!(chrono(Duration::from_secs(3_600)), "60:00:0");
        assert_eq!(chrono(Duration::from_secs(7_265)), "121:05:0");
    }

    /// Tenths are what moved, so they must not be rounded away or carried into the seconds.
    #[test]
    fn the_chrono_truncates_rather_than_rounds() {
        assert_eq!(chrono(Duration::from_millis(1_999)), "00:01:9");
        assert_eq!(chrono(Duration::from_millis(59_999)), "00:59:9");
    }

    /// A moment to read the ladder against, fixed so the answers do not move with the calendar.
    fn afternoon() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 8, 25, 14, 30, 0)
            .single()
            .expect("an unambiguous local time")
    }

    /// Inside the hour, how long ago is the useful answer, not what the clock said.
    #[test]
    fn a_run_from_this_hour_is_a_distance() {
        let now = afternoon();

        assert_eq!(when(now - ChronoDuration::minutes(2), now), "2 minutes ago");
        assert_eq!(
            when(now - ChronoDuration::minutes(59), now),
            "59 minutes ago"
        );
    }

    /// Past the hour, the clock is enough while the day is still the same one.
    #[test]
    fn a_run_from_earlier_today_is_a_time() {
        let now = afternoon();

        assert_eq!(when(now - ChronoDuration::hours(2), now), "12:30");
    }

    /// A different day needs the date, and a different year needs the year with it.
    #[test]
    fn an_older_run_says_as_much_as_it_has_to() {
        let now = afternoon();

        assert_eq!(when(now - ChronoDuration::days(3), now), "22 Aug 14:30");
        assert_eq!(
            when(now - ChronoDuration::days(400), now),
            "21 Jul 2025 14:30"
        );
    }

    /// Midnight is a different day, however few minutes ago it was, but it is still inside the
    /// hour and so still a distance.
    #[test]
    fn crossing_midnight_is_still_a_distance_while_it_is_recent() {
        let midnight = Local
            .with_ymd_and_hms(2026, 8, 25, 0, 10, 0)
            .single()
            .expect("an unambiguous local time");

        assert_eq!(
            when(midnight - ChronoDuration::minutes(20), midnight),
            "20 minutes ago"
        );
    }

    /// The hover leaves nothing out, since it is what somebody checks when the short form is not
    /// enough.
    #[test]
    fn the_whole_moment_names_the_day_the_date_and_the_seconds() {
        let said = exactly(afternoon());

        assert!(said.starts_with("Tuesday 25 August 2026"), "{said}");
        assert!(said.ends_with("14:30:00"), "{said}");
    }

    /// Settings the screen was opened on, without asking the machine anything.
    fn settled() -> Settings {
        Settings {
            saves: PathBuf::from(r"C:\saves"),
            hotkeys: Bindings::default(),
        }
    }

    /// What the screen starts from has to be what is already in force, or opening it and pressing
    /// Apply would change something.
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

    /// A key nobody can press must not become a binding, and the complaint has to name what was
    /// typed rather than the field it was typed into.
    #[test]
    fn a_draft_with_an_impossible_binding_will_not_settle() {
        let mut draft = Draft::of(&settled());

        draft.retype(Intent::Start, "contro+alt+KeyQ".to_owned());

        let refused = draft.settle().expect_err("should refuse");

        assert!(refused.contains("contro+alt+KeyQ"), "{refused}");
    }

    /// What a key press is written down as, which has to be what the settings file would have
    /// been written with. iced and global-hotkey both use the W3C names, and this is what would
    /// notice if either stopped.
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

    /// Typing leaves spaces behind, and a path or a binding with one on the end is the same one.
    #[test]
    fn a_draft_ignores_the_spaces_around_what_was_typed() {
        let mut draft = Draft::of(&settled());

        draft.saves = format!("  {}  ", draft.saves);
        draft.retype(Intent::Pause, "  control+Space  ".to_owned());

        assert_eq!(draft.settle(), Ok(settled()));
    }
}
