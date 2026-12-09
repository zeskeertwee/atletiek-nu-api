//! Parser for the mobile competition program endpoint:
//! `athleteapp.php?page=event&do=program&event_id=<id>`
//!
//! This endpoint is NOT protected by Cloudflare Turnstile.
//! It returns the full program: gender groups → age categories → event groups → events.
//! More detailed than the `do=get` categories table.
//!
//! Every event entry carries the global discipline id (`onderdeel_id`) that
//! `/mobile/events/<event_id>/results?onderdeel_id=<id>` expects, so a program entry can be
//! turned into a results request without guessing. The id is **not in this markup**: the page
//! only prints the discipline name (`100 metres`, `400 metres hurdles (91cm)`), so the id is
//! resolved from that name through [`onderdeel_id_for_discipline`], the same table the results
//! route uses. The table only holds the ids seen so far, and a name that fits more than one id
//! (the bare `400 metres hurdles`, which needs its height) is ambiguous, so `onderdeel_id` is
//! `null` for those instead of being invented.

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

use crate::models::event_results_mobile::onderdeel_id_for_discipline;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileCompetitionProgram {
    pub gender_groups: Vec<GenderGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenderGroup {
    /// "Men" or "Women"
    pub gender: String,
    pub categories: Vec<ProgramCategory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramCategory {
    /// e.g. "U18 Men", "Senior Women", "U10 Boys"
    pub name: String,
    pub event_groups: Vec<ProgramEventGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramEventGroup {
    /// e.g. "Track Events", "Field Events", "Combined-events"
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<String>,
    pub events: Vec<ProgramEvent>,
}

/// One event in the program, with the global discipline id its results table is keyed by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramEvent {
    /// The discipline as the program prints it (`"100 metres"`, `"400 metres hurdles (91cm)"`).
    pub name: String,
    /// The global `onderdeel_id` of this discipline, i.e. the parameter
    /// `/mobile/events/<event_id>/results` filters on. `None` when the name is not in the
    /// discipline table or fits several ids (a bare `400 metres hurdles` without its height).
    pub onderdeel_id: Option<u32>,
}

impl ProgramEvent {
    /// Resolves the discipline id of a program entry from its name.
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();

        Self {
            onderdeel_id: onderdeel_id_for_discipline(&name),
            name,
        }
    }
}

pub fn parse(html: Html) -> anyhow::Result<MobileCompetitionProgram> {
    let page_sel = Selector::parse(".page-content.page-event-program").unwrap();
    let group_title_sel = Selector::parse(":scope > ul > li.list-group-title").unwrap();
    let accordion_sel = Selector::parse(":scope > ul > li.accordion-item").unwrap();
    let item_title_sel = Selector::parse(".item-title").unwrap();
    let content_sel = Selector::parse(".accordion-item-content").unwrap();
    let inner_group_sel = Selector::parse(".list-group").unwrap();
    let inner_title_sel = Selector::parse("li.list-group-title").unwrap();
    let inner_item_sel = Selector::parse("li:not(.list-group-title)").unwrap();
    let icon_mars_sel = Selector::parse("i.fa-mars").unwrap();
    let icon_venus_sel = Selector::parse("i.fa-venus").unwrap();
    let price_sel = Selector::parse(".meerkamp-kosten-label").unwrap();

    // The page has a specific structure - try parsing from page-content first
    // If that fails, parse the whole document
    let root = html
        .select(&page_sel)
        .next();

    // Collect all top-level list-groups from the HTML
    // The structure is: div.list > div.list-group (with gender title) > ul > li.accordion-item
    let all_groups_sel = Selector::parse("div.list:not(.inset) > .list-group").unwrap();

    let groups: Vec<_> = if let Some(root_el) = root {
        root_el.select(&all_groups_sel).collect()
    } else {
        html.select(&all_groups_sel).collect()
    };

    let mut gender_groups = Vec::new();

    for group in groups {
        // Check if this is a gender group (has mars/venus icon in title)
        let title_el = match group.select(&group_title_sel).next() {
            Some(t) => t,
            None => continue,
        };

        let has_mars = title_el.select(&icon_mars_sel).next().is_some();
        let has_venus = title_el.select(&icon_venus_sel).next().is_some();

        if !has_mars && !has_venus {
            // This is a sub-group (Track Events, Field Events, etc.), not a gender group
            continue;
        }

        let gender = if has_mars {
            "Men".to_string()
        } else {
            "Women".to_string()
        };

        let mut categories = Vec::new();

        for accordion in group.select(&accordion_sel) {
            let cat_name = match accordion.select(&item_title_sel).next() {
                Some(t) => t.text().collect::<String>().trim().to_string(),
                None => continue,
            };

            let mut event_groups = Vec::new();

            if let Some(content) = accordion.select(&content_sel).next() {
                for inner_group in content.select(&inner_group_sel) {
                    let label_el = match inner_group.select(&inner_title_sel).next() {
                        Some(t) => t,
                        None => continue,
                    };

                    // Extract label (clean up price and capacity text)
                    let label_text = label_el
                        .text()
                        .collect::<String>();

                    // Price from dedicated span
                    let price = label_el
                        .select(&price_sel)
                        .next()
                        .map(|p| p.text().collect::<String>().trim().to_string());

                    // Clean label: remove price text and capacity info
                    let label = label_text
                        .trim()
                        .to_string();

                    // Extract just the event group name (before price/capacity)
                    let clean_label = if let Some(price_str) = &price {
                        label
                            .split(price_str.as_str())
                            .next()
                            .unwrap_or(&label)
                            .trim()
                            .to_string()
                    } else {
                        // Try to split at common capacity indicators
                        let label_clean = label
                            .split(|c: char| c.is_ascii_digit())
                            .next()
                            .unwrap_or(&label)
                            .trim()
                            .to_string();
                        if label_clean.is_empty() {
                            label.clone()
                        } else {
                            label_clean
                        }
                    };

                    // Capacity info (text after the label)
                    let capacity = {
                        let full = label_text.trim().to_string();
                        let after_label = if let Some(price_str) = &price {
                            full.split(price_str.as_str())
                                .nth(1)
                                .unwrap_or("")
                                .trim()
                                .to_string()
                        } else {
                            String::new()
                        };
                        if after_label.is_empty() {
                            None
                        } else {
                            Some(after_label)
                        }
                    };

                    // Events, each tagged with the global discipline id its results table uses
                    let events: Vec<ProgramEvent> = inner_group
                        .select(&inner_item_sel)
                        .filter_map(|li| {
                            li.select(&item_title_sel)
                                .next()
                                .map(|t| t.text().collect::<String>().trim().to_string())
                        })
                        .filter(|s| !s.is_empty())
                        .map(ProgramEvent::new)
                        .collect();

                    if !events.is_empty() || !clean_label.is_empty() {
                        event_groups.push(ProgramEventGroup {
                            label: clean_label,
                            price,
                            capacity,
                            events,
                        });
                    }
                }
            }

            if !cat_name.is_empty() {
                categories.push(ProgramCategory {
                    name: cat_name,
                    event_groups,
                });
            }
        }

        if !categories.is_empty() {
            gender_groups.push(GenderGroup {
                gender,
                categories,
            });
        }
    }

    Ok(MobileCompetitionProgram { gender_groups })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `page=event&do=program&event_id=39688`: 4 categories, 17 distinct events, and the
    /// hurdle heights are part of the name (`400 metres hurdles (76cm)` and friends).
    const PROGRAM: &str = include_str!("../../test-data/competition_program_mobile_39688.html");

    fn events_of(program: &MobileCompetitionProgram, category: &str) -> Vec<ProgramEvent> {
        program
            .gender_groups
            .iter()
            .flat_map(|group| group.categories.iter())
            .find(|c| c.name == category)
            .unwrap_or_else(|| panic!("no category named {:?}", category))
            .event_groups
            .iter()
            .flat_map(|group| group.events.iter().cloned())
            .collect()
    }

    #[test]
    fn every_program_event_carries_its_discipline_id() {
        let program = parse(Html::parse_fragment(PROGRAM)).unwrap();

        let events: Vec<ProgramEvent> = program
            .gender_groups
            .iter()
            .flat_map(|group| group.categories.iter())
            .flat_map(|category| category.event_groups.iter())
            .flat_map(|group| group.events.iter().cloned())
            .collect();

        assert!(!events.is_empty(), "the fixture has no events at all");
        assert!(
            events.iter().all(|event| event.onderdeel_id.is_some()),
            "unresolved program events: {:?}",
            events
                .iter()
                .filter(|event| event.onderdeel_id.is_none())
                .map(|event| event.name.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn program_events_resolve_to_the_ids_the_results_route_expects() {
        let program = parse(Html::parse_fragment(PROGRAM)).unwrap();

        let id_of = |name: &str| {
            program
                .gender_groups
                .iter()
                .flat_map(|group| group.categories.iter())
                .flat_map(|category| category.event_groups.iter())
                .flat_map(|group| group.events.iter())
                .find(|event| event.name == name)
                .unwrap_or_else(|| panic!("the program has no event {:?}", name))
                .onderdeel_id
        };

        // These ids are the ones `/mobile/events/39688/results?onderdeel_id=` filters on,
        // and the same global ids the results tables carry.
        assert_eq!(id_of("100 metres"), Some(12));
        assert_eq!(id_of("800 metres"), Some(6));
        assert_eq!(id_of("4 x 400 metres"), Some(45));
        assert_eq!(id_of("400 metres hurdles (84cm)"), Some(156));
        assert_eq!(id_of("Shot put"), Some(2));
        assert_eq!(id_of("Pole vault"), Some(49));
        assert_eq!(id_of("Triple Jump"), Some(79));

        // The id really is the results-route parameter: 100 metres lives in U18 Men and
        // resolves to the same discipline the 100 m results table is keyed by.
        let u18_men = events_of(&program, "U18 Men");
        assert_eq!(
            u18_men
                .iter()
                .find(|event| event.name == "100 metres")
                .and_then(|event| event.onderdeel_id),
            id_of("100 metres")
        );
    }

    #[test]
    fn hurdle_heights_and_unknown_names_are_not_guessed() {
        // A bare hurdle name fits 155, 156 and 157: the program never prints it without a
        // height, but if it ever does, an id would be a guess.
        assert_eq!(ProgramEvent::new("400 metres hurdles").onderdeel_id, None);
        assert_eq!(ProgramEvent::new("Cricket").onderdeel_id, None);
        assert_eq!(ProgramEvent::new("").onderdeel_id, None);

        // Aliases and the compact spellings go through the same normalisation.
        assert_eq!(ProgramEvent::new("100m").onderdeel_id, Some(12));
        assert_eq!(ProgramEvent::new("polevault").onderdeel_id, Some(49));
    }

    #[test]
    fn the_program_structure_survives_the_typed_events() {
        let program = parse(Html::parse_fragment(PROGRAM)).unwrap();

        assert_eq!(program.gender_groups.len(), 2);
        let categories: Vec<&str> = program
            .gender_groups
            .iter()
            .flat_map(|group| group.categories.iter())
            .map(|category| category.name.as_str())
            .collect();
        assert!(categories.contains(&"U18 Men"));
        assert!(categories.contains(&"U20 Women"));

        let u18_men = events_of(&program, "U18 Men");
        assert!(u18_men.iter().any(|event| event.name == "100 metres"));
    }
}
