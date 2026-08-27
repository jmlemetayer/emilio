//! Every run counted this session, and how long ago each one ended.

use std::time::Duration;

use chrono::{DateTime, Datelike, Local};
#[cfg(test)]
use chrono::{Duration as ChronoDuration, TimeZone};
use iced::widget::{column, container, row, rule, scrollable, text, tooltip};
use iced::{Element, Fill};

use super::{Emilio, Message, spoken};

/// How long ago still counts as a distance rather than as a time of day.
const RECENT: Duration = Duration::from_secs(60 * 60);

/// Every run counted this session, newest first.
pub fn view(emilio: &Emilio) -> Element<'_, Message> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
