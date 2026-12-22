//! Parser for the mobile endpoint: `athleteapp.php?page=athlete&do=records`
//!
//! This endpoint is NOT protected by Cloudflare Turnstile and returns richer
//! data than the desktop profile page, including per-event performance history
//! with wind speed, location, country, and delta progression.
//!
//! HTML structure:
//!   - First `div.list-athlete-results > ul` = Personal Records list
//!   - `div.tabs.graphTabs > div[id^=tab-eventgraph-]` = history tabs per event
//!   - Each history tab contains a `div.list-athlete-results > ul` with performances
//!
//! The *other* page of the same profile (`do=get`) carries the athlete's whole participation
//! list in a year-grouped `<select name="competitionSelector_…">`. [`parse_participations`]
//! reads that: it maps one athlete to all of their per-competition `deelnemer_id`s at once,
//! where [`crate::get_athlete_by_participant`] covers one participant per call.

use std::collections::HashSet;

use chrono::NaiveDate;
use log::trace;
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};

const REGEX_WIND: &str = r#"([+-]?\d+[.,]\d+)\s*m/s"#;
const REGEX_COUNTRY_CODE: &str = r#"/([a-z]{2})\.png"#;
/// The id inside an `<option value="deelnemer_id=2789025">` and inside a
/// `/relayteam&do=get&deelnemer_id=2476307` link.
const REGEX_DEELNEMER_ID: &str = r"deelnemer_id=(\d+)";
/// `Zaterdag 13 september 2025`, the format of the `Datum` row in the participation block.
const REGEX_DAY_MONTH_YEAR: &str = r"(\d{1,2})\s+([[:alpha:]]+)\s+(\d{4})";

/// The select that lists every competition the athlete took part in, grouped per year.
const SELECTOR_PARTICIPATION_GROUPS: &str = "select[name^='competitionSelector_'] optgroup";
const SELECTOR_OPTION: &str = "option";
/// The lazily loaded block that shows the details of one participation (date, location, …).
const SELECTOR_COMPETITION_BLOCK: &str = "div[class^='competitionContent_']";
const SELECTOR_RELAY_LINK: &str = "a[href*='relayteam']";
const SELECTOR_ROW: &str = "div.row.page-content-white";
const SELECTOR_ROW_LABEL: &str = "div.col-40";
const SELECTOR_ROW_VALUE: &str = "div.col-60";
const SELECTOR_EVENT_NAME: &str = "#event_naam";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileAthleteProfile {
    pub athlete_id: u32,
    pub name: String,
    /// The athlete's club, or `null` when the profile page lists no `Club` row.
    pub club: Option<String>,
    pub personal_bests: Vec<MobilePersonalBest>,
    /// Every participation of this athlete that the profile page lists, newest first.
    pub participations: Vec<MobileParticipation>,
}

/// Whether a `deelnemer_id` is the athlete's own entry or a relay team they ran in.
///
/// A relay `deelnemer_id` identifies the team, not the athlete: mapping it onto the athlete
/// would attribute a team result to one of its runners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParticipationKind {
    Individual,
    Relay,
}

/// One participation: a `deelnemer_id` (per competition) with the competition it belongs to.
///
/// `kind` is never omitted. The other fields are `null` when the markup does not carry them —
/// for a relay the competition context is only available when the page rendered its block, so
/// `competition`/`location`/date are honestly `null` otherwise.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileParticipation {
    pub deelnemer_id: u32,
    pub kind: ParticipationKind,
    pub competition: Option<String>,
    pub location: Option<String>,
    pub country_code: Option<String>,
    pub year: Option<i32>,
    pub month: Option<u32>,
    pub day: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobilePersonalBest {
    pub event: String,
    pub performance: String,
    pub performance_value: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_speed: Option<f32>,
    pub hand_measured: bool,
    pub location: String,
    pub country_code: String,
    pub date: NaiveDate,
    pub not_important: bool,
    pub indoor: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    pub history: Vec<PerformanceHistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceHistoryEntry {
    pub performance: String,
    pub performance_value: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_speed: Option<f32>,
    pub hand_measured: bool,
    pub location: String,
    pub country_code: String,
    pub date: NaiveDate,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<String>,
}

/// Data extracted from a single `<li>` element (used for both PRs and history entries).
struct ParsedLi {
    event_name: String,
    performance: String,
    performance_value: f32,
    wind_speed: Option<f32>,
    hand_measured: bool,
    location: String,
    country_code: String,
    date: NaiveDate,
    not_important: bool,
    indoor: bool,
    attribute: Option<String>,
}

fn parse_wind(text: &str) -> Option<f32> {
    let re = Regex::new(REGEX_WIND).unwrap();
    re.captures(text).and_then(|cap| {
        cap[1].replace(",", ".").parse::<f32>().ok()
    })
}

fn extract_country_code(html: &str) -> String {
    let re = Regex::new(REGEX_COUNTRY_CODE).unwrap();
    re.captures(html)
        .map(|cap| cap[1].to_string())
        .unwrap_or_default()
}

fn parse_performance_value(text: &str) -> f32 {
    let text = text.trim().trim_end_matches('h');
    if text.is_empty() || text == "DNF" || text == "DNS" || text == "DQ" || text == "NM" || text == "NH" {
        return 0.0;
    }

    let parts: Vec<&str> = text.split(':').collect();
    match parts.len() {
        3 => {
            let hours: f32 = parts[0].parse().unwrap_or(0.0);
            let minutes: f32 = parts[1].parse().unwrap_or(0.0);
            let seconds: f32 = parts[2].replace(",", ".").parse().unwrap_or(0.0);
            hours * 3600.0 + minutes * 60.0 + seconds
        }
        2 => {
            let minutes: f32 = parts[0].parse().unwrap_or(0.0);
            let seconds: f32 = parts[1].replace(",", ".").parse().unwrap_or(0.0);
            minutes * 60.0 + seconds
        }
        _ => text.replace(",", ".").parse().unwrap_or(0.0),
    }
}

fn parse_li(li: &scraper::ElementRef) -> Option<ParsedLi> {
    let onderdeel_sel = Selector::parse(".onderdeel").unwrap();
    let item_title_sel = Selector::parse(".item-title").unwrap();
    let item_footer_sel = Selector::parse(".item-footer").unwrap();
    let item_footer_span_sel = Selector::parse(".item-footer > span").unwrap();
    let result_footer_sel = Selector::parse(".result-footer-details").unwrap();
    let location_sel = Selector::parse(".location").unwrap();
    let badge_sel = Selector::parse(".badge").unwrap();
    let flagicon_sel = Selector::parse("img.flagicon").unwrap();

    // Event name
    let onderdeel = li.select(&onderdeel_sel).next()?;
    let event_name: String = onderdeel
        .text()
        .filter(|t| {
            let trimmed = t.trim();
            !trimmed.is_empty()
                && !trimmed.contains('\n')
                // skip badge text like "indoor"
                && trimmed.len() > 1
        })
        .next()
        .unwrap_or("")
        .trim()
        .to_string();

    // Indoor detection
    let indoor = onderdeel
        .select(&badge_sel)
        .next()
        .map(|b| b.text().any(|t| t.to_lowercase().contains("indoor")))
        .unwrap_or(false);

    // Attribute from footer
    let attribute = onderdeel
        .select(&item_footer_sel)
        .next()
        .and_then(|f| {
            let text = f.text().collect::<String>().trim().to_string();
            if text.is_empty() { None } else { Some(text) }
        });

    // Performance
    let perf_div = li.select(&item_title_sel).next()?;
    let perf_text: String = perf_div
        .text()
        .filter(|t| !t.trim().is_empty())
        .next()
        .unwrap_or("")
        .trim()
        .to_string();

    let hand_measured = perf_text.ends_with('h');
    let performance_value = parse_performance_value(&perf_text);

    // Wind speed: try `.item-footer > span` (history format) then `.result-footer-details` (PR format)
    let wind_speed = perf_div
        .select(&item_footer_span_sel)
        .next()
        .or_else(|| perf_div.select(&result_footer_sel).next())
        .or_else(|| perf_div.select(&item_footer_sel).next())
        .and_then(|el| {
            let text = el.text().collect::<String>();
            let text = text.trim();
            if text == "n/a m/s" || text.is_empty() {
                return None;
            }
            parse_wind(text)
        });

    // Date and location
    let mut date_str = String::new();
    let mut location = String::new();
    let mut country_code = String::new();

    if let Some(loc_div) = li.select(&location_sel).next() {
        date_str = loc_div
            .text()
            .filter(|t| !t.trim().is_empty())
            .next()
            .unwrap_or("")
            .trim()
            .to_string();

        if let Some(footer) = loc_div.select(&result_footer_sel).next() {
            location = footer
                .text()
                .collect::<String>()
                .trim()
                .to_string();

            if let Some(img) = footer.select(&flagicon_sel).next() {
                if let Some(src) = img.value().attr("src") {
                    country_code = extract_country_code(src);
                }
            }
        }
    }

    let not_important = li
        .value()
        .attr("class")
        .map(|c| c.contains("notThatImportant"))
        .unwrap_or(false);

    // The origin prints only a year for some old performances (`1998` instead of
    // `12/09/2015`), and a row can lack a date altogether. Such a row is skipped, the
    // same way `parse_participations` skips options without a `deelnemer_id`: one
    // malformed row must not take down the whole profile route.
    let date = match NaiveDate::parse_from_str(&date_str, "%d/%m/%Y") {
        Ok(date) => date,
        Err(_) => {
            trace!("skipping result row with unparseable date: {:?}", date_str);
            return None;
        }
    };

    Some(ParsedLi {
        event_name,
        performance: perf_text,
        performance_value,
        wind_speed,
        hand_measured,
        location,
        country_code,
        date,
        not_important,
        indoor,
        attribute,
    })
}

fn parse_history_tab(tab: &scraper::ElementRef) -> Vec<PerformanceHistoryEntry> {
    let li_sel = Selector::parse("li").unwrap();
    let mut entries = Vec::new();

    for li in tab.select(&li_sel) {
        if li.value().attr("class").map(|c| c.contains("list-header")).unwrap_or(false) {
            continue;
        }
        if let Some(parsed) = parse_li(&li) {
            entries.push(PerformanceHistoryEntry {
                performance: parsed.performance,
                performance_value: parsed.performance_value,
                wind_speed: parsed.wind_speed,
                hand_measured: parsed.hand_measured,
                location: parsed.location,
                country_code: parsed.country_code,
                date: parsed.date,
                delta: if parsed.event_name.is_empty() { None } else { Some(parsed.event_name) },
            });
        }
    }

    entries
}

/// Parse the mobile athlete records page.
///
/// `athlete_id`, `name`, `club` and `participations` come from the `do=get` page of the same
/// profile (see [`parse_name`], [`crate::components::club`] and [`parse_participations`]);
/// they are passed in so this parser only reads the records page.
///
/// The personal-bests block is parsed at the same strictness level as the participation
/// list: rows whose markup is malformed (e.g. a date that is only a year) are skipped and a
/// missing bests block defaults to an empty list, so the profile — participations included —
/// is still returned when the records page is partially broken.
pub fn parse(
    html: Html,
    athlete_id: u32,
    name: String,
    club: Option<String>,
    participations: Vec<MobileParticipation>,
) -> anyhow::Result<MobileAthleteProfile> {
    let list_sel = Selector::parse("div.list-athlete-results").unwrap();
    let li_sel = Selector::parse("ul > li").unwrap();
    let tab_sel = Selector::parse("div.tabs.graphTabs > div[id^='tab-eventgraph-']").unwrap();

    let mut personal_bests = Vec::new();

    // First div.list-athlete-results contains the PR list. When the records page does not
    // render the block at all, the bests default to empty rather than failing the route.
    if let Some(pr_container) = html.select(&list_sel).next() {
        for li in pr_container.select(&li_sel) {
            if li.value().attr("class").map(|c| c.contains("list-header")).unwrap_or(false) {
                continue;
            }
            if let Some(parsed) = parse_li(&li) {
                personal_bests.push(MobilePersonalBest {
                    event: parsed.event_name,
                    performance: parsed.performance,
                    performance_value: parsed.performance_value,
                    wind_speed: parsed.wind_speed,
                    hand_measured: parsed.hand_measured,
                    location: parsed.location,
                    country_code: parsed.country_code,
                    date: parsed.date,
                    not_important: parsed.not_important,
                    indoor: parsed.indoor,
                    attribute: parsed.attribute,
                    history: Vec::new(),
                });
            }
        }
    }

    // History tabs: div.tabs.graphTabs > div[id^=tab-eventgraph-]
    let tabs: Vec<_> = html.select(&tab_sel).collect();

    // Match each tab to its PR by checking if the PR's performance+date appear in the tab
    let mut tab_idx = 0;
    let mut assigned: std::collections::HashSet<usize> = std::collections::HashSet::new();

    for pb in personal_bests.iter_mut() {
        if tab_idx >= tabs.len() {
            break;
        }

        let history = parse_history_tab(&tabs[tab_idx]);

        // Verify this tab matches this PR
        let matches = history.iter().any(|h| {
            h.performance == pb.performance && h.date == pb.date
        });

        if matches {
            pb.history = history;
            assigned.insert(tab_idx);
            tab_idx += 1;
        } else {
            // Look ahead up to 3 tabs for a match
            let mut found = false;
            for look in tab_idx..std::cmp::min(tab_idx + 3, tabs.len()) {
                if assigned.contains(&look) {
                    continue;
                }
                let look_history = parse_history_tab(&tabs[look]);
                if look_history.iter().any(|h| {
                    h.performance == pb.performance && h.date == pb.date
                }) {
                    pb.history = look_history;
                    assigned.insert(look);
                    if look == tab_idx {
                        tab_idx += 1;
                    }
                    found = true;
                    break;
                }
            }
            if !found {
                trace!("No matching history tab for PR: {} {}", pb.event, pb.performance);
            }
        }
    }

    Ok(MobileAthleteProfile {
        athlete_id,
        name,
        club,
        personal_bests,
        participations,
    })
}

/// Parse the athlete name from the `do=get` mobile endpoint.
pub fn parse_name(html: Html) -> anyhow::Result<String> {
    let title_sel = Selector::parse("h3.no-margin-bottom").unwrap();
    let name = html
        .select(&title_sel)
        .next()
        .map(|el| el.text().collect::<String>().trim().replace("  ", " "))
        .unwrap_or_default();

    if name.is_empty() {
        // Fallback: try .title
        let fallback_sel = Selector::parse(".title").unwrap();
        let name = html
            .select(&fallback_sel)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .ok_or_else(|| anyhow::anyhow!("could not find athlete name in mobile profile"))?;
        Ok(name)
    } else {
        Ok(name)
    }
}

/// Read the athlete's participation list from the `do=get` page of the mobile profile.
///
/// The page carries a `<select name="competitionSelector_…">` whose `<optgroup>`s are years
/// (`label='2026'`) and whose `<option>`s are competitions:
///
/// ```html
/// <option value="deelnemer_id=2789025" data-month="Aug" data-day="01"
///         data-subtitle="Oordegem" data-flag="<img src='…/be.png' …>"
///         >WACT Bronze EA - IFAM Outdoor (Oordegem)</option>
/// ```
///
/// Options whose value is not a `deelnemer_id` (`ranglijst_wedstrijd_id=…&ranglijst_score_koppel_id=…`)
/// are ranking entries without a participation and are skipped. Relay teams appear once, as
/// `/relayteam&do=get&deelnemer_id=…` links in the competition block, and are reported with
/// [`ParticipationKind::Relay`] so a client never maps a team id onto the athlete.
///
/// Every `deelnemer_id` appears at most once, and the list is ordered newest first.
pub fn parse_participations(html: &Html) -> Vec<MobileParticipation> {
    let group_sel = Selector::parse(SELECTOR_PARTICIPATION_GROUPS).unwrap();
    let option_sel = Selector::parse(SELECTOR_OPTION).unwrap();
    let id_re = Regex::new(REGEX_DEELNEMER_ID).unwrap();

    let mut participations: Vec<MobileParticipation> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();

    for group in html.select(&group_sel) {
        let year = group
            .value()
            .attr("label")
            .and_then(|label| label.trim().parse::<i32>().ok());

        for option in group.select(&option_sel) {
            let Some(deelnemer_id) = option
                .value()
                .attr("value")
                .and_then(|value| id_re.captures(value))
                .and_then(|captures| captures[1].parse::<u32>().ok())
            else {
                continue;
            };

            if !seen.insert(deelnemer_id) {
                continue;
            }

            let location = option
                .value()
                .attr("data-subtitle")
                .map(normalize_whitespace)
                .filter(|location| !location.is_empty());
            let country_code = option
                .value()
                .attr("data-flag")
                .map(extract_country_code)
                .filter(|code| !code.is_empty());
            let competition = {
                let name = normalize_whitespace(&option.text().collect::<String>());
                let name = match &location {
                    // The option repeats the location in parentheses: "… (Oordegem)".
                    Some(location) => name
                        .strip_suffix(&format!("({})", location))
                        .map(str::trim_end)
                        .unwrap_or(&name)
                        .to_string(),
                    None => name,
                };
                (!name.is_empty()).then_some(name)
            };

            participations.push(MobileParticipation {
                deelnemer_id,
                kind: ParticipationKind::Individual,
                competition,
                location,
                country_code,
                year,
                month: parse_month(option.value().attr("data-month")),
                day: option
                    .value()
                    .attr("data-day")
                    .and_then(|day| day.trim().parse::<u32>().ok()),
            });
        }
    }

    for relay in parse_relay_participations(html) {
        if seen.insert(relay.deelnemer_id) {
            participations.push(relay);
        }
    }

    // Newest first, like the select; entries without a date (a relay whose block was not
    // rendered) sort last. `sort_by` is stable, so equal dates keep the page's order.
    participations.sort_by(|a, b| date_key(b).cmp(&date_key(a)));
    participations
}

fn date_key(participation: &MobileParticipation) -> (i32, u32, u32) {
    (
        participation.year.unwrap_or(0),
        participation.month.unwrap_or(0),
        participation.day.unwrap_or(0),
    )
}

/// Relay teams the athlete ran in, taken from `/relayteam&do=get&deelnemer_id=…` links.
///
/// The links live inside the competition block the page rendered (`div.competitionContent_…`),
/// so the date and location of that block are the relay's. A link outside such a block is still
/// reported — the id matters — but without competition context.
fn parse_relay_participations(html: &Html) -> Vec<MobileParticipation> {
    let block_sel = Selector::parse(SELECTOR_COMPETITION_BLOCK).unwrap();
    let link_sel = Selector::parse(SELECTOR_RELAY_LINK).unwrap();

    let mut relays: Vec<MobileParticipation> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();

    for block in html.select(&block_sel) {
        let context = relay_block_context(&block);
        for link in block.select(&link_sel) {
            push_relay(&mut relays, &mut seen, &link, &context);
        }
    }

    // Links outside a rendered block: still a relay participation, just without context.
    let empty = RelayContext::default();
    for link in html.select(&link_sel) {
        push_relay(&mut relays, &mut seen, &link, &empty);
    }

    relays
}

fn push_relay(
    relays: &mut Vec<MobileParticipation>,
    seen: &mut HashSet<u32>,
    link: &ElementRef,
    context: &RelayContext,
) {
    let Some(deelnemer_id) = relay_deelnemer_id(link) else {
        return;
    };

    if !seen.insert(deelnemer_id) {
        return;
    }

    relays.push(MobileParticipation {
        deelnemer_id,
        kind: ParticipationKind::Relay,
        competition: context.competition.clone(),
        location: context.location.clone(),
        country_code: None,
        year: context.date.map(|(year, _, _)| year),
        month: context.date.map(|(_, month, _)| month),
        day: context.date.map(|(_, _, day)| day),
    });
}

fn relay_deelnemer_id(link: &ElementRef) -> Option<u32> {
    let href = link.value().attr("href")?;
    if !href.contains("relayteam") {
        return None;
    }

    Regex::new(REGEX_DEELNEMER_ID)
        .unwrap()
        .captures(href)?
        .get(1)?
        .as_str()
        .parse::<u32>()
        .ok()
}

#[derive(Default)]
struct RelayContext {
    competition: Option<String>,
    location: Option<String>,
    /// `(year, month, day)` of the competition.
    date: Option<(i32, u32, u32)>,
}

/// Competition name, location and date of one rendered participation block, read from the
/// `#event_naam` span and the `Datum`/`Locatie` rows.
fn relay_block_context(block: &ElementRef) -> RelayContext {
    let name_sel = Selector::parse(SELECTOR_EVENT_NAME).unwrap();
    let row_sel = Selector::parse(SELECTOR_ROW).unwrap();
    let label_sel = Selector::parse(SELECTOR_ROW_LABEL).unwrap();
    let value_sel = Selector::parse(SELECTOR_ROW_VALUE).unwrap();

    let competition = block
        .select(&name_sel)
        .next()
        .map(|element| normalize_whitespace(&element.text().collect::<String>()))
        .filter(|name| !name.is_empty());

    let mut location = None;
    let mut date = None;

    for row in block.select(&row_sel) {
        let label = row
            .select(&label_sel)
            .next()
            .map(|element| normalize_whitespace(&element.text().collect::<String>()))
            .unwrap_or_default()
            .to_lowercase();
        let value = row
            .select(&value_sel)
            .next()
            .map(|element| normalize_whitespace(&element.text().collect::<String>()))
            .unwrap_or_default();

        match label.as_str() {
            "locatie" if location.is_none() && !value.is_empty() => location = Some(value),
            "datum" if date.is_none() => date = parse_day_month_year(&value),
            _ => {}
        }
    }

    RelayContext {
        competition,
        location,
        date,
    }
}

/// `13 september 2025` / `13 Sep 2025` → `(2025, 9, 13)`.
fn parse_day_month_year(text: &str) -> Option<(i32, u32, u32)> {
    let captures = Regex::new(REGEX_DAY_MONTH_YEAR).unwrap().captures(text)?;
    let day = captures.get(1)?.as_str().parse::<u32>().ok()?;
    let month = parse_month(Some(captures.get(2)?.as_str()))?;
    let year = captures.get(3)?.as_str().parse::<i32>().ok()?;

    (1..=31).contains(&day).then_some((year, month, day))
}

/// `Aug` → `8`. The page is requested with `language=en_GB` and prints English abbreviations;
/// the Dutch spellings are accepted too so a language change cannot silently drop the month.
fn parse_month(name: Option<&str>) -> Option<u32> {
    let name = name?.trim().to_lowercase();
    let abbreviation: String = name.chars().take(3).collect();

    Some(match abbreviation.as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" | "maa" | "mrt" => 3,
        "apr" => 4,
        "may" | "mei" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" | "okt" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    })
}

/// Collapses the template indentation and the newlines the page emits inside option text.
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// Verbatim capture of
    /// `athleteapp.php?page=athlete&do=get&ranglijst_score_koppel_id=870565&language=en_GB&version=1.16`
    /// (146 350 bytes), the page that lists an athlete's participations.
    const ATHLETE_PAGE_870565: &str = include_str!("../../test-data/athlete_page_870565.html");

    /// Minimal records page with an empty personal-best list: the participation list does not
    /// come from the records page, so an empty bests block is all `parse` needs here.
    const EMPTY_RECORDS_PAGE: &str = r#"<div class="list-athlete-results"><ul></ul></div>"#;

    /// Records page whose bests block is malformed: some rows carry only a year as their
    /// date, like the live page of athlete 873878 that used to fail the whole route.
    const MALFORMED_BESTS_PAGE: &str =
        include_str!("../../test-data/athlete_records_malformed_bests.html");

    fn athlete_page() -> Html {
        Html::parse_fragment(ATHLETE_PAGE_870565)
    }

    fn participation(participations: &[MobileParticipation], id: u32) -> &MobileParticipation {
        participations
            .iter()
            .find(|participation| participation.deelnemer_id == id)
            .unwrap_or_else(|| panic!("no participation with deelnemer_id {}", id))
    }

    #[test]
    fn parses_every_participation_of_870565() {
        let participations = parse_participations(&athlete_page());

        // 178 options in the year-grouped select plus 2 relay links = 180 participations,
        // all with a distinct deelnemer_id.
        assert_eq!(participations.len(), 180);

        let ids: HashSet<u32> = participations
            .iter()
            .map(|participation| participation.deelnemer_id)
            .collect();
        assert_eq!(
            ids.len(),
            participations.len(),
            "deelnemer_ids must be unique"
        );
    }

    #[test]
    fn participation_carries_the_competition_details() {
        let participations = parse_participations(&athlete_page());
        let first = participation(&participations, 2789025);

        assert_eq!(first.kind, ParticipationKind::Individual);
        // The option text repeats the location in parentheses; that duplicate is dropped.
        assert_eq!(
            first.competition.as_deref(),
            Some("WACT Bronze EA - IFAM Outdoor")
        );
        assert_eq!(first.location.as_deref(), Some("Oordegem"));
        assert_eq!(first.country_code.as_deref(), Some("be"));
        assert_eq!(
            (first.year, first.month, first.day),
            (Some(2026), Some(8), Some(1))
        );
    }

    #[test]
    fn participations_are_ordered_newest_first() {
        let participations = parse_participations(&athlete_page());

        assert_eq!(participations[0].deelnemer_id, 2789025);
        assert_eq!(participations[0].year, Some(2026));

        let years: Vec<i32> = participations.iter().filter_map(|p| p.year).collect();
        assert!(
            years.windows(2).all(|window| window[0] >= window[1]),
            "years must not increase: {:?}",
            years
        );
    }

    #[test]
    fn relay_teams_are_marked_and_never_counted_as_the_athlete() {
        let participations = parse_participations(&athlete_page());
        let relay = participation(&participations, 2476307);

        assert_eq!(relay.kind, ParticipationKind::Relay);
        // The link lives in the competition block the page rendered, which supplies the context.
        assert_eq!(
            relay.competition.as_deref(),
            Some("Brabantse Kampioenschappen voor Pupillen Teams")
        );
        assert_eq!(relay.location.as_deref(), Some("Vught"));
        assert_eq!(
            (relay.year, relay.month, relay.day),
            (Some(2025), Some(9), Some(13))
        );
        assert_eq!(relay.country_code, None);

        assert_eq!(
            participations
                .iter()
                .filter(|participation| participation.kind == ParticipationKind::Relay)
                .count(),
            2
        );
    }

    #[test]
    fn ranking_entries_without_a_deelnemer_id_are_skipped() {
        let html = Html::parse_fragment(
            r#"<select name="competitionSelector_abc">
                 <optgroup label='2026'>
                   <option value="deelnemer_id=1" data-month="Aug" data-day="01"
                           data-subtitle="Utrecht">Zomerwedstrijd (Utrecht)</option>
                   <option value="ranglijst_wedstrijd_id=462688&amp;ranglijst_score_koppel_id=870565"
                           data-month="Jul" data-day="11" data-subtitle="Bulle">Meeting (Bulle)</option>
                   <option value="deelnemer_id=1" data-month="Jan" data-day="09"
                           data-subtitle="Utrecht">Zomerwedstrijd (Utrecht)</option>
                 </optgroup>
               </select>"#,
        );

        let participations = parse_participations(&html);

        assert_eq!(participations.len(), 1, "{:?}", participations);
        assert_eq!(participations[0].deelnemer_id, 1);
        assert_eq!(participations[0].month, Some(8));
    }

    #[test]
    fn relay_link_outside_a_rendered_block_is_still_reported() {
        let html = Html::parse_fragment(
            r#"<div class="team"><a href="/relayteam&amp;do=get&amp;deelnemer_id=42" class="link">Team 7</a></div>"#,
        );

        let participations = parse_participations(&html);

        assert_eq!(participations.len(), 1);
        assert_eq!(participations[0].deelnemer_id, 42);
        assert_eq!(participations[0].kind, ParticipationKind::Relay);
        assert_eq!(participations[0].competition, None);
    }

    #[test]
    fn profile_payload_carries_the_participation_list() {
        let athlete_page = athlete_page();
        let name = parse_name(athlete_page.clone()).unwrap();
        let club = crate::components::club::parse(&athlete_page);
        let participations = parse_participations(&athlete_page);

        let profile = parse(
            Html::parse_fragment(EMPTY_RECORDS_PAGE),
            870565,
            name,
            club,
            participations,
        )
        .unwrap();

        assert_eq!(profile.athlete_id, 870565);
        assert_eq!(profile.name, "Isabel Van den Berg");
        assert!(profile.personal_bests.is_empty());
        assert_eq!(profile.participations.len(), 180);

        let json: Value = serde_json::to_value(&profile).unwrap();
        assert_eq!(json["athlete_id"], json!(870565));
        assert_eq!(json["club"], json!("Phanos"));
        assert_eq!(json["participations"].as_array().unwrap().len(), 180);
        assert_eq!(json["participations"][0]["kind"], json!("individual"));
        assert_eq!(json["participations"][0]["deelnemer_id"], json!(2789025));
        assert_eq!(json["participations"][0]["month"], json!(8));
        assert_eq!(json["participations"][0]["country_code"], json!("be"));
    }

    #[test]
    fn malformed_bests_rows_are_skipped() {
        let profile = parse(
            Html::parse_fragment(MALFORMED_BESTS_PAGE),
            873878,
            "Some Athlete".to_string(),
            None,
            Vec::new(),
        )
        .unwrap();

        // The year-only row (`1998`) is skipped; the well-formed row survives.
        assert_eq!(profile.personal_bests.len(), 1, "{:?}", profile.personal_bests);
        let best = &profile.personal_bests[0];
        assert_eq!(best.event, "100 metres");
        assert_eq!(best.performance, "15.22");
        assert_eq!(best.date, NaiveDate::from_ymd_opt(2015, 9, 12).unwrap());
        assert_eq!(best.location, "Soest");
        assert_eq!(best.country_code, "nl");
        assert_eq!(best.wind_speed, Some(0.5));

        // The history tab repeats the malformed row; it is skipped there too.
        assert_eq!(best.history.len(), 1, "{:?}", best.history);
        assert_eq!(best.history[0].performance, "15.22");
        assert_eq!(
            best.history[0].date,
            NaiveDate::from_ymd_opt(2015, 9, 12).unwrap()
        );
    }

    #[test]
    fn malformed_bests_block_still_yields_participations() {
        // The issue scenario: the records page of one athlete is malformed, and the
        // profile route must still answer with the participation list from the `do=get`
        // page instead of failing.
        let athlete_page = athlete_page();
        let name = parse_name(athlete_page.clone()).unwrap();
        let club = crate::components::club::parse(&athlete_page);
        let participations = parse_participations(&athlete_page);

        let profile = parse(
            Html::parse_fragment(MALFORMED_BESTS_PAGE),
            873878,
            name,
            club,
            participations,
        )
        .unwrap();

        assert_eq!(profile.participations.len(), 180);
        assert_eq!(profile.personal_bests.len(), 1);
    }

    #[test]
    fn missing_bests_block_defaults_to_empty() {
        // A records page that does not render the bests block at all must not fail the
        // route either: the bests default to empty and the participations are returned.
        let athlete_page = athlete_page();
        let name = parse_name(athlete_page.clone()).unwrap();
        let club = crate::components::club::parse(&athlete_page);
        let participations = parse_participations(&athlete_page);

        let profile = parse(
            Html::parse_fragment("<div class=\"page-content\">no results here</div>"),
            873878,
            name,
            club,
            participations,
        )
        .unwrap();

        assert!(profile.personal_bests.is_empty());
        assert_eq!(profile.participations.len(), 180);
    }

    #[test]
    fn profile_page_carries_the_athletes_club() {
        // The fixture carries two club-like values: the athlete-level `Club` rows
        // ("Phanos", in the summary block and the bio tab) and the `Vereniging` row of the
        // rendered competition block ("AV Generaal Michaelis"), which is the club for that
        // one participation. Only the athlete-level club may be reported.
        let club = crate::components::club::parse(&athlete_page());

        assert_eq!(club.as_deref(), Some("Phanos"));
    }

    #[test]
    fn parses_the_dutch_and_english_date_forms_of_a_competition_block() {
        assert_eq!(
            parse_day_month_year("Zaterdag 13 september 2025"),
            Some((2025, 9, 13))
        );
        assert_eq!(parse_day_month_year("13 Sep 2025"), Some((2025, 9, 13)));
        assert_eq!(
            parse_day_month_year("zondag 1 maart 2026"),
            Some((2026, 3, 1))
        );
        assert_eq!(parse_day_month_year("no date here"), None);
    }
}
