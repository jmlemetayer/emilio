//! The window.
//!
//! Emilio is something you glance at while playing something else. So the window answers one
//! question without being read closely: whether a run is being counted, and how long it has
//! been going. That lives in the bar across the top, which never changes as the screen
//! underneath it does.
//!
//! The tracker decides whether a run is going, held, or over, and says so once, in a
//! [`Report`]. What the window keeps for itself is only the small arithmetic a redraw needs: the
//! tracker hands over the instant a run's clock started counting from, or the duration it is
//! frozen at while held, and a [`Clock`] turns either one into a number by comparing it with
//! now. Nothing tells the window when that number has moved, so it asks itself instead, with
//! [`Message::Tick`], ten times a second, and only while something on screen would actually
//! change because of it.
//!
//! The tracking runs beside the window, not inside it, and is spoken to rather than rebuilt: it
//! hands over a [`Command`] channel when it starts, and Apply sends the new settings down that
//! channel. The window itself holds no watcher and no tracker, so a change of settings costs
//! neither the runs already counted nor the one under way.
//!
//! This is split by screen: [`dashboard`], [`runs`], and [`settings`] each draw their own
//! content. This module holds what all three share -- the bar above them, and the [`Message`]
//! they all send to it.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use iced::keyboard;
use iced::widget::{button, column, container, row, rule, space, svg, text};
use iced::window::{self, icon};
use iced::{Center, Color, Element, Fill, Subscription, Task, border};
use tokio::sync::mpsc::UnboundedSender;

use crate::errors::Result;
use crate::hotkeys::Intent;
use crate::run::stream::{Command, Report};
use crate::run::{Run, State, Update, stream};
use crate::settings::Settings;

use settings::{Draft, Heard, pressed};

mod dashboard;
mod runs;
mod settings;

/// How wide the status dot is.
const DOT: f32 = 10.0;

/// How tall the logo in the bar is.
const LOGO: f32 = 86.0;

/// The logo, shipped inside the binary so an installed Emilio cannot lose it.
///
/// Drawn from shapes, not pixels, so [`LOGO`] can be any size on any display without needing a
/// second copy of the picture.
///
/// Built once. The handle itself is cheap to clone and hashes its own contents, but the
/// contents are thirteen kilobytes, and the view runs ten times a second while a run is in
/// progress.
static BADGE: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(include_bytes!("../../assets/images/emilio.svg").as_slice())
});

/// The same logo again, as the pixels Windows wants for a window's icon.
const BADGE_BYTES: &[u8] = include_bytes!("../../assets/images/emilio.ico");

/// The largest icon worth handing to a title bar.
const BADGE_SIZE: u32 = 64;

/// How often the window asks itself whether anything wall-clock dependent needs a redraw.
///
/// A tenth of a second, because that is the smallest thing the window shows: see [`chrono`].
const TICK: Duration = Duration::from_millis(100);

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

/// How long a run in progress has been going, as a reference rather than a number.
///
/// Kept this way so it only has to be correct once, when the tracker reports it -- instead of
/// being kept in step with every redraw in between. See [`Emilio::elapsed`].
#[derive(Debug, Clone, Copy)]
enum Clock {
    /// Counting up from this instant, with nothing held against it.
    Ticking(Instant),

    /// Held, frozen at how long it had gone before.
    Held(Duration),
}

impl Clock {
    /// How long the run has been going, as of now.
    fn elapsed(self, now: Instant) -> Duration {
        match self {
            Clock::Ticking(since) => now - since,
            Clock::Held(duration) => duration,
        }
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

    /// How long the run in progress has been going, or `None` while nothing is.
    clock: Option<Clock>,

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

    /// A tenth of a second has passed, which is enough to move a clock or stale an age.
    Tick,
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
/// This is the same file the executable carries, read again here. A window needs to be given
/// its own icon -- it does not automatically inherit the one belonging to the program behind
/// it.
///
/// A missing or unreadable icon is not worth refusing to start over. So this only logs a
/// warning, and the window opens with whatever icon Windows uses for an application that did
/// not provide one.
fn badge() -> Option<icon::Icon> {
    let icons = match ico::IconDir::read(Cursor::new(BADGE_BYTES)) {
        Ok(icons) => icons,
        Err(error) => {
            tracing::warn!(%error, "the icon could not be read, so the window will go without one");
            return None;
        }
    };

    // The largest icon that is not the 256 one. That size is meant for a page of thumbnails,
    // not a title bar, and Windows would only shrink it back down again.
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
            clock: None,
            runs: Vec::new(),
            orders: None,
        }
    }

    /// Who is playing, if anything has said.
    fn character(&self) -> Option<&str> {
        self.state.character()
    }

    /// How long the run in progress has been going, right now.
    fn elapsed(&self) -> Duration {
        self.clock
            .map_or(Duration::ZERO, |clock| clock.elapsed(Instant::now()))
    }

    /// Tells the tracking something, when it has said where to tell it.
    fn order(&self, command: Command) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(command);
        }
    }

    /// Stops waiting for a key, and gives the bindings currently in force back to the tracking.
    ///
    /// These are the bindings in force, not the drafted ones -- nothing typed on this screen is
    /// real until Apply, and that includes the key just pressed.
    fn stop_listening(&mut self) {
        self.listening = None;
        self.order(Command::Bind(self.settings.hotkeys));
    }
}

/// Takes one thing that happened and moves the window on.
fn update(emilio: &mut Emilio, message: Message) -> Task<Message> {
    match message {
        Message::Show(screen) => emilio.screen = screen,

        // The tracking has nothing to watch until it is told what to watch, and this is the
        // only chance to tell it -- nothing else knows where to send a command.
        Message::Sensed(Report::Ready(orders)) => {
            let _ = orders.send(Command::Follow(emilio.settings.clone()));
            emilio.orders = Some(orders);
        }

        Message::Sensed(Report::Saw(Update::Moved(state))) => {
            // A clock that is not running has nothing to show. Leaving the last run's time on
            // screen would look like it was still going.
            if !state.in_run() {
                emilio.clock = None;
            }

            emilio.state = state;
        }

        Message::Sensed(Report::Saw(Update::Started { since, .. })) => {
            emilio.clock = Some(Clock::Ticking(since));
        }

        Message::Sensed(Report::Saw(Update::Resumed(since))) => {
            emilio.clock = Some(Clock::Ticking(since));
        }

        Message::Sensed(Report::Saw(Update::Held(elapsed))) => {
            emilio.clock = Some(Clock::Held(elapsed));
        }

        Message::Sensed(Report::Saw(Update::Finished(run))) => emilio.runs.push(run),

        // Nothing shows saves yet. They are what item tracking will be built on.
        Message::Sensed(Report::Saw(Update::Saved { .. })) => {}

        // Nothing to change here. Arriving at all is the point: the view gets drawn again, the
        // clock in the bar reads a moment later, and the ages in the Runs table get worked out
        // again.
        Message::Tick => {}

        Message::SavesTyped(saves) => emilio.draft.saves = saves,

        // The keys have to be given back before they can be heard. Windows sends a registered
        // key to whoever registered it, so Emilio's own bindings cannot hear themselves.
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

        // This is asked for, not waited on, so the clock in the bar keeps running while the
        // dialog is open.
        Message::Browse => {
            return Task::perform(
                settings::browse(emilio.draft.saves.trim().into()),
                Message::Browsed,
            );
        }

        Message::Browsed(Some(directory)) => {
            emilio.draft.saves = directory.display().to_string();
        }

        // Closing the dialog without choosing is an answer: leave the field alone.
        Message::Browsed(None) => {}
        Message::BindingTyped(which, text) => emilio.draft.retype(which, text),

        Message::Apply => match emilio.draft.settle() {
            // This is checked here, not left for the watcher to catch -- the watcher would only
            // fail somewhere a log can see it.
            Ok(settings) if !settings.saves.is_dir() => {
                emilio.trouble = Some(format!("{} is not a directory", settings.saves.display()));
            }

            Ok(settings) => match settings.write(&emilio.configured) {
                Ok(()) => {
                    // The tracking swaps its watchers for these, and keeps everything else --
                    // including the runs counted so far, and the number the next one will take.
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
/// Keyed on nothing, so iced never rebuilds it. Whatever has to change when the settings change
/// is changed by sending it a [`Command`] instead, which leaves the tracker and its count of
/// runs exactly where they are.
fn subscription(emilio: &Emilio) -> Subscription<Message> {
    let mut listening_to = vec![Subscription::run(sensing).map(Message::Sensed)];

    // Only while a binding is waiting to hear a key press, so keys pressed at any other time
    // belong to whatever the player is actually doing.
    if emilio.listening.is_some() {
        listening_to.push(keyboard::listen().map(Message::Keyed));
    }

    // Only while a clock is ticking, or the Runs table is showing. Everything else on screen
    // changes because it is told to, so it gets no redraw it does not need.
    if matches!(emilio.clock, Some(Clock::Ticking(_))) || emilio.screen == Screen::Runs {
        listening_to.push(iced::time::every(TICK).map(|_| Message::Tick));
    }

    Subscription::batch(listening_to)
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
        Screen::Dashboard => dashboard::view(emilio),
        Screen::Runs => runs::view(emilio),
        Screen::Settings => settings::view(emilio),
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
        said = said.push(text(chrono(emilio.elapsed())).size(18));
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

/// A run in progress, shown as minutes, seconds, and tenths of a second.
///
/// The minutes keep counting past sixty instead of rolling into an hours field. A run that long
/// is meant to stand out, not to be easy to read at a glance.
pub fn chrono(elapsed: Duration) -> String {
    let tenths = elapsed.as_millis() / 100;

    format!(
        "{:02}:{:02}:{}",
        tenths / 600,
        (tenths / 10) % 60,
        tenths % 10
    )
}

/// A duration that is over, in the units a person would use to compare it with another.
pub fn spoken(duration: Duration) -> String {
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
}
