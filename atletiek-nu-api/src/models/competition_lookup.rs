//! Resolve a harvested competition name + date to the origin's competition id.
//!
//! A profile participation arrives as display text (`competition`, `location`, `year/month/day`),
//! so a client holding 5 000 harvested `deelnemer_id`s cannot turn any of them into a crawl
//! target. The obvious source — the profile page the participations come from — does name a
//! competition id, but only for the athlete's **last** competition: measured on the 146 350-byte
//! capture of athlete 870565 (`test-data/athlete_page_870565.html`), the page lists 180
//! participations and carries exactly one distinct `/event&do=get&event_id=…` link (`44083`, on
//! the newest row). A field that is filled on one row out of 180 invites a join that silently
//! returns one result, so the profile payload stays without it.
//!
//! The mobile calendar is the source that does pair a name with an id, one entry per competition,
//! so [`lookup`] matches a name and a day against it. Three measured rules govern how that
//! calendar has to be asked for, and [`crate::resolve_competition`] applies all of them: the
//! `search=` term is dropped (the origin returned nothing for `Reusel Meerkampen Loopdriekamp mei
//! 2024` on days whose calendar lists it), the window is never empty (`startDate == endDate`
//! answers zero entries), and it starts before the requested day (a competition appears under the
//! day it **starts**, so `2024-05-05..2024-05-06` lists nothing although three meetings run on
//! the 5th). Matching is deliberately exact (case and whitespace insensitive, plus the trailing
//! `(Location)` the calendar prints and a participation strips) and
//! [`CompetitionLookup::competition_id`] is set only when a single entry matches: two meetings a
//! week apart can share a name, and a wrong id would attribute one competition's entries to
//! another.

use serde::{Deserialize, Serialize};

use crate::models::competitions_list_mobile::MobileCompetitionsListElement;

/// The answer to "which competition is this name + date?".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompetitionLookup {
    /// The name as the caller asked for it, trimmed.
    pub name: String,
    /// The day that was asked about, as `YYYY-MM-DD`.
    pub date: String,
    /// The origin's `event_id`, set only when exactly one calendar entry matches.
    pub competition_id: Option<u32>,
    /// Every calendar entry with that name whose day range contains `date`, ordered by id.
    pub matches: Vec<MobileCompetitionsListElement>,
}

/// Case-fold and collapse whitespace, so `"Reuselmeerkampen  jubileumweekend"` and
/// `"reuselmeerkampen jubileumweekend"` compare equal. The origin prints names inconsistently
/// (double spaces, mixed case), which is why this is not a byte comparison.
pub fn normalize_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Pick the calendar entries that name this competition on this day.
pub fn lookup(
    entries: &[MobileCompetitionsListElement],
    name: &str,
    date: &str,
) -> CompetitionLookup {
    let wanted = normalize_name(name);

    let mut matches: Vec<MobileCompetitionsListElement> = entries
        .iter()
        .filter(|entry| names_refer_to_the_same_competition(entry, &wanted) && covers_day(entry, date))
        .cloned()
        .collect();
    matches.sort_by_key(|entry| entry.id);
    matches.dedup_by_key(|entry| entry.id);

    let competition_id = match matches.as_slice() {
        [single] => Some(single.id),
        _ => None,
    };

    CompetitionLookup {
        name: name.trim().to_string(),
        date: date.to_string(),
        competition_id,
        matches,
    }
}

/// Whether the calendar entry is the competition the caller named.
///
/// Both spellings of a name have to be accepted: the calendar keeps the location in parentheses
/// (`WACT Bronze EA - IFAM Outdoor (Oordegem)`, competition 44083) while a profile participation
/// has it stripped (`WACT Bronze EA - IFAM Outdoor`), because the page repeats the location in the
/// option's own subtitle and [`crate::models::athlete_profile_mobile::parse_participations`] takes
/// it out. The suffix is only ignored when it really is the entry's location, so a parenthetical
/// that belongs to the name is not silently dropped.
fn names_refer_to_the_same_competition(entry: &MobileCompetitionsListElement, wanted: &str) -> bool {
    let printed = normalize_name(&entry.name);

    printed == wanted || without_location_suffix(entry).as_deref() == Some(wanted)
}

/// `"wact bronze ea - ifam outdoor"` for an entry printed as `"WACT Bronze EA - IFAM Outdoor
/// (Oordegem)"` whose location is `"Oordegem, AC Eendracht Aalst"`, and `None` when the trailing
/// parentheses are not the location.
fn without_location_suffix(entry: &MobileCompetitionsListElement) -> Option<String> {
    let printed = normalize_name(&entry.name);
    let head = printed.strip_suffix(')')?;
    let open = head.rfind('(')?;
    let inside = head[open + 1..].trim();
    let place = entry.location.split(',').next().unwrap_or_default().trim();

    if inside.is_empty() || normalize_name(inside) != normalize_name(place) {
        return None;
    }
    Some(head[..open].trim_end().to_string())
}

/// Whether the entry's printed day range contains `date` (both `YYYY-MM-DD`, so the string
/// comparison is the date comparison).
///
/// An entry without a `date_start` cannot prove which day it was and never matches; `date_end` is
/// equal to `date_start` for a single-day competition and is only empty when the page printed no
/// date at all.
fn covers_day(entry: &MobileCompetitionsListElement, date: &str) -> bool {
    if entry.date_start.is_empty() {
        return false;
    }
    let end = if entry.date_end.is_empty() {
        entry.date_start.as_str()
    } else {
        entry.date_end.as_str()
    };
    entry.date_start.as_str() <= date && date <= end
}

#[cfg(test)]
mod tests {
    use scraper::Html;

    use super::*;
    use crate::models::competitions_list_mobile;

    /// 2024-05-04 .. 2024-05-06, the window the calendar fixture was captured for.
    const CALENDAR_MAY: &str =
        include_str!("../../test-data/competitions_list_mobile_2024-05-04_2024-05-06.html");

    fn calendar() -> Vec<MobileCompetitionsListElement> {
        competitions_list_mobile::parse(Html::parse_fragment(CALENDAR_MAY)).expect("fixture parses")
    }

    fn entry(id: u32, name: &str, date_start: &str, date_end: &str) -> MobileCompetitionsListElement {
        MobileCompetitionsListElement {
            id,
            name: name.to_string(),
            location: String::new(),
            date_display: String::new(),
            date_start: date_start.to_string(),
            date_end: date_end.to_string(),
            registrations: 0,
            club_only: false,
            world_athletics_recognized: false,
            cancelled: false,
        }
    }

    /// The same competition with the location the calendar prints in parentheses and the
    /// profile strips.
    fn located(id: u32, name: &str, location: &str, date: &str) -> MobileCompetitionsListElement {
        MobileCompetitionsListElement {
            location: location.to_string(),
            ..entry(id, name, date, date)
        }
    }

    #[test]
    fn names_compare_without_case_or_repeated_spaces() {
        assert_eq!(
            normalize_name("Reuselmeerkampen  jubileumweekend "),
            normalize_name("reuselmeerkampen jubileumweekend")
        );
    }

    #[test]
    fn one_entry_on_that_day_resolves() {
        let entries = vec![entry(40238, "Keistad Baancompetitie 800 meter", "2024-05-04", "2024-05-04")];

        let found = lookup(&entries, "keistad baancompetitie  800 meter", "2024-05-04");

        assert_eq!(found.competition_id, Some(40238));
        assert_eq!(found.matches.len(), 1);
        assert_eq!(found.date, "2024-05-04");
    }

    #[test]
    fn a_shared_name_on_that_day_stays_ambiguous() {
        let entries = vec![
            entry(1, "Meerkamp", "2024-05-04", "2024-05-04"),
            entry(2, "Meerkamp", "2024-05-04", "2024-05-04"),
        ];

        let found = lookup(&entries, "Meerkamp", "2024-05-04");

        assert_eq!(found.competition_id, None);
        assert_eq!(found.matches.len(), 2);
    }

    #[test]
    fn a_day_outside_the_range_does_not_match() {
        let entries = vec![entry(40330, "Limbra Baanwedstrijd", "2024-05-04", "2024-05-05")];

        assert_eq!(lookup(&entries, "Limbra Baanwedstrijd", "2024-05-06").competition_id, None);
        assert_eq!(lookup(&entries, "Limbra Baanwedstrijd", "2024-05-03").competition_id, None);
    }

    #[test]
    fn a_multi_day_competition_matches_on_its_last_day() {
        let entries = vec![entry(40330, "Limbra Baanwedstrijd", "2024-05-04", "2024-05-05")];

        assert_eq!(lookup(&entries, "Limbra Baanwedstrijd", "2024-05-05").competition_id, Some(40330));
    }

    #[test]
    fn an_entry_without_a_date_never_matches() {
        let entries = vec![entry(9, "Ongedateerd", "", "")];

        assert_eq!(lookup(&entries, "Ongedateerd", "2024-05-04").competition_id, None);
    }

    /// The real calendar: five competitions, two of them multi-day, so a name that appears on
    /// both days resolves to the same single id.
    #[test]
    fn the_calendar_fixture_resolves_a_multi_day_competition() {
        let entries = calendar();
        let ids: Vec<u32> = entries.iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![40238, 40240, 40330, 40204, 40273]);

        let name = entries
            .iter()
            .find(|entry| entry.id == 40330)
            .map(|entry| entry.name.clone())
            .expect("40330 is in the fixture");

        let found = lookup(&entries, &name, "2024-05-05");
        assert_eq!(found.competition_id, Some(40330), "{:?}", found.matches);

        // The same name on a day the competition does not cover finds nothing.
        assert_eq!(lookup(&entries, &name, "2024-05-07").competition_id, None);
    }

    /// The name that failed against the deployed build: the origin's `search=` term dropped it,
    /// while the unfiltered calendar lists it on both days of the competition.
    #[test]
    fn the_name_the_origin_search_dropped_still_resolves() {
        let entries = calendar();
        let name = "Reusel Meerkampen Loopdriekamp mei 2024";

        assert_eq!(lookup(&entries, name, "2024-05-04").competition_id, Some(40330));
        assert_eq!(lookup(&entries, name, "2024-05-05").competition_id, Some(40330));
    }

    /// Measured on the deployed build: competition 44083 is printed as `WACT Bronze EA - IFAM
    /// Outdoor (Oordegem)` in the calendar while the participation that names it says only
    /// `WACT Bronze EA - IFAM Outdoor`, because the page repeats the location as the option's
    /// subtitle.
    #[test]
    fn the_location_the_calendar_prints_in_parentheses_is_ignored() {
        let entries = vec![located(
            44083,
            "WACT Bronze EA - IFAM Outdoor (Oordegem)",
            "Oordegem, AC Eendracht Aalst",
            "2026-08-01",
        )];

        assert_eq!(
            lookup(&entries, "WACT Bronze EA - IFAM Outdoor", "2026-08-01").competition_id,
            Some(44083)
        );
        // The calendar's own spelling still resolves.
        assert_eq!(
            lookup(&entries, "WACT Bronze EA - IFAM Outdoor (Oordegem)", "2026-08-01").competition_id,
            Some(44083)
        );
    }

    #[test]
    fn a_parenthetical_that_is_not_the_location_still_counts() {
        let entries = vec![located(
            7,
            "Memorial Marcel Soetens (Wrc)",
            "Beveren-Kruibeke-Zwijndrecht, Atletiek Volharding",
            "2026-07-29",
        )];

        assert_eq!(
            lookup(&entries, "Memorial Marcel Soetens", "2026-07-29").competition_id,
            None
        );
        assert_eq!(
            lookup(&entries, "Memorial Marcel Soetens (Wrc)", "2026-07-29").competition_id,
            Some(7)
        );
    }

    /// The payload `hermod` decodes: the key names are part of the contract, not an internal
    /// detail, so they are asserted rather than left to a rename.
    #[test]
    fn the_payload_keeps_its_key_names() {
        let entries = vec![entry(40330, "Limbra Baanwedstrijd", "2024-05-04", "2024-05-05")];

        let json = serde_json::to_value(lookup(&entries, "Limbra Baanwedstrijd", "2024-05-05"))
            .expect("serializes");

        assert_eq!(json["name"], "Limbra Baanwedstrijd");
        assert_eq!(json["date"], "2024-05-05");
        assert_eq!(json["competition_id"], 40330);
        assert_eq!(json["matches"][0]["id"], 40330);
        assert_eq!(json["matches"][0]["date_start"], "2024-05-04");
        assert_eq!(json["matches"][0]["date_end"], "2024-05-05");
    }
}
