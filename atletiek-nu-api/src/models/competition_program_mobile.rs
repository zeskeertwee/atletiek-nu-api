//! Parser for the mobile competition program endpoint:
//! `athleteapp.php?page=event&do=program&event_id=<id>`
//!
//! This endpoint is NOT protected by Cloudflare Turnstile.
//! It returns the full program: gender groups → age categories → event groups → events.
//! More detailed than the `do=get` categories table.
//!
//! Every event is the discipline name the program prints (`100 metres`,
//! `400 metres hurdles (91cm)`). The page carries no ids of its own, and `onderdeel_id` is
//! scoped to one competition, so resolving one from a name would hand out ids that filter to
//! nothing — a client that needs one reads that competition's tables from
//! `/mobile/events/<event_id>/results`.

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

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
    /// The disciplines as the program prints them (`"100 metres"`, `"400 metres hurdles (91cm)"`).
    ///
    /// There is no `onderdeel_id` here on purpose: this endpoint carries no ids, and
    /// `onderdeel_id` is scoped to one competition (`39688` uses `12` for the 100 m, while
    /// `40017` uses its own `4880` for a 60 m table), so resolving it from the name would
    /// emit ids that filter to nothing. A client that needs one reads the tables of that
    /// competition from `/mobile/events/<event_id>/results`.
    pub events: Vec<String>,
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

                    // Events
                    let events: Vec<String> = inner_group
                        .select(&inner_item_sel)
                        .filter_map(|li| {
                            li.select(&item_title_sel)
                                .next()
                                .map(|t| t.text().collect::<String>().trim().to_string())
                        })
                        .filter(|s| !s.is_empty())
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

    fn events_of<'a>(program: &'a MobileCompetitionProgram, category: &str) -> Vec<&'a str> {
        program
            .gender_groups
            .iter()
            .flat_map(|group| group.categories.iter())
            .find(|c| c.name == category)
            .unwrap_or_else(|| panic!("no category named {:?}", category))
            .event_groups
            .iter()
            .flat_map(|group| group.events.iter())
            .map(|event| event.as_str())
            .collect()
    }

    #[test]
    fn program_events_are_the_discipline_names() {
        let program = parse(Html::parse_fragment(PROGRAM)).unwrap();

        let u18_men = events_of(&program, "U18 Men");
        assert!(u18_men.contains(&"100 metres"));
        assert!(u18_men.contains(&"400 metres hurdles (84cm)"));
        assert!(u18_men.contains(&"Shot put"));
    }

    #[test]
    fn the_program_structure_is_gender_to_category_to_event_group() {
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

        let labels: Vec<&str> = program
            .gender_groups
            .iter()
            .flat_map(|group| group.categories.iter())
            .flat_map(|category| category.event_groups.iter())
            .map(|group| group.label.as_str())
            .collect();
        assert!(labels.contains(&"Track Events"));
        assert!(labels.contains(&"Field Events"));
    }
}
