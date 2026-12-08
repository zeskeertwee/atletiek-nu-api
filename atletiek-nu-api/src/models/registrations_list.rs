use regex::Regex;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

use crate::util::decode_html_entities;

// Captures the ID in the first capture group
const REGEX_PARTICIPANT_ID: &'static str = r#"deelnemer_id=([\d]{1,})"#;
const REGEX_CATEGORY_AND_CLUB: &'static str = r#"([\s\S]{1,}) \| ([\s\S]{1,})"#;
const REGEX_CATEGORY_CLUB_AND_TEAM: &'static str =
    r#"([\s\S]{1,}) \| ([\s\S]{1,}) \| ([\s\S]{1,})"#;

pub type RegistrationsList = Vec<RegistrationsListElement>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrationsListElement {
    pub participant_id: u32,
    pub name: String,
    pub category: String,
    pub club_name: String,
    pub team_name: Option<String>,
    pub events: Vec<String>,
    pub out_of_competition: bool
}

pub fn parse(html: Html) -> anyhow::Result<RegistrationsList> {
    let script_selector = Selector::parse("script.list-content-registrations").unwrap();
    let selector = Selector::parse("li > a").unwrap();
    let info_selector = Selector::parse("div.item-inner > div.item-title").unwrap();
    let event_selector = Selector::parse("div.item-inner > div.item-after").unwrap();
    let re_participant_id = Regex::new(REGEX_PARTICIPANT_ID).unwrap();
    let re_cat_and_club = Regex::new(REGEX_CATEGORY_AND_CLUB).unwrap();
    let re_cat_club_and_team = Regex::new(REGEX_CATEGORY_CLUB_AND_TEAM).unwrap();

    let script = html
        .select(&script_selector)
        .next()
        .unwrap()
        .inner_html()
        .replace("&lt;", "<")
        .replace("&gt;", ">");

    let mut res = Vec::new();
    for i in Html::parse_fragment(&script).select(&selector) {
        let info_element = i.select(&info_selector).next().unwrap();
        let event_element = i.select(&event_selector).next().unwrap();

        let onclick = i.value().attr("onclick").unwrap();
        let participant_id: u32 =
            re_participant_id.captures_iter(onclick).next().unwrap()[1].parse()?;

        // The list lives inside a `<script>` element and is escaped twice by the origin,
        // so a name arrives as "Bibi van &#039;t Veld" and has to be decoded here: the
        // `&lt;` / `&gt;` unescaping above only restores the tags.
        let info_texts: Vec<String> = info_element
            .text()
            .map(decode_html_entities)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect();

        let name = info_texts[0].trim().replace("  ", " ");
        let ooc = info_texts[1] == "(OoC)";

        // 1 if not OoC and 2 if OoC
        let cat_and_club = &info_texts[ooc as usize + 1];

        let (category, club_name, mut team_name) =
            match re_cat_club_and_team.captures_iter(&cat_and_club).next() {
                Some(x) => (
                    x[1].trim().replace("  ", " ").to_string(),
                    x[2].trim().replace("  ", " ").to_string(),
                    Some(x[3].trim().replace("  ", " ").to_string()),
                ),
                None => {
                    let captures = re_cat_and_club.captures_iter(&cat_and_club).next().unwrap();
                    (
                        captures[1].trim().replace("  ", " ").to_string(),
                        captures[2]
                            .trim()
                            .replace("|", "")
                            .replace("  ", " ")
                            .to_string(),
                        None,
                    )
                }
            };

        if info_texts.len() == 3 + ooc as usize {
            team_name = Some(info_texts[2 + ooc as usize].to_string());
        }

        let events: Vec<String> = event_element
            .text()
            .map(decode_html_entities)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect();

        res.push(RegistrationsListElement {
            participant_id,
            name: name.to_string(),
            category,
            club_name,
            team_name,
            events,
            out_of_competition: ooc
        })
    }

    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape the origin serves: the list as literal markup inside a `<script>`
    /// element, with every field already escaped once by the origin. `inner_html()`
    /// escapes the ampersands again, and the second parse decodes them once, so this
    /// parser receives `"Bibi van &#039;t Veld"` and `"Prins Hendrik &amp; co"` — the two
    /// values that used to reach the JSON undecoded.
    const LIST: &str = r##"
        <script class="list-content-registrations">
        <ul class="list">
            <li>
                <a href="#" onclick="openAthlete(event, this, -1, 1, 'participant', 'deelnemer_id=1768105');">
                    <div class="item-inner">
                        <div class="item-title">Bibi van &#039;t Veld<div class="subtext">U18-W | CAV Energie</div></div>
                        <div class="item-after"><span>800m</span><span>4x400m</span></div>
                    </div>
                </a>
            </li>
            <li>
                <a href="#" onclick="openAthlete(event, this, -1, 1, 'participant', 'deelnemer_id=1750070');">
                    <div class="item-inner">
                        <div class="item-title">Tim van der Bruggen<div class="subtext">U20-M | Prins Hendrik &amp; co</div></div>
                        <div class="item-after"><span>400mH</span></div>
                    </div>
                </a>
            </li>
        </ul>
        </script>
    "##;

    #[test]
    fn registration_names_are_html_decoded() {
        let registrations = parse(Html::parse_fragment(LIST)).unwrap();

        assert_eq!(registrations.len(), 2);

        let first = &registrations[0];
        assert_eq!(first.participant_id, 1768105);
        assert_eq!(first.name, "Bibi van 't Veld");
        assert_eq!(first.category, "U18-W");
        assert_eq!(first.club_name, "CAV Energie");
        assert_eq!(first.events, vec!["800m".to_string(), "4x400m".to_string()]);

        let second = &registrations[1];
        assert_eq!(second.participant_id, 1750070);
        assert_eq!(second.name, "Tim van der Bruggen");
        assert_eq!(second.club_name, "Prins Hendrik & co");
        assert_eq!(second.events, vec!["400mH".to_string()]);
    }

    #[test]
    fn a_name_without_entities_is_untouched() {
        let plain = LIST.replace("Bibi van &#039;t Veld", "Bibi van Veld");

        let registrations = parse(Html::parse_fragment(&plain)).unwrap();

        assert_eq!(registrations[0].name, "Bibi van Veld");
    }
}
