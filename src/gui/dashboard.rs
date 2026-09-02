//! What is happening right now: the run in progress, who is playing it, and this session's tally.

use std::time::Duration;

use iced::widget::{column, container, row, text};
use iced::{Element, Fill};

use super::{Emilio, Message, chrono, spoken};

/// What is happening right now.
pub fn view(emilio: &Emilio) -> Element<'_, Message> {
    let card = |label: &'static str, big: String, sub: Option<String>| {
        let mut stack = column![text(label).size(12), text(big).size(24)].spacing(6);

        if let Some(sub) = sub {
            stack = stack.push(text(sub).size(12));
        }

        container(stack).padding(16).width(Fill)
    };

    let (run, since) = match emilio.state.index() {
        Some(index) if emilio.state.in_run() => {
            (format!("run {index}"), Some(chrono(emilio.elapsed())))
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
