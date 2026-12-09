//! Parser for the mobile competition detail endpoint:
//! `athleteapp.php?page=event&do=get&event_id=<id>`
//!
//! This endpoint is NOT protected by Cloudflare Turnstile.
//! It returns competition metadata (name, date, location, description)
//! and a categories table showing which age groups can participate
//! with their available events and pricing.
//!
//! The federation badge (`i.atletiekunie`, tooltip "Dutch Federation recognized") is
//! reported as `world_athletics_recognized`, the same spelling the mobile calendar
//! uses. [`MobileCompetitionDetail::federation_recognized`] is a deprecated duplicate
//! that stays in the payload for one release; on input both spellings are accepted.

use regex::Regex;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

const REGEX_COUNTRY_CODE: &str = r#"/([a-z]{2})\.png"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "MobileCompetitionDetailRepr")]
pub struct MobileCompetitionDetail {
    pub name: String,
    pub date: String,
    pub location: String,
    pub country_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the federation (World Athletics / the national federation) recognizes
    /// this competition.
    ///
    /// This is the canonical spelling, the same one the mobile calendar uses in
    /// [`crate::models::competitions_list_mobile::MobileCompetitionsListElement`].
    pub world_athletics_recognized: bool,
    /// **Deprecated.** Duplicate of [`MobileCompetitionDetail::world_athletics_recognized`],
    /// kept in the serialized payload for one release.
    ///
    /// This payload used to be the only place that called the flag
    /// `federation_recognized` while the calendar called it
    /// `world_athletics_recognized`, so every consumer had to map both. Both names are
    /// still emitted; read `world_athletics_recognized` in new code. The field is filled
    /// from the same value when parsing or deserializing, so the two cannot disagree.
    pub federation_recognized: bool,
    pub categories: Vec<CompetitionCategoryGroup>,
}

/// Deserialization mirror of [`MobileCompetitionDetail`].
///
/// Deserializing goes through this type so both spellings of the federation flag are
/// accepted as two optional keys rather than one aliased key: a payload that carries
/// both (this type's own serialization, or a client that merged a calendar element
/// into a detail object) would otherwise trip serde's duplicate-field error.
///
/// Keep the field list in sync with [`MobileCompetitionDetail`]; the `From` impl below
/// makes that a compile error rather than a silent omission.
#[derive(Deserialize)]
struct MobileCompetitionDetailRepr {
    #[serde(default)]
    name: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    country_code: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    world_athletics_recognized: Option<bool>,
    #[serde(default)]
    federation_recognized: Option<bool>,
    #[serde(default)]
    categories: Vec<CompetitionCategoryGroup>,
}

impl From<MobileCompetitionDetailRepr> for MobileCompetitionDetail {
    fn from(repr: MobileCompetitionDetailRepr) -> Self {
        let world_athletics_recognized =
            resolve_federation_flag(repr.world_athletics_recognized, repr.federation_recognized);

        MobileCompetitionDetail {
            name: repr.name,
            date: repr.date,
            location: repr.location,
            country_code: repr.country_code,
            description: repr.description,
            world_athletics_recognized,
            federation_recognized: world_athletics_recognized,
            categories: repr.categories,
        }
    }
}

/// Collapse the two spellings of the federation flag into one value.
///
/// The calendar calls it `world_athletics_recognized`, this payload used to call it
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompetitionCategoryGroup {
    /// Age group names, e.g. ["Senior Men", "U20 Men", "U18 Men"]
    pub age_groups: Vec<String>,
    /// Event groups available for these categories
    pub event_groups: Vec<CompetitionEventGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompetitionEventGroup {
    /// e.g. "Sprint", "Mid. dist.", "Throw", "Jump", "Combined-events"
    pub label: String,
    /// Event names, e.g. ["100m", "200m"]
    pub events: Vec<String>,
    /// Price per event, e.g. "€5.00"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    /// Capacity info extracted from tooltips
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub capacity_info: Vec<String>,
}

pub fn parse(html: Html) -> anyhow::Result<MobileCompetitionDetail> {
    let name_sel = Selector::parse("h2.no-margin").unwrap();
    let header_sel = Selector::parse(".event-header-container").unwrap();
    let header_p_sel = Selector::parse("p").unwrap();
    let flag_sel = Selector::parse("img.flagicon").unwrap();
    let desc_sel = Selector::parse(".event-description").unwrap();
    let badge_sel = Selector::parse("i.atletiekunie").unwrap();
    let table_sel = Selector::parse("table.categorieenonderdelenpakket").unwrap();
    let tr_sel = Selector::parse("tr").unwrap();
    let td_sel = Selector::parse("td").unwrap();
    let tipped_sel = Selector::parse("span.tipped").unwrap();

    let re_country = Regex::new(REGEX_COUNTRY_CODE).unwrap();

    // Name
    let name = html
        .select(&name_sel)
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

    // Header: location and date
    let mut location = String::new();
    let mut date = String::new();
    let mut country_code = String::new();

    if let Some(header) = html.select(&header_sel).next() {
        let paragraphs: Vec<_> = header.select(&header_p_sel).collect();

        if let Some(loc_p) = paragraphs.first() {
            location = loc_p
                .text()
                .collect::<String>()
                .trim()
                .to_string();

            if let Some(img) = loc_p.select(&flag_sel).next() {
                if let Some(src) = img.value().attr("src") {
                    if let Some(cap) = re_country.captures(src) {
                        country_code = cap[1].to_string();
                    }
                }
            }
        }

        if let Some(date_p) = paragraphs.get(1) {
            date = date_p
                .text()
                .collect::<String>()
                .trim()
                // Clean up template markers like {{_ "u"}}
                .replace("{{_ \"u\"}}", "")
                .trim()
                .to_string();
        }
    }

    // Description
    let description = html
        .select(&desc_sel)
        .next()
        .map(|el| el.text().collect::<String>().trim().to_string())
        .filter(|s| !s.is_empty());

    // Federation recognized
    let world_athletics_recognized = html.select(&badge_sel).next().is_some();

    // Categories table
    let mut categories = Vec::new();

    if let Some(table) = html.select(&table_sel).next() {
        let rows: Vec<_> = table.select(&tr_sel).collect();
        let mut i = 0;

        // Skip header row
        if !rows.is_empty() {
            i = 1;
        }

        while i < rows.len() {
            let cells: Vec<_> = rows[i].select(&td_sel).collect();
            if cells.is_empty() {
                i += 1;
                continue;
            }

            // Check if first cell has rowspan (category group start)
            let first_cell = &cells[0];
            let has_categories = first_cell.select(&tipped_sel).next().is_some()
                && first_cell
                    .value()
                    .attr("rowspan")
                    .is_some();

            if has_categories || (cells.len() >= 4 && first_cell.select(&tipped_sel).next().is_some()) {
                let age_groups: Vec<String> = first_cell
                    .select(&tipped_sel)
                    .map(|s| {
                        s.value()
                            .attr("title")
                            .unwrap_or("")
                            .trim()
                            .to_string()
                    })
                    .filter(|s| !s.is_empty())
                    .collect();

                let rowspan: usize = first_cell
                    .value()
                    .attr("rowspan")
                    .and_then(|r| r.parse().ok())
                    .unwrap_or(1);

                let mut event_groups = Vec::new();

                // Parse this row's event (cells offset by 1 because of category cell)
                parse_event_row(&cells[1..], &tipped_sel, &mut event_groups);

                // Parse subsequent rows that belong to this rowspan
                for j in 1..rowspan {
                    if i + j < rows.len() {
                        let sub_cells: Vec<_> = rows[i + j].select(&td_sel).collect();
                        if !sub_cells.is_empty() {
                            parse_event_row(&sub_cells, &tipped_sel, &mut event_groups);
                        }
                    }
                }

                categories.push(CompetitionCategoryGroup {
                    age_groups,
                    event_groups,
                });

                i += rowspan;
            } else {
                i += 1;
            }
        }
    }

    Ok(MobileCompetitionDetail {
        name,
        date,
        location,
        country_code,
        description,
        world_athletics_recognized,
        // Deprecated duplicate, emitted for one release; always equal by construction.
        federation_recognized: world_athletics_recognized,
        categories,
    })
}

fn parse_event_row(
    cells: &[scraper::ElementRef],
    tipped_sel: &Selector,
    event_groups: &mut Vec<CompetitionEventGroup>,
) {
    if cells.is_empty() {
        return;
    }

    // First cell: label (e.g. "Sprint:", "Mid. dist.:", "Combined-events:")
    let label = cells[0]
        .text()
        .collect::<String>()
        .trim()
        .trim_end_matches(':')
        .to_string();

    // Second cell (if exists): events + capacity tooltips
    let mut events = Vec::new();
    let mut capacity_info = Vec::new();

    if cells.len() > 1 {
        // Events from tipped spans (tooltip = event full name)
        let tipped: Vec<_> = cells[1].select(tipped_sel).collect();

        // Check if the tipped spans contain event names or capacity info
        for span in &tipped {
            let title = span
                .value()
                .attr("title")
                .unwrap_or("")
                .trim()
                .to_string();

            if title.contains("starting places") || title.contains("reserve") {
                capacity_info.push(title);
            } else if !title.is_empty() {
                events.push(title);
            }
        }

        // If no event names from tooltips, try the cell text
        if events.is_empty() {
            let text = cells[1].text().collect::<String>();
            let text = text.trim();
            if !text.is_empty()
                && !text.contains("starting places")
                && !text.contains("reserve")
            {
                // Split by comma for abbreviated event lists like "100m, 200m"
                for part in text.split(',') {
                    let part = part.trim();
                    if !part.is_empty() {
                        events.push(part.to_string());
                    }
                }
            }
        }

        // Also check cells[1] for capacity info if not found yet
        if capacity_info.is_empty() {
            for span in cells[1].select(tipped_sel) {
                let title = span
                    .value()
                    .attr("title")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if title.contains("starting places") || title.contains("reserve") {
                    capacity_info.push(title);
                }
            }
        }
    }

    // Price from last cell
    let price = cells
        .last()
        .map(|c| c.text().collect::<String>().trim().to_string())
        .filter(|s| s.contains('€') || s.contains("free") || s.contains("gratis"));

    if !label.is_empty() || !events.is_empty() {
        event_groups.push(CompetitionEventGroup {
            label,
            events,
            price,
            capacity_info,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Competition 40214, "Polsstok wedstrijd U14/16" (Dordrecht, Fortius), fetched with
    /// `page=event&do=get&event_id=40214&language=en_GB&version=1.16`. It carries no
    /// federation badge, so it is the negative case.
    const DETAIL_40214: &str = include_str!("../../test-data/competition_detail_mobile_40214.html");
    /// Competition 40017, "De Kragtigste indoor" (Breda, AV Spiridon), same endpoint. Its
    /// name is followed by `<i class="fas fa-badge-check atletiekunie">` with the tooltip
    /// "Dutch Federation recognized", so it is the positive case. The fetch was cut off at
    /// the HTTP client's 32 KiB reply cap, so the header is complete but the categories
    /// table is only partial: assert on the header fields only.
    const DETAIL_40017: &str = include_str!("../../test-data/competition_detail_mobile_40017.html");

    fn parse_fixture(html: &str) -> MobileCompetitionDetail {
        parse(Html::parse_fragment(html)).expect("fixture parses")
    }

    #[test]
    fn federation_badge_is_reported_as_world_athletics_recognized() {
        let detail = parse_fixture(DETAIL_40017);

        assert_eq!(detail.name, "De Kragtigste indoor");
        assert_eq!(detail.location, "Breda, AV Spiridon");
        assert_eq!(detail.country_code, "nl");
        assert!(detail.world_athletics_recognized, "badge is present in the markup");
        // The deprecated duplicate is always in sync with the canonical flag.
        assert!(detail.federation_recognized);
    }

    #[test]
    fn competition_without_a_badge_is_not_recognized() {
        let detail = parse_fixture(DETAIL_40214);

        assert_eq!(detail.name, "Polsstok wedstrijd U14/16");
        assert_eq!(detail.location, "Dordrecht, Fortius");
        assert_eq!(detail.country_code, "nl");
        assert_eq!(detail.date, "6 Jan '24, Start time still unknown");
        // The origin wraps the description over two lines; the text is kept as-is.
        let description = detail.description.expect("description is parsed");
        assert!(description.starts_with("Polsstok wedstrijd U"));
        assert!(description.contains("14/16 PAC Rotterdam"));
        // The categories table still parses after the deserialization change.
        assert_eq!(detail.categories.len(), 1);
        assert_eq!(
            detail.categories[0].age_groups,
            ["U16 Boys", "U14 Boys", "U16 Girls", "U14 Girls"]
        );
        assert_eq!(detail.categories[0].event_groups[0].label, "Jump");
        assert_eq!(detail.categories[0].event_groups[0].events, ["Pole vault"]);
        assert!(!detail.world_athletics_recognized);
        assert!(!detail.federation_recognized);
    }

    #[test]
    fn federation_flag_is_accepted_under_both_spellings() {
        // Canonical spelling only, as the calendar has always sent it.
        assert!(resolve_federation_flag(Some(true), None));
        // Deprecated spelling only, as this payload used to send it.
        assert!(resolve_federation_flag(None, Some(true)));
        // Both spellings present: the canonical one wins, no duplicate-field error.
        assert!(resolve_federation_flag(Some(true), Some(false)));
        assert!(!resolve_federation_flag(Some(false), Some(true)));
        // Neither: not recognized.
        assert!(!resolve_federation_flag(None, None));
    }

    /// The mirroring below is the body of `#[serde(from = "MobileCompetitionDetailRepr")]`,
    /// i.e. the code path serde takes when deserializing; the two optional keys are wired
    /// up in `MobileCompetitionDetailRepr`.
    #[test]
    fn deserializing_keeps_the_deprecated_duplicate_in_sync() {
        for (world_athletics, federation) in [
            (Some(true), None),
            (None, Some(true)),
            (Some(true), Some(true)),
        ] {
            let detail: MobileCompetitionDetail = detail_repr(world_athletics, federation).into();
            assert!(detail.world_athletics_recognized, "{world_athletics:?} {federation:?}");
            assert!(detail.federation_recognized, "{world_athletics:?} {federation:?}");
        }

        let detail: MobileCompetitionDetail = detail_repr(None, None).into();
        assert!(!detail.world_athletics_recognized);
        assert!(!detail.federation_recognized);
    }

    /// The payload a client actually receives: both keys present and equal, and a payload that
    /// only knows the old spelling still deserializes into both.
    #[test]
    fn emitted_json_carries_both_spellings_and_accepts_the_old_one() {
        let detail = parse_fixture(DETAIL_40017);
        let json = serde_json::to_value(&detail).expect("detail serializes");

        assert_eq!(json["world_athletics_recognized"], serde_json::json!(true));
        assert_eq!(
            json["federation_recognized"],
            json["world_athletics_recognized"]
        );

        let old_payload = serde_json::json!({
            "name": "Polsstok wedstrijd U14/16",
            "date": "6 Jan '24",
            "location": "Dordrecht, Fortius",
            "country_code": "nl",
            "federation_recognized": true,
            "categories": [],
        });
        let parsed: MobileCompetitionDetail =
            serde_json::from_value(old_payload).expect("old payload deserializes");

        assert!(parsed.world_athletics_recognized);
        assert_eq!(
            parsed.federation_recognized,
            parsed.world_athletics_recognized
        );
    }

    fn detail_repr(
        world_athletics_recognized: Option<bool>,
        federation_recognized: Option<bool>,
    ) -> MobileCompetitionDetailRepr {
        MobileCompetitionDetailRepr {
            name: "De Kragtigste indoor".to_string(),
            date: String::new(),
            location: "Breda, AV Spiridon".to_string(),
            country_code: "nl".to_string(),
            description: None,
            world_athletics_recognized,
            federation_recognized,
            categories: Vec::new(),
        }
    }
}
