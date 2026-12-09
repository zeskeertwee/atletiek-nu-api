//! Parser for the mobile per-event results endpoint:
//! `athleteapp.php?page=event&do=results&event_id=<event_id>[&onderdeel_id=<onderdeel_id>]`
//!
//! This is the only route that returns a whole field per event without Cloudflare
//! Turnstile: the web page `/wedstrijd/uitslagenonderdeel/<event_id>/<slug>/` answers
//! `403` with a challenge interstitial, while this action answers `200`.
//!
//! Without `onderdeel_id` the origin renders every result table of the competition
//! (457 rows for event 39688); with `&onderdeel_id=<global discipline id>` it narrows
//! down to one discipline (43 rows for 39688 + 12 = 100 m, in two sections: women,
//! `data-chip="rl351707"`, and men, `data-chip="rl351708"`). The id is global — 12 is
//! 100 m and 49 pole vault in every competition seen —
//! and it is also spelled out in the list class:
//! `startlist-athlete-list_<event_id>_<section_id>_<onderdeel_id>`. `language`,
//! `version` and `improvePerformance` are byte-identical no-ops on this action.
//!
//! **The request must carry a browser User-Agent.** Without one the origin strips the
//! mark text node out of every `div.result` and leaves only the wind and points
//! footers, so the same page parses into 457 rows that are all `no_mark`.
//! `crate::send_request` sends a Firefox UA, which is why the fetcher in this crate
//! never sees that shape.
//!
//! Markup, top to bottom:
//!
//! ```text
//! div.page-content.page-event-startlist        [data-event_id]           -> event_id
//!   div.startlist-sectie                       [data-chip="rl<s>"]       -> section_id = s
//!     div.startgroep-kop > span                (header text)             -> section (+ discipline)
//!     div.startlist-athlete-list_<e>_<s>_<o>   (the ids live here)       -> <s> as the fallback
//!       ul > li[data-deelnemer]                (li.list-header is the header row)
//! ```
//!
//! The section is an output of its own, next to the discipline. A section is one block of
//! gender × age category, and every section numbers its own places from 1, so a payload
//! that mixes sections (a filter on a discipline does exactly that: 39688 + 12 is 21
//! women's rows and 22 men's rows, both starting at place 1) cannot be grouped without
//! it. `section_id` is the origin's id of that block (`351707`, `351708` in that fixture)
//! and `section` is its header wording. Note that the header is *not* the discipline: on
//! a filtered page it names the section alone (`"U20/U18 Vrouwen"`), so the discipline
//! then has to come from the list class or `DISCIPLINES`, while on an unfiltered page it
//! repeats the discipline behind a separator (`"U20/U18 Vrouwen · 100 metres"`), and only
//! the part behind the last separator is the discipline. The section keeps the header
//! line whole; stripping the discipline out of it is what `discipline_from_header` does
//! for the `discipline` output.
//!
//! A row holds `div.position` (empty for every row that did not finish), `div.result`
//! (the mark as its *leading text node*, followed by `div.item-footer` = wind and
//! `div.item-footer.points` = points), `div.item-title` (name, then
//! `div.item-footer.result-footer-details` = team, club or country), `span.bibnumber`,
//! `img.flagicon` and `div.recordMark` (PB / SB / =PB). Vertical-jump attempts sit in
//! `div.result-attempt.result-attempt-highjump` next to — not inside — `div.result`;
//! this parser does not expose them.
//!
//! Three properties of the markup shape this parser:
//!
//! * `div.result` has to be read as its leading text node. `ElementRef::text()` merges
//!   the nested footers into `"12.11-0.3 m/s850 ptn"`, and a regex over the whole cell
//!   stops at the wind footer and loses the points.
//! * statuses are literal text in the mark cell (`DNS`, `DNF`, `NM` for no mark), and an
//!   empty cell is a no mark as well. No sentinel numbers (-2, -3, 9999996..9999998)
//!   occur on this route, but a negative or `>= 9999996` value is never passed on as a
//!   number: it becomes `value: None` with status [`EventResultStatus::NoMark`], and the
//!   text itself stays in `raw_result`.
//! * `athlete_id` is simply not on this page (0 `koppel` / `ranglijst` occurrences in
//!   seven dumps). It is always `None`, never `0`; the join from `participant_id` to the
//!   global athlete id is one hop away, in [`crate::get_athlete_by_participant`].
//!
//! Numbers are printed with a dot, never a comma, and sub-minute marks are bare decimals
//! (`12.11`, `1.75`), while times from one minute up are `m:ss.cc` (`2:15.98`). This
//! parser accepts a comma as well, because the web family renders it that way, and
//! converts `m:ss.cc` (and `h:mm:ss.cc`) into seconds, so `value` is a plain number in
//! the unit that `unit` names. `unit` itself is never printed: it is derived from the
//! discipline id of the list the row belongs to (`DISCIPLINES`), with a `:` in the raw
//! mark as the fallback for ids that are not in the table yet.
//!
//! `is_hand_measured` is a trailing `h` on the mark (defensive: not observed on this
//! route). `is_indoor` is always `false`: this markup carries no indoor marker at all —
//! the desktop page does, this one does not, so there is nothing to read.

use std::collections::BTreeSet;

use anyhow::{bail, Context};
use log::warn;
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use serde::{Deserialize, Serialize};

/// The sheet wrapper; its `data-event_id` says which competition the rows belong to.
const SELECTOR_PAGE: &str = "div.page-content.page-event-startlist";
const ATTR_EVENT_ID: &str = "data-event_id";

/// One block per section (gender × age category). On an unfiltered page its header
/// repeats the discipline (`"U20/U18 Vrouwen · 100 metres"`); on a filtered page it
/// only names the section, so the discipline then comes from `DISCIPLINES`.
const CLASS_SECTION: &str = "startlist-sectie";
const SELECTOR_SECTION_TITLE: &str = "div.startgroep-kop > span";
/// The section's own id on the origin (`data-chip="rl351707"` is section `351707`).
const ATTR_SECTION_CHIP: &str = "data-chip";
/// The results sheets prefix a chip with `rl`; other page families use other prefixes.
const SECTION_CHIP_PREFIX: &str = "rl";

/// The list a row sits in; its class carries `<event_id>_<section_id>_<onderdeel_id>`.
const CLASS_LIST: &str = "startlist-athlete-list";
const REGEX_LIST_CLASS: &str = r"startlist-athlete-list_(\d+)_(\d+)_(\d+)";

/// `li.list-header` is skipped by this selector: it has no `data-deelnemer` attribute.
const SELECTOR_ROW: &str = "li[data-deelnemer]";
const ATTR_PARTICIPANT_ID: &str = "data-deelnemer";

const SELECTOR_POSITION: &str = "div.position";
const SELECTOR_RESULT: &str = "div.result";
/// Only the two footers that are direct children of `div.result` are wind and points;
/// `div.item-footer.result-footer-details` elsewhere in the row is the team, not wind.
const SELECTOR_RESULT_FOOTER: &str = ":scope > div.item-footer";
const CLASS_POINTS: &str = "points";

/// `"850 ptn"`, `"0 ptn"`; the number is what matters, the label depends on the language.
const REGEX_POINTS: &str = r"(\d+)";
/// `"-0.3 m/s"`, `"+0.0 m/s"`; a footer without a number (`"-"`, `"NWI"`) is no wind.
const REGEX_WIND: &str = r"([+-]?\d+(?:[.,]\d+)?)";

/// Separators the origin may put between the section name and the discipline name.
const DISCIPLINE_SEPARATORS: [char; 3] = ['·', '•', '|'];

/// The crate's old parsers leaked these as results. Anything negative or at least this
/// large is treated as "no value", never as a measurement.
const SENTINEL_THRESHOLD: f32 = 9_999_996.0;

/// The result sheet of one competition, optionally narrowed to one discipline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventResultsMobile {
    /// The competition the rows belong to, as requested and as `data-event_id` confirms.
    pub event_id: u32,
    /// Echo of the request: set when the request filtered on a discipline. The rows are
    /// checked against it — a page that hands back other disciplines is refused instead
    /// of being passed off as one discipline.
    pub onderdeel_id: Option<u32>,
    /// The best discipline label the page offers: the header's own wording on an
    /// unfiltered page, `DISCIPLINES` when the header only names the section, and
    /// `None` when the payload mixes disciplines (or has no rows at all). The label
    /// round-trips through [`onderdeel_id_for_discipline`].
    pub discipline: Option<String>,
    /// The rows in document order: section by section, list by list, top to bottom.
    /// Every row names the section it came from in [`EventResultRow::section`] and
    /// [`EventResultRow::section_id`], because places restart at 1 in every section of a
    /// payload that mixes them.
    pub rows: Vec<EventResultRow>,
}

/// One participant in one result table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventResultRow {
    /// Finishing place, from `div.position`. `None` for every row that did not finish
    /// (the origin leaves the cell empty), and for place cells that are not numbers.
    pub position: Option<u16>,
    /// The per-competition participant id (`deelnemer_id`) from `li[data-deelnemer]`,
    /// which is the key [`crate::get_athlete_by_participant`] accepts.
    pub participant_id: Option<u32>,
    /// The global athlete id (`ranglijst_score_koppel_id`). Always `None` here: this page
    /// does not carry it, and a fabricated `0` would be a wrong id. Resolve it per
    /// participant with [`crate::get_athlete_by_participant`].
    pub athlete_id: Option<u32>,
    /// The section (gender × age category) the row belongs to, as its own header prints
    /// it: `"U20/U18 Vrouwen"`, `"U20/U18 Mannen"`. Every section numbers its places from
    /// 1, so this is the key that groups the rows of a payload that mixes sections.
    /// `None` for a row that sits in no `div.startlist-sectie` at all.
    ///
    /// A section is not a discipline. On a filtered page the header names the section
    /// alone (`"U20/U18 Vrouwen"`); on an unfiltered page it repeats the discipline behind
    /// a separator (`"U20/U18 Vrouwen · 100 metres"`), and only the part behind the last
    /// separator is the discipline. This field keeps the header line whole.
    pub section: Option<String>,
    /// The origin's id of that same section, from
    /// `div.startlist-sectie[data-chip="rl351707"]` → `351707` (the `rl` prefix is
    /// stripped, the rest has to be a number). When a section element carries no
    /// `data-chip`, the second capture group of the enclosing list class
    /// (`startlist-athlete-list_<event_id>_<section_id>_<onderdeel_id>`) stands in.
    /// `None` when neither is there — a bare row, or a list in no section.
    pub section_id: Option<u32>,
    /// The mark exactly as the page printed it (`"12.11"`, `"2:15.98"`, `"1.75"`,
    /// `"12.11h"`, `"DNS"`, `"NM"`), or `None` when the cell is empty.
    pub raw_result: Option<String>,
    /// The mark as a number, in the unit that `unit` names (`2:15.98` becomes `135.98`).
    /// `None` for every status row, for an empty cell, for text that is not a mark and
    /// for a sentinel value.
    pub value: Option<f32>,
    /// `"s"`, `"m"`, or `None` when the discipline is unknown and the mark gives no clue.
    pub unit: Option<String>,
    /// Wind reading in m/s as printed (`-0.3`), including on rows without a mark.
    pub wind_speed: Option<f32>,
    /// What the mark cell says.
    pub status: EventResultStatus,
    /// The points footer (`"850 ptn"`), `Some(0)` when the page prints `0 ptn`.
    pub points: Option<u32>,
    /// A trailing `h` on the mark means hand-timed. Not observed on this route; kept so
    /// that a hand-timed competition does not have to be special-cased later.
    pub is_hand_measured: bool,
    /// Always `false`: this markup has no indoor marker (the desktop pages have one).
    pub is_indoor: bool,
}

/// What the mark cell says, as one of the five states this crate exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventResultStatus {
    /// A mark was read.
    Finished,
    /// `DNF` in the mark cell.
    Dnf,
    /// `DNS` in the mark cell.
    Dns,
    /// `DQ` / `DSQ` in the mark cell (not observed, mapped defensively).
    Dq,
    /// `NM`, an empty mark cell, or a mark this parser refuses to turn into a number.
    NoMark,
}

/// One discipline id (`onderdeel_id`) with the label the origin renders for it and the
/// unit of its marks.
///
/// The table is incomplete by nature — it only holds the ids seen so far, and the origin
/// keeps adding ids. An unknown id is not fatal: the unit then falls back to the shape of
/// the mark, and `discipline` stays `None` when no header names it either.
struct Discipline {
    id: u32,
    /// The label the origin itself prints in a section header.
    label: &'static str,
    /// Compact spellings a client sends (`"100m"`); matched after normalisation, so
    /// casing, spaces and punctuation do not matter.
    aliases: &'static [&'static str],
    /// The unit of this discipline's marks; `None` for a pseudo discipline.
    unit: Option<&'static str>,
}

const DISCIPLINES: &[Discipline] = &[
    Discipline { id: 1, label: "Long jump", aliases: &["lj"], unit: Some("m") },
    Discipline { id: 2, label: "Shot put", aliases: &[], unit: Some("m") },
    Discipline { id: 6, label: "800 metres", aliases: &["800m"], unit: Some("s") },
    Discipline { id: 12, label: "100 metres", aliases: &["100m"], unit: Some("s") },
    Discipline { id: 13, label: "High jump", aliases: &["hj"], unit: Some("m") },
    Discipline { id: 39, label: "Javelin throw", aliases: &["javelin"], unit: Some("m") },
    Discipline {
        id: 45,
        label: "4 x 400 metres",
        aliases: &["4x400m", "4x400metres"],
        unit: Some("s"),
    },
    Discipline { id: 49, label: "Pole vault", aliases: &[], unit: Some("m") },
    Discipline { id: 52, label: "200 metres", aliases: &["200m"], unit: Some("s") },
    Discipline { id: 62, label: "3000 metres", aliases: &["3000m"], unit: Some("s") },
    Discipline { id: 72, label: "Discus throw", aliases: &["discus"], unit: Some("m") },
    Discipline { id: 79, label: "Triple Jump", aliases: &["tj"], unit: Some("m") },
    Discipline { id: 80, label: "Hammer throw", aliases: &["hammer"], unit: Some("m") },
    Discipline {
        id: 155,
        label: "400 metres hurdles (76cm)",
        aliases: &["400mhurdles76cm"],
        unit: Some("s"),
    },
    Discipline {
        id: 156,
        label: "400 metres hurdles (84cm)",
        aliases: &["400mhurdles84cm"],
        unit: Some("s"),
    },
    Discipline {
        id: 157,
        label: "400 metres hurdles (91cm)",
        aliases: &["400mhurdles91cm"],
        unit: Some("s"),
    },
    // The "reserve athlete" bucket: rows land here without a result, so it has no unit.
    Discipline { id: 2734, label: "Reserve atleet", aliases: &[], unit: None },
];

/// The discipline id for a discipline name, case-, space- and punctuation-insensitively:
/// `"100m"` and `"100 metres"` both give `Some(12)`, `"Pole vault"` gives `Some(49)`.
///
/// A full section header (`"U20/U18 Mannen · Pole vault"`) is accepted as well: only the
/// part behind the last separator names the discipline.
///
/// Returns `None` for a name the table does not know, and for a name that fits more than
/// one id (nothing in `DISCIPLINES` does today; the hurdle heights need their height to
/// be named, `"400 metres hurdles (91cm)"` gives `157` while the bare `"400 metres
/// hurdles"` gives `None` because 155, 156 and 157 all fit it).
pub fn onderdeel_id_for_discipline(name: &str) -> Option<u32> {
    let needle = normalize_discipline_name(name);

    if needle.is_empty() {
        return None;
    }

    let mut matches = DISCIPLINES
        .iter()
        .filter(|discipline| {
            normalize_discipline_name(discipline.label) == needle
                || discipline
                    .aliases
                    .iter()
                    .any(|alias| normalize_discipline_name(alias) == needle)
        })
        .map(|discipline| discipline.id);

    let first = matches.next()?;

    if matches.next().is_some() {
        return None;
    }

    Some(first)
}

/// Reads a whole result sheet: the page wrapper, then every row the page carries.
///
/// `event_id` is checked against `data-event_id` whenever the page carries one, and
/// `onderdeel_id` — when given — is checked against the discipline id of every row's
/// list, so a page that ignores the filter is refused instead of being returned as if it
/// were one discipline. A bare row (no page wrapper, no list) is accepted, which is what
/// the row fixtures are; it then takes its unit from `onderdeel_id`.
///
/// Every row keeps the section it came from ([`EventResultRow::section`] and
/// [`EventResultRow::section_id`]), because a payload may hold several sections and each
/// of them numbers its places from 1.
pub fn parse(
    html: Html,
    event_id: u32,
    onderdeel_id: Option<u32>,
) -> anyhow::Result<EventResultsMobile> {
    let markup = Markup::new();

    let page = html.select(&markup.page).next();
    if let Some(page) = page {
        verify_event_id(page, event_id)?;
    }

    let mut rows = Vec::new();
    let mut labels: BTreeSet<String> = BTreeSet::new();

    for row in html.select(&markup.row) {
        let context = row_context(row, &markup);

        if let (Some(requested), Some(found)) = (onderdeel_id, context.onderdeel_id) {
            if requested != found {
                bail!(
                    "the results page for event_id {} returned rows for onderdeel_id {} \
                     while onderdeel_id {} was requested: the origin ignored the filter",
                    event_id,
                    found,
                    requested
                );
            }
        }

        // A row that sits in no list can still be parsed; it then borrows the discipline
        // from the request, which is all a bare row fixture carries.
        let discipline_id = context.onderdeel_id.or(onderdeel_id);

        if let Some(label) = context
            .label
            .clone()
            .or_else(|| discipline_id.and_then(label_for_onderdeel_id))
        {
            labels.insert(label);
        }

        rows.push(parse_row(row, &markup, &context, discipline_id)?);
    }

    if rows.is_empty() && page.is_none() {
        bail!(
            "no result table found for event_id {}: the page has neither a \
             div.page-content.page-event-startlist wrapper nor any li[data-deelnemer] row",
            event_id
        );
    }

    // `onderdeel_id` is scoped to one competition (39688 calls the 100 m `12`, another
    // competition numbers the same discipline `4880`), so a filter that matches no table at
    // all is a wrong id — an empty field would look like "nobody competed".
    if let Some(requested) = onderdeel_id {
        if rows.is_empty() {
            bail!(
                "event_id {} has no result table for onderdeel_id {}: the ids are scoped to \
                 one competition, so this id belongs to a different one",
                event_id,
                requested
            );
        }
    }

    // More than one label means the payload mixes disciplines, and then the page does not
    // name a single discipline at all.
    let discipline = match labels.len() {
        1 => labels.into_iter().next(),
        _ => None,
    };

    Ok(EventResultsMobile {
        event_id,
        onderdeel_id,
        discipline,
        rows,
    })
}

/// What the wrappers around one row provide: the list names the discipline id, the
/// section names the section (and, on an unfiltered page, the discipline as well).
struct RowContext {
    onderdeel_id: Option<u32>,
    label: Option<String>,
    section: Option<String>,
    section_id: Option<u32>,
}

/// Walks up from a row: the innermost `div.startlist-athlete-list` names the discipline
/// id, the enclosing `div.startlist-sectie` names the section and — on an unfiltered
/// page — the discipline.
fn row_context(row: ElementRef<'_>, markup: &Markup) -> RowContext {
    let mut onderdeel_id = None;
    // The list class spells the section out as its second capture group; it is only a
    // fallback for a section element that carries no `data-chip`.
    let mut section_id_from_list = None;
    let mut label = None;
    let mut section = None;
    let mut section_id = None;
    let mut seen_list = false;
    let mut seen_section = false;

    for ancestor in row.ancestors() {
        let Some(element) = ancestor.value().as_element() else {
            continue;
        };

        if !seen_list && element.classes().any(|class| class == CLASS_LIST) {
            seen_list = true;
            let captures = element
                .attr("class")
                .and_then(|classes| markup.list_class.captures(classes));

            onderdeel_id = captures
                .as_ref()
                .and_then(|captures| captures.get(3))
                .and_then(|id| id.as_str().parse::<u32>().ok());
            section_id_from_list = captures
                .as_ref()
                .and_then(|captures| captures.get(2))
                .and_then(|id| id.as_str().parse::<u32>().ok());
        }

        if !seen_section && element.classes().any(|class| class == CLASS_SECTION) {
            seen_section = true;

            if let Some(section_element) = ElementRef::wrap(ancestor) {
                // The header is read whole and normalised here, before the discipline is
                // split off: the section output is the header line, the discipline output
                // is only its tail.
                let header = section_element
                    .select(&markup.section_title)
                    .next()
                    .map(|title| normalize_whitespace(&title.text().collect::<String>()))
                    .unwrap_or_default();

                if !header.is_empty() {
                    section = Some(header.clone());
                }

                label = discipline_from_header(&header);
                section_id = section_element
                    .value()
                    .attr(ATTR_SECTION_CHIP)
                    .and_then(section_id_from_chip)
                    .or(section_id_from_list);
            }
        }

        if seen_list && seen_section {
            break;
        }
    }

    RowContext {
        onderdeel_id,
        label,
        section,
        section_id,
    }
}

/// The section id in a `data-chip` attribute: `"rl351707"` is `351707`. A chip without
/// the `rl` prefix is accepted as well; anything that is not a number is `None`, and then
/// the list class provides the id.
fn section_id_from_chip(chip: &str) -> Option<u32> {
    let chip = chip.trim();
    let digits = chip.strip_prefix(SECTION_CHIP_PREFIX).unwrap_or(chip);

    digits.parse::<u32>().ok()
}

/// Reads one row. Rows without a usable participant id are an error, because that id is
/// the reason this route exists; every other cell degrades to `None` instead of failing
/// the whole event over one odd cell.
///
/// `context` is the row's surroundings — its section, and the list it sits in;
/// `discipline_id` is already resolved (the row's own list first, the request second) and
/// only decides the unit.
fn parse_row(
    row: ElementRef<'_>,
    markup: &Markup,
    context: &RowContext,
    discipline_id: Option<u32>,
) -> anyhow::Result<EventResultRow> {
    let participant_id = row
        .value()
        .attr(ATTR_PARTICIPANT_ID)
        .map(|raw| {
            raw.trim().parse::<u32>().with_context(|| {
                format!(
                    "li[{}] on the results page is not a participant id: {:?}",
                    ATTR_PARTICIPANT_ID, raw
                )
            })
        })
        .transpose()?;

    let position = row.select(&markup.position).next().and_then(|cell| {
        let text = normalize_whitespace(&cell.text().collect::<String>());

        if text.is_empty() {
            return None;
        }

        match text.parse::<u16>() {
            Ok(position) => Some(position),
            Err(_) => {
                warn!(
                    "results page shows {:?} in the place cell of participant {:?}; reporting no position",
                    text, participant_id
                );

                None
            }
        }
    });

    let result = row.select(&markup.result).next();
    let raw_result = result
        .and_then(leading_text)
        .map(|text| normalize_whitespace(&text))
        .filter(|text| !text.is_empty());

    let mut wind_speed = None;
    let mut points = None;

    if let Some(result) = result {
        for footer in result.select(&markup.result_footer) {
            let text = normalize_whitespace(&footer.text().collect::<String>());

            if footer.value().classes().any(|class| class == CLASS_POINTS) {
                points = markup
                    .points
                    .captures(&text)
                    .and_then(|captures| captures.get(1))
                    .and_then(|amount| amount.as_str().parse::<u32>().ok());
            } else if wind_speed.is_none() {
                wind_speed = markup
                    .wind
                    .captures(&text)
                    .and_then(|captures| captures.get(1))
                    .and_then(|speed| parse_decimal(speed.as_str()));
            }
        }
    }

    let classified = classify_result(raw_result.as_deref());
    let unit = unit_for_row(discipline_id, raw_result.as_deref());

    Ok(EventResultRow {
        position,
        participant_id,
        athlete_id: None,
        section: context.section.clone(),
        section_id: context.section_id,
        raw_result,
        value: classified.value,
        unit: unit.map(str::to_string),
        wind_speed,
        status: classified.status,
        points,
        is_hand_measured: classified.hand_measured,
        is_indoor: false,
    })
}

/// The mark cell, once classified.
struct ClassifiedResult {
    value: Option<f32>,
    status: EventResultStatus,
    hand_measured: bool,
}

/// Turns the text of a mark cell into a value plus a status.
///
/// The status words are compared case-insensitively and stand alone in the cell. Anything
/// else has to be a mark; a mark that parses to a sentinel, or that does not parse at all,
/// comes back as [`EventResultStatus::NoMark`] with `value: None` and the text untouched
/// in `raw_result`, so nothing is silently turned into a number.
fn classify_result(raw: Option<&str>) -> ClassifiedResult {
    let no_mark = ClassifiedResult {
        value: None,
        status: EventResultStatus::NoMark,
        hand_measured: false,
    };

    let Some(raw) = raw else {
        return no_mark;
    };

    let text = raw.trim();

    if text.is_empty() {
        return no_mark;
    }

    let status = match text.to_uppercase().as_str() {
        "DNS" => Some(EventResultStatus::Dns),
        "DNF" => Some(EventResultStatus::Dnf),
        "NM" => Some(EventResultStatus::NoMark),
        "DQ" | "DSQ" | "DISQ" | "DISQ." | "DISQUALIFIED" => Some(EventResultStatus::Dq),
        _ => None,
    };

    if let Some(status) = status {
        return ClassifiedResult {
            value: None,
            status,
            hand_measured: false,
        };
    }

    // A trailing "h" marks a hand-timed result. Not seen on this route, but harmless here.
    let (number, hand_measured) = match text.strip_suffix('h').or_else(|| text.strip_suffix('H')) {
        Some(rest) => (rest.trim(), true),
        None => (text, false),
    };

    match parse_measurement(number) {
        Some(value) if is_sentinel(value) => {
            warn!(
                "results page shows the sentinel mark {:?}; reporting it as a no mark instead of a number",
                text
            );

            no_mark
        }
        Some(value) => ClassifiedResult {
            value: Some(value),
            status: EventResultStatus::Finished,
            hand_measured,
        },
        None => {
            warn!(
                "results page shows the unrecognised result text {:?}; reporting it as a no mark",
                text
            );

            no_mark
        }
    }
}

/// `"12.11"` or `"1,75"` as a plain number, `"2:15.98"` and `"1:02:03.4"` as seconds.
fn parse_measurement(text: &str) -> Option<f32> {
    if text.contains(':') {
        parse_time(text)
    } else {
        parse_decimal(text)
    }
}

/// A dotted (or, defensively, comma) decimal.
fn parse_decimal(text: &str) -> Option<f32> {
    text.trim().replace(',', ".").parse::<f32>().ok()
}

/// `m:ss.cc` and `h:mm:ss.cc` in seconds: `"2:15.98"` is `135.98`.
fn parse_time(text: &str) -> Option<f32> {
    let mut total: f32 = 0.0;

    for part in text.trim().split(':') {
        let part = parse_decimal(part)?;
        total = total * 60.0 + part;
    }

    Some(total)
}

/// The values the older parsers leaked as measurements.
fn is_sentinel(value: f32) -> bool {
    value < 0.0 || value >= SENTINEL_THRESHOLD
}

/// The unit of a row: the discipline's own unit when the id is known, otherwise a `:` in
/// the mark is the only hint the page gives.
fn unit_for_row(discipline_id: Option<u32>, raw_result: Option<&str>) -> Option<&'static str> {
    if let Some(unit) = discipline_id.and_then(unit_for_onderdeel_id) {
        return Some(unit);
    }

    raw_result
        .filter(|raw| raw.contains(':'))
        .map(|_| "s")
}

fn unit_for_onderdeel_id(onderdeel_id: u32) -> Option<&'static str> {
    DISCIPLINES
        .iter()
        .find(|discipline| discipline.id == onderdeel_id)
        .and_then(|discipline| discipline.unit)
}

fn label_for_onderdeel_id(onderdeel_id: u32) -> Option<String> {
    DISCIPLINES
        .iter()
        .find(|discipline| discipline.id == onderdeel_id)
        .map(|discipline| discipline.label.to_string())
}

/// Only the part behind the last separator of a section header names the discipline:
/// `"U20/U18 Vrouwen · 100 metres"` gives `Some("100 metres")`, while the filtered page's
/// `"U20/U18 Vrouwen"` gives `None` — that is a section name, not a discipline.
fn discipline_from_header(header: &str) -> Option<String> {
    let (_, discipline) =
        header.rsplit_once(|character| DISCIPLINE_SEPARATORS.contains(&character))?;
    let discipline = normalize_whitespace(discipline);

    if discipline.is_empty() {
        None
    } else {
        Some(discipline)
    }
}

/// Case-, space- and punctuation-insensitive form of a discipline name, with a section
/// header reduced to the part behind the last separator.
fn normalize_discipline_name(name: &str) -> String {
    let name = match name.rsplit_once(|character| DISCIPLINE_SEPARATORS.contains(&character)) {
        Some((_, discipline)) => discipline,
        None => name,
    };

    name.chars()
        .flat_map(|character| character.to_lowercase())
        .filter(|character| character.is_alphanumeric())
        .collect()
}

/// Verifies the page belongs to the requested competition. A page without
/// `data-event_id` is accepted; a page that names another event is not, because its rows
/// would be filed under the wrong competition.
fn verify_event_id(page: ElementRef<'_>, event_id: u32) -> anyhow::Result<()> {
    let Some(raw) = page.value().attr(ATTR_EVENT_ID) else {
        return Ok(());
    };

    let found = raw
        .trim()
        .parse::<u32>()
        .with_context(|| format!("{} on the results page is not an id: {:?}", ATTR_EVENT_ID, raw))?;

    if found != event_id {
        bail!(
            "the results page is for event_id {}, while event_id {} was requested",
            found,
            event_id
        );
    }

    Ok(())
}

/// The text in front of the first child element of a mark cell — the mark itself. Reading
/// the whole cell would glue the wind and points footers onto it.
fn leading_text(element: ElementRef<'_>) -> Option<String> {
    let mut text = String::new();

    for child in element.children() {
        match child.value() {
            Node::Text(node_text) => text.push_str(node_text),
            // The footers and, on vertical jumps, the attempt grid are elements.
            Node::Element(_) => break,
            _ => {}
        }
    }

    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Collapses the template indentation and the double spaces the page emits
/// (`"Myrthe  Vernooij"`) into single spaces.
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The selectors and patterns this parser needs, compiled once per page.
struct Markup {
    page: Selector,
    section_title: Selector,
    list_class: Regex,
    row: Selector,
    position: Selector,
    result: Selector,
    result_footer: Selector,
    points: Regex,
    wind: Regex,
}

impl Markup {
    fn new() -> Self {
        Markup {
            page: Selector::parse(SELECTOR_PAGE).unwrap(),
            section_title: Selector::parse(SELECTOR_SECTION_TITLE).unwrap(),
            list_class: Regex::new(REGEX_LIST_CLASS).unwrap(),
            row: Selector::parse(SELECTOR_ROW).unwrap(),
            position: Selector::parse(SELECTOR_POSITION).unwrap(),
            result: Selector::parse(SELECTOR_RESULT).unwrap(),
            result_footer: Selector::parse(SELECTOR_RESULT_FOOTER).unwrap(),
            points: Regex::new(REGEX_POINTS).unwrap(),
            wind: Regex::new(REGEX_WIND).unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GET ...do=results&event_id=39688&onderdeel_id=12` with a browser UA: 43 rows,
    /// two sections (women + men), one DNS.
    const FIXTURE_FILTERED: &str =
        include_str!("../../test-data/event_results_mobile_39688_onderdeel_12.html");
    const FIXTURE_ROW_DNS: &str =
        include_str!("../../test-data/event_results_mobile_row_dns.html");
    const FIXTURE_ROW_NM: &str = include_str!("../../test-data/event_results_mobile_row_nm.html");
    const FIXTURE_ROW_NO_MARK: &str =
        include_str!("../../test-data/event_results_mobile_row_no_mark.html");
    const FIXTURE_ROW_LONG_JUMP: &str =
        include_str!("../../test-data/event_results_mobile_row_long_jump.html");

    fn parse_fixture(
        html: &str,
        event_id: u32,
        onderdeel_id: Option<u32>,
    ) -> anyhow::Result<EventResultsMobile> {
        parse(Html::parse_fragment(html), event_id, onderdeel_id)
    }

    fn single_row(html: &str, onderdeel_id: Option<u32>) -> EventResultRow {
        let mut results = parse_fixture(html, 39688, onderdeel_id).unwrap();
        assert_eq!(results.rows.len(), 1, "the row fixture holds exactly one row");

        results.rows.remove(0)
    }

    #[test]
    fn parses_one_discipline_of_a_competition() {
        let results = parse_fixture(FIXTURE_FILTERED, 39688, Some(12)).unwrap();

        assert_eq!(results.event_id, 39688);
        assert_eq!(results.onderdeel_id, Some(12));
        assert_eq!(results.rows.len(), 43);
        // The header of a filtered page only names the section, so the label comes from
        // the discipline table.
        assert_eq!(results.discipline.as_deref(), Some("100 metres"));
    }

    #[test]
    fn every_row_names_the_section_it_belongs_to() {
        let results = parse_fixture(FIXTURE_FILTERED, 39688, Some(12)).unwrap();

        // The fixture's two sections: `div.startlist-sectie[data-chip='rl351707']` with
        // `U20/U18 Vrouwen` (21 rows) and `[data-chip='rl351708']` with `U20/U18 Mannen`
        // (22 rows), each wrapping one `startlist-athlete-list_39688_<section>_12`.
        assert!(
            results.rows.iter().all(|row| row.section_id.is_some()),
            "a filtered payload mixes sections, so every row has to name one"
        );
        assert!(
            results.rows.iter().all(|row| row.section.is_some()),
            "every row sits in a section whose header prints a name"
        );

        // Group the rows by section in document order: the payload has to fall apart into
        // contiguous runs, not into interleaved rows.
        let mut runs: Vec<(Option<u32>, Vec<&EventResultRow>)> = Vec::new();
        for row in &results.rows {
            match runs.last_mut() {
                Some((section_id, rows)) if *section_id == row.section_id => rows.push(row),
                _ => runs.push((row.section_id, vec![row])),
            }
        }

        assert_eq!(runs.len(), 2, "the fixture holds exactly two sections");
        assert_ne!(
            runs[0].0, runs[1].0,
            "the women's and the men's section have their own ids"
        );
        // The ids and the header wording the origin prints for this fixture. A markup
        // change shows up here instead of silently turning every section into `None`.
        assert_eq!(runs[0].0, Some(351707));
        assert_eq!(runs[1].0, Some(351708));
        assert_eq!(runs[0].1.len(), 21, "the women's section");
        assert_eq!(runs[1].1.len(), 22, "the men's section");
        assert_eq!(runs[0].1[0].section.as_deref(), Some("U20/U18 Vrouwen"));
        assert_eq!(runs[1].1[0].section.as_deref(), Some("U20/U18 Mannen"));
        // Every row of a run carries the run's section, not just its first row.
        for (section_id, rows) in &runs {
            assert!(rows.iter().all(|row| row.section_id == *section_id));
        }

        // Places restart at 1 in every section, which is exactly why the section has to
        // travel with the row: on its own, `position: Some(1)` occurs twice in this sheet.
        for (_, rows) in &runs {
            let places: Vec<Option<u16>> = rows.iter().map(|row| row.position).collect();
            assert_eq!(places.first(), Some(&Some(1)), "places restart at 1");

            let numbered: Vec<u16> = places.iter().flatten().copied().collect();
            assert_eq!(numbered, (1..=numbered.len() as u16).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_row_outside_a_section_has_no_section() {
        // The bare row fixtures are single `<li>`s: no page wrapper, no list, no section.
        for fixture in [
            FIXTURE_ROW_DNS,
            FIXTURE_ROW_NM,
            FIXTURE_ROW_NO_MARK,
            FIXTURE_ROW_LONG_JUMP,
        ] {
            let row = single_row(fixture, None);
            assert_eq!(row.section, None, "a bare row sits in no section");
            assert_eq!(row.section_id, None, "a bare row has no section id");
        }

        // A row in a list that sits in no section is the same: the list names event,
        // section and discipline, but nothing encloses it as a section.
        let html = format!(
            "<div class=\"list startlist-athlete-list startlist-athlete-list_39688_351707_12\">\
             <ul>{}</ul></div>",
            FIXTURE_ROW_DNS
        );
        let results = parse_fixture(&html, 39688, Some(12)).unwrap();

        assert_eq!(results.rows.len(), 1);
        assert_eq!(results.rows[0].section, None);
        assert_eq!(results.rows[0].section_id, None);
    }

    #[test]
    fn reads_the_section_name_whole_and_its_id_from_the_chip_or_the_list() {
        // An unfiltered page: the header repeats the section *and* the discipline, and a
        // section without `data-chip` takes its id from the list class.
        let html = format!(
            "<div class='startlist-sectie'>\
             <div class='startgroep-kop display-flex'><span>U20/U18 Vrouwen · 100 metres</span></div>\
             <div class=\"list no-margin startlist-athlete-list startlist-athlete-list_39688_351707_12\">\
             <ul>{}</ul></div></div>",
            FIXTURE_ROW_DNS
        );
        let results = parse_fixture(&html, 39688, Some(12)).unwrap();

        assert_eq!(results.rows.len(), 1);
        // The section output is the header line, discipline included.
        assert_eq!(
            results.rows[0].section.as_deref(),
            Some("U20/U18 Vrouwen · 100 metres")
        );
        assert_eq!(results.rows[0].section_id, Some(351707));
        // ... while the discipline output is only the part behind the last separator.
        assert_eq!(results.discipline.as_deref(), Some("100 metres"));

        // The chip wins over the list class when the two disagree.
        let html = format!(
            "<div class='startlist-sectie' data-chip='rl351707'>\
             <div class='startgroep-kop'><span>U20/U18 Vrouwen</span></div>\
             <div class=\"list startlist-athlete-list startlist-athlete-list_39688_351999_12\">\
             <ul>{}</ul></div></div>",
            FIXTURE_ROW_DNS
        );
        let results = parse_fixture(&html, 39688, Some(12)).unwrap();

        assert_eq!(results.rows[0].section_id, Some(351707));
        assert_eq!(results.rows[0].section.as_deref(), Some("U20/U18 Vrouwen"));

        // The chip parser: the `rl` prefix is dropped, and anything else is no id.
        assert_eq!(section_id_from_chip("rl351707"), Some(351707));
        assert_eq!(section_id_from_chip(" 351707 "), Some(351707));
        assert_eq!(section_id_from_chip("rl"), None);
        assert_eq!(section_id_from_chip(""), None);
    }

    #[test]
    fn every_row_carries_the_participant_ids_the_page_links_to() {
        let results = parse_fixture(FIXTURE_FILTERED, 39688, Some(12)).unwrap();

        // The ids in the markup, in document order, as the page itself spells them out.
        let html = Html::parse_fragment(FIXTURE_FILTERED);
        let row_selector = Selector::parse("li[data-deelnemer]").unwrap();
        let expected: Vec<Option<u32>> = html
            .select(&row_selector)
            .map(|row| {
                row.value()
                    .attr("data-deelnemer")
                    .map(|id| id.parse::<u32>().unwrap())
            })
            .collect();

        let found: Vec<Option<u32>> = results.rows.iter().map(|row| row.participant_id).collect();

        assert_eq!(found.len(), expected.len());
        assert_eq!(found, expected);
        assert!(
            results.rows.iter().all(|row| row.participant_id.is_some()),
            "a row without a participant id cannot be filed"
        );
        assert!(
            results.rows.iter().all(|row| row.athlete_id.is_none()),
            "the page does not carry the global athlete id at all"
        );
    }

    #[test]
    fn the_dns_row_has_no_place_and_zero_points() {
        let results = parse_fixture(FIXTURE_FILTERED, 39688, Some(12)).unwrap();

        let dns: Vec<&EventResultRow> = results
            .rows
            .iter()
            .filter(|row| row.status == EventResultStatus::Dns)
            .collect();

        assert_eq!(dns.len(), 1, "the fixture carries exactly one DNS");
        let dns = dns[0];
        assert_eq!(dns.participant_id, Some(1767978));
        assert_eq!(dns.position, None);
        assert_eq!(dns.raw_result.as_deref(), Some("DNS"));
        assert_eq!(dns.value, None);
        assert_eq!(dns.points, Some(0), "the page prints `0 ptn` for this row");
        // The origin keeps printing a wind reading on a row without a mark; it is
        // reported as printed rather than dropped.
        assert_eq!(dns.wind_speed, Some(0.2));
        assert_eq!(dns.unit.as_deref(), Some("s"));
        assert!(!dns.is_hand_measured);
        assert!(!dns.is_indoor);
    }

    #[test]
    fn a_sprint_is_measured_in_seconds() {
        let results = parse_fixture(FIXTURE_FILTERED, 39688, Some(12)).unwrap();

        assert!(
            results
                .rows
                .iter()
                .all(|row| row.unit.as_deref() == Some("s")),
            "every list in this payload is onderdeel 12"
        );

        let first = &results.rows[0];
        assert_eq!(first.position, Some(1));
        assert_eq!(first.participant_id, Some(1762647));
        // `div.result` holds "12.11" as its leading text node, then the wind and points
        // footers; reading the whole cell would give "12.11-0.3 m/s850 ptn".
        assert_eq!(first.raw_result.as_deref(), Some("12.11"));
        assert_eq!(first.value, Some(12.11));
        assert_eq!(first.wind_speed, Some(-0.3));
        assert_eq!(first.points, Some(850));
        assert_eq!(first.status, EventResultStatus::Finished);
    }

    #[test]
    fn no_row_carries_a_sentinel_value() {
        let results = parse_fixture(FIXTURE_FILTERED, 39688, Some(12)).unwrap();

        for row in &results.rows {
            if let Some(value) = row.value {
                assert!(value >= 0.0, "sentinel leaked: {:?} in {:?}", value, row);
                assert!(
                    value < SENTINEL_THRESHOLD,
                    "sentinel leaked: {:?} in {:?}",
                    value,
                    row
                );
            }
        }

        // The route prints statuses as words, so the fixture is 42 marks + 1 DNS.
        assert_eq!(
            results
                .rows
                .iter()
                .filter(|row| row.status == EventResultStatus::Finished)
                .count(),
            42
        );
        assert!(results.rows.iter().all(|row| matches!(
            row.status,
            EventResultStatus::Finished | EventResultStatus::Dns
        )));
    }

    #[test]
    fn a_row_without_a_mark_is_a_no_mark() {
        let row = single_row(FIXTURE_ROW_NO_MARK, None);

        assert_eq!(row.status, EventResultStatus::NoMark);
        assert_eq!(row.raw_result, None, "the cell holds only the points footer");
        assert_eq!(row.value, None);
        assert_eq!(row.points, Some(0));
        assert_eq!(row.unit, None);
        assert_eq!(row.participant_id, Some(1762638));
    }

    #[test]
    fn nm_is_a_no_mark() {
        let row = single_row(FIXTURE_ROW_NM, None);

        assert_eq!(row.status, EventResultStatus::NoMark);
        assert_eq!(row.raw_result.as_deref(), Some("NM"));
        assert_eq!(row.value, None);
        assert_eq!(row.points, Some(0));
        assert_eq!(row.participant_id, Some(1768105));
    }

    #[test]
    fn dns_is_a_dns() {
        let row = single_row(FIXTURE_ROW_DNS, None);

        assert_eq!(row.status, EventResultStatus::Dns);
        assert_eq!(row.raw_result.as_deref(), Some("DNS"));
        assert_eq!(row.value, None);
        assert_eq!(row.position, None);
        assert_eq!(row.points, Some(0));
        assert_eq!(row.participant_id, Some(1762321));
    }

    #[test]
    fn a_bare_row_takes_its_unit_from_the_request() {
        // A field-event row with no list around it: 5.98 m of long jump, wind -0.6.
        let row = single_row(FIXTURE_ROW_LONG_JUMP, Some(1));

        assert_eq!(row.status, EventResultStatus::Finished);
        assert_eq!(row.raw_result.as_deref(), Some("5.98"));
        assert_eq!(row.value, Some(5.98));
        assert_eq!(row.unit.as_deref(), Some("m"));
        assert_eq!(row.wind_speed, Some(-0.6));
        assert_eq!(row.points, Some(902));
        assert_eq!(row.participant_id, Some(1764482));
    }

    #[test]
    fn refuses_a_page_for_another_competition() {
        let error = parse_fixture(FIXTURE_FILTERED, 99999, None)
            .unwrap_err()
            .to_string();

        assert!(error.contains("99999"), "unexpected error: {}", error);
        assert!(error.contains("39688"), "unexpected error: {}", error);
    }

    #[test]
    fn refuses_a_page_that_ignored_the_discipline_filter() {
        let error = parse_fixture(FIXTURE_FILTERED, 39688, Some(99))
            .unwrap_err()
            .to_string();

        assert!(error.contains("onderdeel_id"), "unexpected error: {}", error);
        assert!(error.contains("99"), "unexpected error: {}", error);
        assert!(error.contains("39688"), "unexpected error: {}", error);
    }

    #[test]
    fn refuses_a_page_with_neither_a_sheet_nor_rows() {
        let error = parse_fixture("<html><body><p>Nothing here</p></body></html>", 39688, None)
            .unwrap_err()
            .to_string();

        assert!(error.contains("no result table"), "unexpected error: {}", error);
    }

    #[test]
    fn a_filter_that_matches_no_table_is_a_wrong_competition_scoped_id() {
        // The ids are scoped to one competition: 39688 calls the 100 m `12`, while this page
        // (competition 40017's shape) numbers its 60 m table `4880`. Asking for `12` here
        // loads the sheet but matches nothing, and an empty field would look like "nobody
        // competed".
        let page = r#"
            <div class="page-content page-event-startlist" data-event_id="40017">
                <div class="startlist-sectie" data-chip="rl366469">
                    <div class="startgroep-kop"><span>Senior Men · 60 meter sessie 2</span></div>
                    <div class="list startlist-athlete-list startlist-athlete-list_40017_366469_4880"></div>
                </div>
            </div>
        "#;

        let error = parse(Html::parse_fragment(page), 40017, Some(12))
            .unwrap_err()
            .to_string();

        assert!(error.contains("onderdeel_id"), "unexpected error: {}", error);
        assert!(error.contains("40017"), "unexpected error: {}", error);
        assert!(
            error.contains("scoped to one competition"),
            "unexpected error: {}",
            error
        );

        // Without a filter the same sheet is simply empty, not an error.
        let unfiltered = parse(Html::parse_fragment(page), 40017, None).unwrap();
        assert!(unfiltered.rows.is_empty());
    }

    #[test]
    fn reads_the_discipline_from_the_header_or_the_id() {
        // What an unfiltered page prints.
        assert_eq!(
            discipline_from_header("U20/U18 Vrouwen · 100 metres").as_deref(),
            Some("100 metres")
        );
        // What a filtered page prints: a section name, not a discipline.
        assert_eq!(discipline_from_header("U20/U18 Vrouwen"), None);
        assert_eq!(discipline_from_header(""), None);
        // Only the part behind the last separator counts.
        assert_eq!(
            discipline_from_header("U20/U18 Mannen · 400 metres hurdles (91cm)").as_deref(),
            Some("400 metres hurdles (91cm)")
        );
    }

    #[test]
    fn finds_the_discipline_ids_of_the_table() {
        assert_eq!(onderdeel_id_for_discipline("100m"), Some(12));
        assert_eq!(onderdeel_id_for_discipline("100 metres"), Some(12));
        assert_eq!(onderdeel_id_for_discipline(" 100 M "), Some(12));
        assert_eq!(onderdeel_id_for_discipline("Pole vault"), Some(49));
        assert_eq!(onderdeel_id_for_discipline("polevault"), Some(49));
        assert_eq!(onderdeel_id_for_discipline("Long jump"), Some(1));
        assert_eq!(onderdeel_id_for_discipline("4 x 400 metres"), Some(45));
        assert_eq!(onderdeel_id_for_discipline("4x400m"), Some(45));
        assert_eq!(onderdeel_id_for_discipline("Javelin throw"), Some(39));
        // A whole section header is accepted too.
        assert_eq!(
            onderdeel_id_for_discipline("U20/U18 Mannen · Pole vault"),
            Some(49)
        );
        // The hurdle heights need their height: the bare label fits three ids.
        assert_eq!(
            onderdeel_id_for_discipline("400 metres hurdles (91cm)"),
            Some(157)
        );
        assert_eq!(onderdeel_id_for_discipline("400 metres hurdles"), None);
        // Unknown, empty and nonsense names map to nothing rather than to a guess.
        assert_eq!(onderdeel_id_for_discipline("Cricket"), None);
        assert_eq!(onderdeel_id_for_discipline(""), None);
        assert_eq!(onderdeel_id_for_discipline("   "), None);
    }

    #[test]
    fn classifies_the_mark_cell() {
        let finished = classify_result(Some("12.11"));
        assert_eq!(finished.value, Some(12.11));
        assert_eq!(finished.status, EventResultStatus::Finished);
        assert!(!finished.hand_measured);

        // Hand-timed: the trailing h is not part of the number.
        let hand = classify_result(Some("12.11h"));
        assert_eq!(hand.value, Some(12.11));
        assert!(hand.hand_measured);

        // Times become seconds, and a colon is the fallback signal for the unit.
        let time = classify_result(Some("2:15.98"));
        assert_eq!(time.value, Some(135.98));
        let long_time = classify_result(Some("1:02:03.4"));
        assert_eq!(long_time.value, Some(3723.4));

        // The web family prints commas; the mobile route does not, but accepting both
        // cannot misfire on a mark.
        assert_eq!(classify_result(Some("1,75")).value, Some(1.75));

        // Status words stand alone in the cell.
        assert_eq!(classify_result(Some("DNS")).status, EventResultStatus::Dns);
        assert_eq!(classify_result(Some("dnf")).status, EventResultStatus::Dnf);
        assert_eq!(classify_result(Some("NM")).status, EventResultStatus::NoMark);
        assert_eq!(classify_result(Some("DSQ")).status, EventResultStatus::Dq);
        assert_eq!(classify_result(Some("DQ")).status, EventResultStatus::Dq);
        assert_eq!(classify_result(None).status, EventResultStatus::NoMark);
        assert_eq!(classify_result(Some("   ")).status, EventResultStatus::NoMark);

        // Sentinels are never passed on as numbers, and neither is text we cannot read.
        for sentinel in ["-2", "-3", "-2.0", "9999996", "9999997", "9999998"] {
            let classified = classify_result(Some(sentinel));
            assert_eq!(classified.value, None, "{:?} is not a mark", sentinel);
            assert_eq!(classified.status, EventResultStatus::NoMark);
        }
        assert_eq!(classify_result(Some("x")).value, None);
        assert_eq!(classify_result(Some("r")).status, EventResultStatus::NoMark);

        // Zero is not a sentinel: it is a number the page may print.
        assert_eq!(classify_result(Some("0.00")).value, Some(0.0));
    }

    #[test]
    fn derives_the_unit_from_the_discipline_and_the_mark() {
        assert_eq!(unit_for_onderdeel_id(12), Some("s"));
        assert_eq!(unit_for_onderdeel_id(49), Some("m"));
        assert_eq!(unit_for_onderdeel_id(2734), None);
        assert_eq!(unit_for_onderdeel_id(999999), None);

        // Known discipline: the table wins, whatever the mark looks like.
        assert_eq!(unit_for_row(Some(12), Some("2:15.98")), Some("s"));
        // Unknown discipline with a colon in the mark: seconds.
        assert_eq!(unit_for_row(None, Some("2:15.98")), Some("s"));
        // Unknown discipline, no colon, no mark: nothing to go on.
        assert_eq!(unit_for_row(None, Some("12.11")), None);
        assert_eq!(unit_for_row(None, Some("DNS")), None);
        // The "reserve athlete" bucket has no unit, so the mark decides.
        assert_eq!(unit_for_row(Some(2734), Some("DNS")), None);
    }
}
