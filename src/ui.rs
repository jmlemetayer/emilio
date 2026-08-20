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
//! it hands over a [`Command`] channel when it starts, and the window tells it what to follow. The
//! window therefore holds no watcher and no tracker of its own.

use std::sync::LazyLock;
use std::time::Duration;

use iced::widget::{button, column, container, image, row, rule, scrollable, space, text};
use iced::{Center, Color, Element, Fill, Subscription, Task, border};
use tokio::sync::mpsc::UnboundedSender;

use crate::errors::Result;
use crate::run::stream::{Command, Report};
use crate::run::{Run, State, Update, stream};
use crate::settings::Settings;

/// How wide the status dot is.
const DOT: f32 = 10.0;

/// How tall the logo in the bar is.
const LOGO: f32 = 86.0;

/// The logo, shipped inside the binary so that an installed Emilio cannot lose it.
///
/// Deliberately close to the size it is drawn at, and never more than twice it. Images are
/// sampled from a texture atlas that has no mipmaps, so one screen pixel is averaged from four
/// texels however many it really covers: shrink by four and most of the picture is skipped rather
/// than averaged, which arrives as glitter along every edge. A bigger copy of the same logo looks
/// worse, not safer.
///
/// Decoded once. Building the handle inside the view would mint a new one every frame, and the
/// frames now arrive ten times a second while a run is under way.
static BADGE: LazyLock<image::Handle> = LazyLock::new(|| {
    image::Handle::from_bytes(include_bytes!("../assets/images/emilio_128.png").as_slice())
});

/// How many updates a subscriber may fall behind before it starts missing them.
const UPDATE_BACKLOG: usize = 64;

/// Which screen is in the content pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// What is happening right now.
    Dashboard,

    /// Every run counted this session.
    Runs,
}

/// Everything the window knows.
pub struct Emilio {
    /// Where the saves are and which keys do what.
    settings: Settings,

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
}

/// Opens the window and does not return until it closes.
pub fn run(settings: Settings) -> Result<()> {
    iced::application(move || Emilio::new(settings.clone()), update, view)
        .subscription(subscription)
        .title("Emilio")
        .run()?;

    Ok(())
}

impl Emilio {
    /// A window that has not heard anything yet.
    fn new(settings: Settings) -> Self {
        Self {
            settings,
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
}

/// Takes one thing that happened and moves the window on.
fn update(emilio: &mut Emilio, message: Message) -> Task<Message> {
    match message {
        Message::Show(screen) => emilio.screen = screen,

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
    }

    Task::none()
}

/// Follows the game, for the whole life of the window.
///
/// Keyed on nothing, so iced never rebuilds it. What it follows is said in a [`Command`], which
/// leaves the tracker and its count of runs where they are.
fn subscription(_emilio: &Emilio) -> Subscription<Message> {
    Subscription::run(sensing).map(Message::Sensed)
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
        image(BADGE.clone()).width(LOGO).height(LOGO),
        column![text("EMILIO").size(20), text("D2R Best Buddy").size(12)],
        space::horizontal(),
        status(emilio),
        space::horizontal(),
        text(format!("v{}", env!("CARGO_PKG_VERSION"))).size(12),
    ]
    .align_y(Center)
    .padding(14)
    .spacing(12);

    let screen = match emilio.screen {
        Screen::Dashboard => dashboard(emilio),
        Screen::Runs => runs(emilio),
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
        text("TOOK").size(12).width(100),
    ]
    .spacing(8);

    let mut table = column![heading, rule::horizontal(1)].spacing(10);

    // Newest first: the run that just ended is the one being looked for.
    for run in emilio.runs.iter().rev() {
        table = table.push(
            row![
                text(run.index).size(13).width(60),
                text(run.character.as_deref().unwrap_or("nobody").to_owned())
                    .size(13)
                    .width(Fill),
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
}
