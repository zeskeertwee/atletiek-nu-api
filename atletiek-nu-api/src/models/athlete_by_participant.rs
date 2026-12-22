//! Parser for the mobile endpoint:
//! `athleteapp.php?page=athlete&do=getbydeelnemerid&deelnemer_id=<id>`
//!
//! A `deelnemer_id` is scoped to a single competition; the athlete's global id is
//! `ranglijst_score_koppel_id`. This page is the only place that connects the two,
//! and it is NOT protected by Cloudflare Turnstile.
//!
//! The id shows up in several places at once (the season `<option>` values,
//! `loadRecords(...)` calls and the follow buttons). All of them agree on a real
//! page, so every id that can be seen is collected and the parser refuses to
//! answer unless exactly one distinct id remains. Taking the first match would
//! silently return the wrong athlete as soon as a page mixes ids.
//!
//! The name is in `div.page-athlete-header > h3`, with the navigation bar
//! (`div.navbar div.title`) as the fallback. `div.item-title` is not a name
//! source: it belongs to the result rows further down the page.
//!
//! The club comes from the `Club` row of the summary block / bio tab (see
//! [`crate::components::club`]); the `Vereniging` row of the rendered competition
//! block is the club for that one participation and is deliberately not used.

use std::collections::BTreeSet;

use regex::Regex;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

/// `ranglijst_score_koppel_id` in the season selector, the result links and the
/// `loadRecords(...)` calls.
const REGEX_KOPPEL_ID: &str = r"ranglijst_score_koppel_id=(\d+)";
/// The follow widget: `registerFollow( event, this, -1, 1, 'athlete', 870444 );`
/// and its `unFollow(...)` counterpart.
const REGEX_FOLLOW_ATHLETE_ID: &str = r"(?:registerFollow|unFollow)\([^)]*'athlete'\s*,\s*(\d+)";

const SELECTOR_NAME_HEADER: &str = "div.page-athlete-header > h3";
const SELECTOR_NAME_NAVBAR: &str = "div.navbar div.title";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AthleteByParticipant {
    /// The per-competition participant id that was requested.
    pub deelnemer_id: u32,
    /// The athlete's global id (`ranglijst_score_koppel_id`).
    pub athlete_id: u32,
    /// The athlete's display name, or an empty string when the markup carries
    /// no name element at all (the id is still returned in that case).
    pub name: String,
    /// The athlete's club, or `None` when the page lists no `Club` row.
    pub club: Option<String>,
}

pub fn parse(html: Html, deelnemer_id: u32) -> anyhow::Result<AthleteByParticipant> {
    let re_koppel_id = Regex::new(REGEX_KOPPEL_ID).unwrap();
    let re_follow_id = Regex::new(REGEX_FOLLOW_ATHLETE_ID).unwrap();
    let name_header_sel = Selector::parse(SELECTOR_NAME_HEADER).unwrap();
    let name_navbar_sel = Selector::parse(SELECTOR_NAME_NAVBAR).unwrap();

    // The ids live in attribute values and inline JavaScript, not in text nodes,
    // so they are read from the serialised fragment instead of walking the DOM.
    let raw = html.html();

    let mut athlete_ids: BTreeSet<u32> = BTreeSet::new();

    for captures in re_koppel_id.captures_iter(&raw) {
        if let Ok(id) = captures[1].parse::<u32>() {
            athlete_ids.insert(id);
        }
    }

    // The follow widget is a second, independent copy of the same id. Folding it
    // into the same set turns a disagreement into an error instead of a silent
    // choice between two sources.
    for captures in re_follow_id.captures_iter(&raw) {
        if let Ok(id) = captures[1].parse::<u32>() {
            athlete_ids.insert(id);
        }
    }

    let athlete_id = match athlete_ids.len() {
        0 => anyhow::bail!(
            "no ranglijst_score_koppel_id found on the athlete page for deelnemer_id {}: \
             the global athlete id cannot be resolved",
            deelnemer_id
        ),
        1 => *athlete_ids.iter().next().unwrap(),
        _ => anyhow::bail!(
            "expected exactly one ranglijst_score_koppel_id on the athlete page for deelnemer_id {}, \
             but found {} distinct ids: {:?}",
            deelnemer_id,
            athlete_ids.len(),
            athlete_ids
        ),
    };

    let name = extract_name(&html, &name_header_sel, &name_navbar_sel);
    let club = crate::components::club::parse(&html);

    Ok(AthleteByParticipant {
        deelnemer_id,
        athlete_id,
        name,
        club,
    })
}

/// Reads the athlete name, preferring the page header and falling back to the
/// navigation bar, which repeats the same name.
fn extract_name(html: &Html, header_sel: &Selector, navbar_sel: &Selector) -> String {
    let header_name = html
        .select(header_sel)
        .next()
        .map(|el| normalize_whitespace(&el.text().collect::<String>()))
        .unwrap_or_default();

    if !header_name.is_empty() {
        return header_name;
    }

    html.select(navbar_sel)
        .next()
        .map(|el| normalize_whitespace(&el.text().collect::<String>()))
        .unwrap_or_default()
}

/// Collapses the template indentation and the double spaces the page emits
/// (`"Nikki  Verweij"`) into single spaces.
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_1768105: &str =
        include_str!("../../test-data/athlete_by_participant_1768105.html");
    const FIXTURE_1750070: &str =
        include_str!("../../test-data/athlete_by_participant_1750070.html");
    const FIXTURE_TWO_IDS: &str =
        include_str!("../../test-data/athlete_by_participant_two_ids.html");
    const FIXTURE_NO_ID: &str = include_str!("../../test-data/athlete_by_participant_no_id.html");
    const FIXTURE_CONFLICTING_IDS: &str =
        include_str!("../../test-data/athlete_by_participant_conflicting_ids.html");
    const FIXTURE_NAVBAR_ONLY: &str =
        include_str!("../../test-data/athlete_by_participant_navbar_only.html");

    fn parse_fixture(html: &str, deelnemer_id: u32) -> anyhow::Result<AthleteByParticipant> {
        parse(Html::parse_fragment(html), deelnemer_id)
    }

    #[test]
    fn parses_participant_1768105() {
        let athlete = parse_fixture(FIXTURE_1768105, 1768105).unwrap();

        assert_eq!(athlete.deelnemer_id, 1768105);
        assert_eq!(athlete.athlete_id, 870444);
        // The markup emits a template double space; the parser normalises it.
        assert_eq!(athlete.name, "Nikki Verweij");
        assert_eq!(athlete.club.as_deref(), Some("Haag Atletiek"));

        // The club is part of the wire payload the routes serialize.
        let json = serde_json::to_value(&athlete).unwrap();
        assert_eq!(json["club"], serde_json::json!("Haag Atletiek"));
    }

    #[test]
    fn parses_participant_1750070() {
        let athlete = parse_fixture(FIXTURE_1750070, 1750070).unwrap();

        assert_eq!(athlete.deelnemer_id, 1750070);
        assert_eq!(athlete.athlete_id, 866138);
        assert_eq!(athlete.name, "Tim van der Bruggen");
        assert_eq!(athlete.club.as_deref(), Some("Prins Hendrik"));
    }

    #[test]
    fn rejects_page_with_two_distinct_ids() {
        let err = parse_fixture(FIXTURE_TWO_IDS, 1768105)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("expected exactly one ranglijst_score_koppel_id"),
            "unexpected error: {}",
            err
        );
        assert!(err.contains("870444"), "unexpected error: {}", err);
        assert!(err.contains("866138"), "unexpected error: {}", err);
    }

    #[test]
    fn rejects_page_without_any_id() {
        let err = parse_fixture(FIXTURE_NO_ID, 1768105)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("no ranglijst_score_koppel_id found"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn rejects_follow_widget_disagreeing_with_koppel_id() {
        let err = parse_fixture(FIXTURE_CONFLICTING_IDS, 1768105)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("expected exactly one ranglijst_score_koppel_id"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn falls_back_to_the_navbar_name() {
        let athlete = parse_fixture(FIXTURE_NAVBAR_ONLY, 1768105).unwrap();

        assert_eq!(athlete.athlete_id, 870444);
        assert_eq!(athlete.name, "Nikki Verweij");
        // The synthetic fixture carries no profile rows, so there is no club either.
        assert_eq!(athlete.club, None);
    }
}
