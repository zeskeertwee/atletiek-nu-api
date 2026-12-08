//! Parser for the mobile competition search endpoint:
//! `athleteapp.php?page=events&do=searchresults`
//!
//! This endpoint is NOT protected by Cloudflare Turnstile, unlike `feeder.php`.
//! It returns a list of competitions with id, name, date, location, registrations,
//! club-only status, and WA recognition.
//!
//! HTML structure: `li > a[onclick] > div.item-inner > div.item-title > h6 (name)`
//!
//! Two payload-hygiene rules live here so that no client has to repeat them:
//!
//! * the origin renders one element per competition **day**, so a multi-day
//!   competition is listed once per day under the same id. Elements are
//!   deduplicated by id and the spanned range is reported as `date_start` /
//!   `date_end` (equal for a single-day competition).
//! * the app folds the "Club members only" flag into the location line
//!   (`"Club members onlyDordrecht, Fortius"`), so that prefix is stripped here;
//!   `club_only` is the machine-readable flag.

use std::collections::HashMap;

use chrono::NaiveDate;
use log::trace;
use regex::Regex;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

const REGEX_EVENT_ID: &str = r#"event_id=(\d+)"#;
const REGEX_REGISTRATIONS: &str = r#"(\d+)\s*(?:registrations|athletes|deelnemers)"#;

/// Marketing flag the app prefixes to the location of club-only competitions.
/// Rendered as `<span class='clubmembersonly'>Club members only</span>` directly
/// in front of the club name, without a space.
const CLUB_MEMBERS_ONLY: &str = "Club members only";

/// Separators the app may put between the marketing flag and the location.
const LOCATION_SEPARATORS: [char; 6] = [' ', '-', '–', '|', ',', ':'];

pub type MobileCompetitionsList = Vec<MobileCompetitionsListElement>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "MobileCompetitionsListElementRepr")]
pub struct MobileCompetitionsListElement {
    pub id: u32,
    pub name: String,
    pub location: String,
    /// The first competition day as the app renders it, e.g. `"Sat 04 May 2024"`.
    ///
    /// Kept for backwards compatibility; `date_start`/`date_end` are the machine
    /// readable equivalent and are what new consumers should use.
    pub date_display: String,
    /// First competition day as `YYYY-MM-DD`.
    ///
    /// Empty when the page does not expose a date for the element.
    pub date_start: String,
    /// Last competition day as `YYYY-MM-DD`.
    ///
    /// Equal to `date_start` for a single-day competition; for a multi-day
    /// competition this is the last day the origin listed inside the requested
    /// window (a day outside the window cannot be seen).
    pub date_end: String,
    pub registrations: u32,
    pub club_only: bool,
    /// Canonical spelling of the federation flag, shared with
    /// [`crate::models::competition_detail_mobile::MobileCompetitionDetail`].
    pub world_athletics_recognized: bool,
    pub cancelled: bool,
}

/// Deserialization mirror of [`MobileCompetitionsListElement`].
///
/// Deserializing goes through this type for two reasons:
///
/// * the federation flag is accepted under both spellings — the calendar's
///   `world_athletics_recognized` and the detail payload's `federation_recognized` —
///   as two optional keys instead of one aliased key, so a payload carrying both
///   does not trip serde's duplicate-field error;
/// * payloads produced before `date_start`/`date_end` existed still load.
///
/// Keep the field list in sync with [`MobileCompetitionsListElement`]; the
/// `From` impl below makes that a compile error rather than a silent omission.
#[derive(Deserialize)]
struct MobileCompetitionsListElementRepr {
    id: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    date_display: String,
    #[serde(default)]
    date_start: String,
    #[serde(default)]
    date_end: String,
    #[serde(default)]
    registrations: u32,
    #[serde(default)]
    club_only: bool,
    #[serde(default)]
    world_athletics_recognized: Option<bool>,
    #[serde(default)]
    federation_recognized: Option<bool>,
    #[serde(default)]
    cancelled: bool,
}

impl From<MobileCompetitionsListElementRepr> for MobileCompetitionsListElement {
    fn from(repr: MobileCompetitionsListElementRepr) -> Self {
        let world_athletics_recognized =
            resolve_federation_flag(repr.world_athletics_recognized, repr.federation_recognized);

        // A payload without `date_end` (written before it existed) is a single day.
        let date_end = if repr.date_end.is_empty() {
            repr.date_start.clone()
        } else {
            repr.date_end
        };

        MobileCompetitionsListElement {
            id: repr.id,
            name: repr.name,
            location: repr.location,
            date_display: repr.date_display,
            date_start: repr.date_start,
            date_end,
            registrations: repr.registrations,
            club_only: repr.club_only,
            world_athletics_recognized,
            cancelled: repr.cancelled,
        }
    }
}

/// Collapse the two spellings of the federation flag into one value.
///
/// The calendar calls it `world_athletics_recognized`, the detail payload calls it
/// `federation_recognized`; both are accepted on input. The canonical spelling wins
/// when a payload carries both, and a payload that carries neither means "not
/// recognized".
fn resolve_federation_flag(
    world_athletics_recognized: Option<bool>,
    federation_recognized: Option<bool>,
) -> bool {
    world_athletics_recognized
        .or(federation_recognized)
        .unwrap_or(false)
}

pub fn parse(html: Html) -> anyhow::Result<MobileCompetitionsList> {
    let li_sel = Selector::parse("li").unwrap();
    let a_sel = Selector::parse("a").unwrap();
    let title_sel = Selector::parse("div.item-title > h6").unwrap();
    let subtitle_sel = Selector::parse("div.subtitle, div.item-footer").unwrap();
    let club_only_sel = Selector::parse("span.clubmembersonly").unwrap();
    let wa_sel = Selector::parse("img.WA-label").unwrap();
    let calendar_header_sel = Selector::parse(".mini-calendar-header").unwrap();
    let calendar_footer_sel = Selector::parse(".mini-calendar-footer").unwrap();

    let re_event_id = Regex::new(REGEX_EVENT_ID).unwrap();
    let re_registrations = Regex::new(REGEX_REGISTRATIONS).unwrap();

    let mut result: MobileCompetitionsList = Vec::new();
    // id -> index in `result`, so a repeated day updates the element it belongs to.
    let mut seen: HashMap<u32, usize> = HashMap::new();

    for li in html.select(&li_sel) {
        // Month divider the list groups by, e.g. "May 2024". Every competition
        // element repeats it, so it is also the month half of the element's date.
        let header_attr = li.value().attr("data-header-name");

        let link = match li.select(&a_sel).next() {
            Some(a) => a,
            None => continue,
        };

        // Extract event_id from onclick
        let onclick = link.value().attr("onclick").unwrap_or("");
        let event_id = match re_event_id.captures(onclick) {
            Some(cap) => match cap[1].parse::<u32>() {
                Ok(id) => id,
                Err(_) => continue,
            },
            None => continue,
        };

        // Cancelled?
        let cancelled = link
            .value()
            .attr("class")
            .map(|c| c.contains("cancelled"))
            .unwrap_or(false);

        // Name
        let name = link
            .select(&title_sel)
            .next()
            .map(|el| {
                el.text()
                    .filter(|t| !t.trim().is_empty())
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string()
            })
            .unwrap_or_default();

        if name.is_empty() {
            trace!("Skipping competition with empty name (event_id={})", event_id);
            continue;
        }

        // WA recognition
        let world_athletics_recognized = link.select(&wa_sel).next().is_some();

        // Club only
        let club_only = link.select(&club_only_sel).next().is_some();

        // Location & registrations from subtitle/footer
        let mut location = String::new();
        let mut registrations: u32 = 0;

        for sub in link.select(&subtitle_sel) {
            let text = sub.text().collect::<String>();
            let text = text.trim().to_string();

            if let Some(cap) = re_registrations.captures(&text) {
                registrations = cap[1].parse().unwrap_or(0);
            }

            // Location is typically the subtitle text without registration count
            if location.is_empty() && !text.is_empty() {
                location = re_registrations.replace(&text, "").trim().to_string();
                // Clean up trailing separators
                location = location.trim_end_matches('|').trim().to_string();
            }
        }

        // `club_only` is the flag; the folded prefix is duplicated data, not a location.
        location = strip_club_members_only(&location);

        // Date display from mini-calendar
        let day_of_week = link
            .select(&calendar_header_sel)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .unwrap_or_default();
        let day_number = link
            .select(&calendar_footer_sel)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .unwrap_or_default();

        let date_display = if !day_of_week.is_empty() && !day_number.is_empty() {
            let month = header_attr.unwrap_or("");
            format!("{} {} {}", day_of_week, day_number, month)
        } else {
            String::new()
        };

        // The day this element stands for. A multi-day competition is listed once
        // per day, so every occurrence of the same id carries another day.
        let day = parse_day(&day_number, header_attr);

        if let Some(&index) = seen.get(&event_id) {
            // Same competition, another day: widen the range instead of repeating it.
            if let Some(day) = day {
                extend_date_range(&mut result[index], day, &date_display);
            }
            continue;
        }

        let date_start = day.map(|d| d.to_string()).unwrap_or_default();

        seen.insert(event_id, result.len());
        result.push(MobileCompetitionsListElement {
            id: event_id,
            name,
            location,
            date_display,
            date_end: date_start.clone(),
            date_start,
            registrations,
            club_only,
            world_athletics_recognized,
            cancelled,
        });
    }

    // Deterministic order: by first competition day, then by id. `YYYY-MM-DD`
    // sorts chronologically as a string, so no date parsing is needed here; an
    // element without a date (empty string) therefore sorts first.
    result.sort_by(|a, b| {
        a.date_start
            .cmp(&b.date_start)
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(result)
}

/// Parse the day an element stands for out of the mini calendar.
///
/// The markup carries the day of week (`Sat`) and the day of the month (`04`) in
/// the mini calendar, and the month plus year in the month divider the list is
/// grouped by (`data-header-name="May 2024"`). Those three together are the only
/// per-day date in the payload, e.g. `04 May 2024` -> `2024-05-04`.
fn parse_day(day_number: &str, month_header: Option<&str>) -> Option<NaiveDate> {
    let day_number = day_number.trim();
    let month_header = month_header?.trim();

    if day_number.is_empty() || month_header.is_empty() {
        return None;
    }

    // English month names: the endpoint is always called with `language=en_GB`.
    NaiveDate::parse_from_str(
        &format!("{:0>2} {}", day_number, month_header),
        "%d %B %Y",
    )
    .ok()
}

/// Widen the date range of an already collected competition with another day.
///
/// `date_display` follows `date_start`, so the rendered day never contradicts the
/// machine readable one when the origin lists the days out of order.
fn extend_date_range(
    element: &mut MobileCompetitionsListElement,
    day: NaiveDate,
    date_display: &str,
) {
    let day = day.to_string();

    if element.date_start.is_empty() || day < element.date_start {
        element.date_start = day.clone();
        element.date_display = date_display.to_string();
    }

    if element.date_end.is_empty() || day > element.date_end {
        element.date_end = day;
    }
}

/// Strip the "Club members only" marketing flag from a location line.
///
/// The origin renders the flag as `<span class='clubmembersonly'>Club members only</span>`
/// immediately in front of the location, so the text ends up as
/// `"Club members onlyDordrecht, Fortius"`. Matching is case-insensitive and
/// tolerates leading whitespace or a separator between the flag and the location,
/// because the app renders no separator at all in English and a translated or future
/// variant may add one.
fn strip_club_members_only(location: &str) -> String {
    let location = location.trim();
    let prefix_len = CLUB_MEMBERS_ONLY.len();

    let has_prefix = location.len() >= prefix_len
        && location.is_char_boundary(prefix_len)
        && location[..prefix_len].eq_ignore_ascii_case(CLUB_MEMBERS_ONLY);

    if !has_prefix {
        return location.to_string();
    }

    location[prefix_len..]
        .trim_start_matches(|c: char| c.is_whitespace() || LOCATION_SEPARATORS.contains(&c))
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `athleteapp.php?page=events&do=searchresults&country_iso2=NL&search=&predefinedSearchTemplate=0`
    /// `&startDate=1714780800&endDate=1715040000&language=en_GB&version=1.16&improvePerformance=0`
    /// (2024-05-04 .. 2024-05-06). Competitions 40238, 40240 and 40330 are two-day
    /// competitions and therefore appear on both May 4 and May 5; 40204 and 40273 are
    /// single-day events on May 7.
    const CALENDAR_MAY: &str =
        include_str!("../../test-data/competitions_list_mobile_2024-05-04_2024-05-06.html");
    /// Same endpoint, `startDate=1704499200&endDate=1704585600` (2024-01-07, country NL).
    /// Competition 40223 is club-only, so its location line starts with the folded
    /// "Club members only" flag.
    const CALENDAR_JANUARY: &str =
        include_str!("../../test-data/competitions_list_mobile_2024-01-07.html");

    fn parse_fixture(html: &str) -> MobileCompetitionsList {
        parse(Html::parse_fragment(html)).expect("fixture parses")
    }

    #[test]
    fn multi_day_competitions_are_listed_once() {
        let competitions = parse_fixture(CALENDAR_MAY);

        // 8 elements in the markup, 5 distinct competitions.
        let ids: Vec<u32> = competitions.iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![40238, 40240, 40330, 40204, 40273]);

        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "every id appears exactly once");
    }

    #[test]
    fn multi_day_competitions_report_the_spanned_range() {
        let competitions = parse_fixture(CALENDAR_MAY);

        let two_day = [40238u32, 40240, 40330];
        for competition in competitions.iter().filter(|c| two_day.contains(&c.id)) {
            assert_eq!(competition.date_start, "2024-05-04", "id {}", competition.id);
            assert_eq!(competition.date_end, "2024-05-05", "id {}", competition.id);
            // Backwards compatible display: the first day the app listed.
            assert_eq!(competition.date_display, "Sat 04 May 2024");
        }

        let single_day = competitions
            .iter()
            .find(|c| c.id == 40204)
            .expect("competition 40204 is listed");
        assert_eq!(single_day.date_start, "2024-05-07");
        assert_eq!(single_day.date_end, "2024-05-07");
        assert_eq!(single_day.date_display, "Tue 07 May 2024");
    }

    #[test]
    fn single_day_competitions_keep_their_own_date() {
        let competitions = parse_fixture(CALENDAR_JANUARY);

        assert_eq!(competitions.len(), 4);
        for competition in &competitions {
            assert_eq!(competition.date_start, "2024-01-07", "id {}", competition.id);
            assert_eq!(competition.date_end, competition.date_start);
        }
    }

    #[test]
    fn location_drops_the_club_members_only_prefix() {
        let competitions = parse_fixture(CALENDAR_JANUARY);

        let club_only = competitions
            .iter()
            .find(|c| c.id == 40223)
            .expect("competition 40223 is listed");
        assert_eq!(club_only.location, "Amsterdam, AAC");
        assert!(club_only.club_only, "the flag itself is kept");

        let open = competitions
            .iter()
            .find(|c| c.id == 40017)
            .expect("competition 40017 is listed");
        assert_eq!(open.location, "Breda, AV Spiridon");
        assert!(!open.club_only);

        for competition in &competitions {
            assert!(
                !competition
                    .location
                    .to_lowercase()
                    .starts_with("club members only"),
                "location leaked the flag: {:?}",
                competition.location
            );
        }
    }

    #[test]
    fn strip_club_members_only_tolerates_case_and_separators() {
        // What the origin renders today: no separator at all.
        assert_eq!(
            strip_club_members_only("Club members onlyDordrecht, Fortius"),
            "Dordrecht, Fortius"
        );
        // Case-insensitive, with a space.
        assert_eq!(
            strip_club_members_only("club members only Rotterdam, PAC"),
            "Rotterdam, PAC"
        );
        // Leading whitespace and an explicit separator.
        assert_eq!(
            strip_club_members_only("  CLUB MEMBERS ONLY - Vught, Prins Hendrik"),
            "Vught, Prins Hendrik"
        );
        assert_eq!(
            strip_club_members_only("Club members only | Helmond, HAC"),
            "Helmond, HAC"
        );
        // Nothing to strip.
        assert_eq!(strip_club_members_only("Breda, AV Spiridon"), "Breda, AV Spiridon");
        // Only the flag, nothing after it.
        assert_eq!(strip_club_members_only("Club members only"), "");
        // A location that merely starts with the same word is left alone.
        assert_eq!(
            strip_club_members_only("Clubmembers only club, Utrecht"),
            "Clubmembers only club, Utrecht"
        );
    }

    #[test]
    fn parse_day_uses_the_month_divider_and_the_mini_calendar() {
        assert_eq!(
            parse_day("04", Some("May 2024")),
            NaiveDate::from_ymd_opt(2024, 5, 4)
        );
        // The day number is not guaranteed to be zero padded.
        assert_eq!(
            parse_day("7", Some("January 2024")),
            NaiveDate::from_ymd_opt(2024, 1, 7)
        );
        // No date information in the markup: no date, not a bogus one.
        assert_eq!(parse_day("", Some("May 2024")), None);
        assert_eq!(parse_day("04", None), None);
        assert_eq!(parse_day("04", Some("Spring")), None);
    }

    #[test]
    fn federation_flag_is_accepted_under_both_spellings() {
        // Canonical spelling only: the calendar's own payload.
        assert!(resolve_federation_flag(Some(true), None));
        // Deprecated detail spelling only.
        assert!(resolve_federation_flag(None, Some(true)));
        // Both spellings present: the canonical one wins.
        assert!(resolve_federation_flag(Some(true), Some(false)));
        assert!(!resolve_federation_flag(Some(false), Some(true)));
        // Neither: not recognized.
        assert!(!resolve_federation_flag(None, None));
    }
}
