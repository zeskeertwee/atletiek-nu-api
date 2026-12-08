use std::collections::HashMap;
use chrono::NaiveDate;
use log::{error, trace, warn};
use regex::Regex;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use crate::models::competition_registrations_list::{self, CompetitionRegistrationList};
use crate::util::round_float_to_digits;

const REGEX_PB_SORT_DATA: &'static str = r#"([0-9]{4})([0-9]{2})([0-9]{2})([\w\s-]{0,}) \(([\w]{0,})\)"#;
const REGEX_PERFORMANCE: &'static str = r#"([0-9]{0,}):([0-9]{0,})[\.,]([0-9]{0,})([h]{0,})"#;
const REGEX_ATTRIBUTE: &'static str = r#"([\d.,]{0,})\s*(cm|kg|gr)"#;
// The event name may contain a dot, e.g. "10.000 meter" (Dutch thousands separator).
// Without it in the character class the whole graph is silently skipped.
const REGEX_GRAPH_INFO: &'static str = r#"title: \{text: '([\w\d\- .]+)'\},subtitle: \{text: '(\d+) results'\}"#;
const REGEX_GRAPH_POINTS: &'static str = r#"\[Date.UTC\((\d{0,}), (\d{0,}), (\d{0,})\),([\d.]{0,})\]"#;
const REGEX_GRAPH_EVENT_ID: &'static str = r#"tab-pane#([\d-]+)"#;
const REGEX_GRAPH_SPECIFICATION: &'static str = r#"history-scores_([\w\d-]+)_1"#;
const REGEX_DIV_SPECIFICATION: &'static str = r#"specification-container-([\d-]+)-([al\d-]+)"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AthleteProfile {
    pub name: String,
    pub personal_bests: Vec<PersonalBestItem>,
    pub graphs: Vec<EventGraph>,
    pub competitions: CompetitionRegistrationList
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalBestItem {
    pub event: String,
    /// The numeric performance: seconds for running events, metres for field events.
    ///
    /// `None` when athletics.app served a mark that is not a performance: a placeholder such as
    /// `h` (a hand-measured marker without a value, which is why the page reports the padding
    /// artefact `0:h,0`) or an empty cell. A single unreadable mark must not fail the whole
    /// profile, so such a row is kept with `"performance": null` and its raw text in
    /// `display_performance`; clients can filter on `performance == null`.
    pub performance: Option<f32>,
    pub wind_speed: Option<f32>,
    pub display_performance: String,
    pub hand_measured: bool,
    pub location: String,
    pub country: String,
    pub date: NaiveDate,
    pub not_important: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute: Option<EventAttribute>
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum EventAttribute {
    Height(f32),
    UnknownHeight,
    Weight(f32),
    All
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventGraph {
    pub specification: EventAttribute,
    pub event: String,
    pub event_id: i32,
    pub points: Vec<(NaiveDate, f32)>
}

pub fn parse(html: Html) -> anyhow::Result<AthleteProfile> {
    let pb_table_row_selector = Selector::parse("div#records > table#persoonlijkerecords > tbody > tr").unwrap();
    let td_selector = Selector::parse("td").unwrap();
    let sort_span_selector = Selector::parse("span.sortData").unwrap();
    let subtext_span_selector = Selector::parse("span.subtext").unwrap();
    let span_selector = Selector::parse("span").unwrap();
    let graph_selector = Selector::parse("div#graphTabs > div").unwrap();
    let script_selector = Selector::parse("script").unwrap();
    let spec_div_selector = Selector::parse("div > a.specification-selector").unwrap();
    let page_title_selector = Selector::parse("div.pageTitle").unwrap();
    let re_pb_data = Regex::new(REGEX_PB_SORT_DATA).unwrap();
    let re_performance = Regex::new(REGEX_PERFORMANCE).unwrap();
    let re_graph_info = Regex::new(REGEX_GRAPH_INFO).unwrap();
    let re_graph_points = Regex::new(REGEX_GRAPH_POINTS).unwrap();
    let re_graph_event_id = Regex::new(REGEX_GRAPH_EVENT_ID).unwrap();
    let re_graph_spec = Regex::new(REGEX_GRAPH_SPECIFICATION).unwrap();
    let re_div_spec = Regex::new(REGEX_DIV_SPECIFICATION).unwrap();

    let mut name = String::new();
    let mut page_title_texts = html
        .select(&page_title_selector)
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing div.pageTitle on profile page"))?
        .text();
    while name.is_empty() {
        let next = page_title_texts
            .next()
            .ok_or_else(|| anyhow::anyhow!("empty text in div.pageTitle"))?;
        name = next.trim().replace("  ", " ");
    }

    let competitions = competition_registrations_list::parse(html.root_element())?;
    let mut personal_bests = Vec::new();

    for row in html.select(&pb_table_row_selector) {
        let mut cells = row.select(&td_selector);
        let mut item = PersonalBestItem {
            event: String::new(),
            performance: None,
            wind_speed: None,
            display_performance: String::new(),
            hand_measured: false,
            location: String::new(),
            country: String::new(),
            date: NaiveDate::from_ymd_opt(0, 1, 1).unwrap(),
            not_important: false,
            attribute: None,
        };

        item.not_important = row.value().attr("class")
            .map(|c| c.contains("notThatImportant"))
            .unwrap_or(false);

        item.event = {
            let element = cells.next()
                .ok_or_else(|| anyhow::anyhow!("missing event cell in PB row"))?;

            for i in element.select(&subtext_span_selector) {
                let text = i.text().next().unwrap_or_default().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                trace!("Got attribute {}", text);
                match text.to_lowercase().as_str() {
                    "manual" => {
                        item.hand_measured = true
                    },
                    "unknown height" => {
                        item.attribute = Some(EventAttribute::UnknownHeight)
                    },
                    x => {
                        if !(x.contains("cm") || x.contains("gr") || x.contains("kg")) {
                            warn!("Unexpected attribute: {}", x);
                            continue;
                        }
                        item.attribute = parse_attribute(x);
                    }
                }
            }

            element.text().next().unwrap_or_default().trim().to_string()
        };

        {
            let element = cells.next()
                .ok_or_else(|| anyhow::anyhow!("missing performance cell in PB row"))?;
            let performance_text = element.text()
                .next()
                .unwrap_or_default()
                .trim();
            item.display_performance = performance_text.to_string();

            // A mark we cannot read (a placeholder such as `h`) only costs this row its numeric
            // value: the entry is kept with `performance: None` and the raw text above, so one bad
            // mark never fails the whole profile.
            match parse_performance(&re_performance, performance_text) {
                Some((performance, hand_measured)) => {
                    item.performance = Some(performance);
                    // the mark carries an 'h' suffix when it is hand measured
                    item.hand_measured = hand_measured;
                    trace!("Parsed performance {:?} to {:?} hand measured {}", performance_text, item.performance, item.hand_measured);
                }
                None => {
                    item.performance = None;
                    warn!("Unparseable performance mark {:?} for event {:?}, keeping it with a null performance", performance_text, item.event);
                }
            }

            if let Some(Some(span)) = element.select(&subtext_span_selector).next().map(|v| v.select(&span_selector).next()) {
                let text = span.text().next().unwrap_or_default();
                item.wind_speed = crate::components::wind_speed::parse(text);
                trace!("Got wind speed text {} -> {:?}", text, item.wind_speed);
            }
        }

        {
            let element = cells.next()
                .ok_or_else(|| anyhow::anyhow!("missing date/location cell in PB row"))?;
            let span = element.select(&sort_span_selector).next()
                .ok_or_else(|| anyhow::anyhow!("missing sortData span in PB date cell"))?;
            let data_text = span.value().attr("data")
                .ok_or_else(|| anyhow::anyhow!("missing data attribute on sortData span"))?
                .to_string();

            trace!("Got pb sort text {}", data_text);

            let captures = re_pb_data.captures_iter(&data_text).next()
                .ok_or_else(|| anyhow::anyhow!("PB sort data regex did not match: {}", data_text))?;
            item.date = NaiveDate::from_ymd_opt(
                captures[1].parse()?,
                captures[2].parse()?,
                captures[3].parse()?
            ).ok_or_else(|| anyhow::anyhow!("invalid date in PB sort data"))?;
            item.location = captures[4].to_string();
            item.country = captures[5].to_string();
        }

        personal_bests.push(item);
    }

    let mut graphs = Vec::new();

    let mut specs: HashMap<String, EventAttribute> = HashMap::new();

    for graph in html.select(&graph_selector) {
        for div in graph.select(&spec_div_selector) {
            let Some(target) = div.value().attr("data-target") else {
                trace!("skipping spec div: missing data-target attribute");
                continue;
            };
            let (event_id, spec) = {
                let Some(captures) = re_div_spec.captures_iter(target).next() else {
                    trace!("skipping spec div: div_spec regex did not match: {:?}", target);
                    continue;
                };
                (captures[1].to_string(), captures[2].to_string())
            };
            let Some(text) = div.text().next() else {
                trace!("skipping spec div: no text content (event_id={}, spec={})", event_id, spec);
                continue;
            };
            let attr = match text {
                "Everything" => EventAttribute::All,
                _ => parse_attribute(text).unwrap_or(EventAttribute::All),
            };
            trace!("Found spec {} for event {} -> {:?}", spec, event_id, attr);
            if specs.insert(spec.clone(), attr).is_some() {
                warn!("spec id collision on {}", spec);
            }
        }
    }
    // we want to get all the specs first

    for graph in html.select(&graph_selector) {
        for script in graph.select(&script_selector) {
            let html = script.inner_html();

            let text = html.trim().replace("\t", "").replace("\n", "");

            let (event_name, point_count) = {
                let Some(captures) = re_graph_info.captures_iter(&text).next() else {
                    trace!("skipping graph script: graph_info regex did not match");
                    continue;
                };
                (captures[1].to_string(), captures[2].parse::<usize>().unwrap_or(0))
            };
            let Some(event_id_cap) = re_graph_event_id.captures_iter(&text).next() else {
                trace!("skipping graph script: graph_event_id regex did not match (event={})", event_name);
                continue;
            };
            let event_id = event_id_cap[1].to_string();
            let Some(spec_cap) = re_graph_spec.captures_iter(&text).next() else {
                trace!("skipping graph script: graph_spec regex did not match (event={}, event_id={})", event_name, event_id);
                continue;
            };
            let specification = spec_cap[1].to_string();
            trace!("Found graph for {}, {} points (event id {}, spec {})", event_name, point_count, event_id, specification);

            let mut points = Vec::new();

            for point in re_graph_points.captures_iter(&text) {
                trace!("Point capture {} {} {} {}", point[1].to_string(), point[2].to_string(), point[3].to_string(), point[4].to_string());
                let (Ok(year), Ok(month), Ok(day), Ok(performance)) = (
                    point[1].parse::<i32>(),
                    point[2].parse::<u32>(),
                    point[3].parse::<u32>(),
                    point[4].parse::<f32>(),
                ) else {
                    trace!("skipping graph point: failed to parse one of year/month/day/performance ({:?},{:?},{:?},{:?})",
                        &point[1], &point[2], &point[3], &point[4]);
                    continue;
                };
                let Some(date) = NaiveDate::from_ymd_opt(year, month + 1, day) else {
                    trace!("skipping graph point: invalid date y={} m={} d={}", year, month + 1, day);
                    continue;
                }; // JS months are 0-based

                points.push((date, performance));
            }

            graphs.push(EventGraph {
                specification: {
                    if specification == event_id {
                        EventAttribute::All
                    } else {
                        specs.get(&specification).cloned().unwrap_or(EventAttribute::All)
                    }
                },
                event_id: event_id.parse().unwrap_or(0),
                event: event_name,
                points
            })
        }
    }

    Ok(AthleteProfile {
        name, personal_bests, competitions, graphs
    })
}

/// Parses one personal-best mark as athletics.app renders it, e.g. `12,34`, `1:02,34`, `6,05`
/// (field event) or `12,3h` (hand measured).
///
/// Returns the value in seconds (or the plain number for field events) plus whether the mark is
/// hand measured, and `None` when the mark is not a performance at all — the placeholder `h`,
/// an empty cell, anything without a digit. That `None` is what keeps one malformed row from
/// taking the whole profile down (issue: `... performance regex did not match: 0:h,0`).
fn parse_performance(re_performance: &Regex, text: &str) -> Option<(f32, bool)> {
    if !text.chars().any(|c| c.is_ascii_digit()) {
        // nothing that could be a mark, don't let the padding below invent a 0.00
        return None;
    }

    // prepend 0: for a little bit of regex hacking so the first group always captures
    // even if there is no : in the text (e.g. when it's a distance)
    let mut padded_performance_text = String::from("0:");
    padded_performance_text.push_str(text);
    padded_performance_text.push_str(",0");
    trace!("Got performance text {} -> {}", text, padded_performance_text);

    let captures = re_performance.captures_iter(&padded_performance_text).next()?;

    let minutes = captures[1].parse::<u32>().ok()?;
    let seconds = captures[2].parse::<u32>().ok()?;
    let milliseconds = captures[3].parse::<u32>().ok()?;
    let ms_accuracy = captures[3].len();

    // contains 'h' if hand measured
    let hand_measured = !captures[4].is_empty();

    let performance = round_float_to_digits(
        minutes as f32 * 60.0 + seconds as f32 + milliseconds as f32 / f32::powi(10.0, ms_accuracy as _),
        3,
    );

    Some((performance, hand_measured))
}

fn parse_attribute(text: &str) -> Option<EventAttribute> {
    let re_attribute = Regex::new(REGEX_ATTRIBUTE).unwrap();

    let captures = re_attribute.captures_iter(&text).next()?;
    let value: f32 = captures[1].replace(',', ".").parse().ok()?;
    match captures[2].to_string().as_str() {
        "cm" => Some(EventAttribute::Height(value / 100.0)),
        "gr" => Some(EventAttribute::Weight(value / 1000.0)),
        "kg" => Some(EventAttribute::Weight(value)),
        x => { error!("Unexpected value in capture group: {}", x); None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal profile page containing a single graph tab.
    fn profile_with_graph(script: &str) -> Html {
        Html::parse_document(&format!(
            r#"<html><body>
                <div class="pageTitle">Test Atleet</div>
                <div id="graphTabs"><div><script>{}</script></div></div>
            </body></html>"#,
            script
        ))
    }

    #[test]
    fn graph_event_name_with_dot_is_parsed() {
        // athletics.app names the 10 km event "10.000 meter". The dot used to make
        // REGEX_GRAPH_INFO fail, which silently dropped the graph from the response
        // (issue #17).
        let script = "title: {text: '10.000 meter'},subtitle: {text: '12 results'}\
                      tab-pane#42 history-scores_42_1 [Date.UTC(2020, 4, 3),1880.5]";
        let profile = parse(profile_with_graph(script)).unwrap();

        assert_eq!(profile.graphs.len(), 1);
        assert_eq!(profile.graphs[0].event, "10.000 meter");
        assert_eq!(profile.graphs[0].event_id, 42);
        assert_eq!(profile.graphs[0].points.len(), 1);
    }

    #[test]
    fn graph_event_name_without_dot_still_parses() {
        let script = "title: {text: '100 meter'},subtitle: {text: '3 results'}\
                      tab-pane#6 history-scores_6_1 [Date.UTC(2019, 0, 5),12.34]";
        let profile = parse(profile_with_graph(script)).unwrap();

        assert_eq!(profile.graphs.len(), 1);
        assert_eq!(profile.graphs[0].event, "100 meter");
        assert_eq!(profile.graphs[0].event_id, 6);
    }

    /// The desktop profile of athlete 862577, whose personal-best table contains a mark the
    /// parser cannot read. See the header of the fixture for how much of it is a reconstruction.
    const PROFILE_862577_HTML: &str = include_str!("../../test-data/athlete_profile_862577.html");

    /// Builds a profile page with the given personal-best rows in the real table shape
    /// (`div#records > table#persoonlijkerecords > tbody > tr`).
    fn profile_with_pb_rows(rows: &str) -> Html {
        Html::parse_document(&format!(
            r#"<html><body>
                <div class="pageTitle">Test Atleet</div>
                <div id="records">
                    <table id="persoonlijkerecords"><tbody>{}</tbody></table>
                </div>
            </body></html>"#,
            rows
        ))
    }

    fn pb_row(event: &str, mark: &str, sort_data: &str) -> String {
        format!(
            r#"<tr>
                <td>{}</td>
                <td>{}</td>
                <td><span class="sortData" data="{}">datum</span></td>
            </tr>"#,
            event, mark, sort_data
        )
    }

    fn assert_performance(actual: Option<f32>, expected: f32) {
        let actual = actual.expect("expected a numeric performance");
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {}, got {}",
            expected,
            actual
        );
    }

    #[test]
    fn athlete_profile_862577_parses_to_ok_with_personal_bests() {
        // This profile used to fail as a whole with
        // `Scraping error: performance regex did not match: 0:h,0`, because one placeholder mark
        // aborted the document. It must parse, with every row kept.
        let profile = parse(Html::parse_document(PROFILE_862577_HTML)).unwrap();

        assert!(
            !profile.personal_bests.is_empty(),
            "expected personal bests, got an empty array"
        );

        // the placeholder from the report survives as a row with raw text and no number
        let placeholder = profile.personal_bests.iter()
            .find(|pb| pb.display_performance == "h")
            .expect("expected the hand-measured placeholder row");
        assert_eq!(placeholder.performance, None);
        assert_eq!(placeholder.event, "800 meter");
        assert_eq!(placeholder.date, NaiveDate::from_ymd_opt(2021, 9, 25).unwrap());
        assert_eq!(placeholder.location, "Venlo");
        assert_eq!(placeholder.country, "NLD");

        // the readable marks are unaffected
        let hundred = profile.personal_bests.iter()
            .find(|pb| pb.event == "100 meter")
            .expect("expected the 100 meter row");
        assert_performance(hundred.performance, 11.42);
        assert_eq!(hundred.display_performance, "11,42");
        assert_eq!(hundred.wind_speed, Some(1.2));

        let four_hundred = profile.personal_bests.iter()
            .find(|pb| pb.event == "400 meter")
            .expect("expected the 400 meter row");
        assert_performance(four_hundred.performance, 62.34);

        let shot_put = profile.personal_bests.iter()
            .find(|pb| pb.event == "Shot put")
            .expect("expected the shot put row");
        assert_performance(shot_put.performance, 8.45);
        assert_eq!(shot_put.attribute, Some(EventAttribute::Weight(4.0)));

        let hand_measured = profile.personal_bests.iter()
            .find(|pb| pb.event == "200 meter")
            .expect("expected the 200 meter row");
        assert_performance(hand_measured.performance, 26.4);
        assert!(hand_measured.hand_measured);
        assert!(hand_measured.not_important);
    }

    #[test]
    fn placeholder_mark_0_h_0_is_null_not_an_error() {
        // `h` is what athletics.app serves for a hand measurement without a value; the parser
        // pads it to "0:h,0", which REGEX_PERFORMANCE cannot read. That must cost the row its
        // number only, not the whole document.
        let html = profile_with_pb_rows(&format!(
            "{}{}",
            pb_row("800 meter", "h", "20160609Venlo (NLD)"),
            pb_row("100 meter", "11,42", "20210506Beuningen (NLD)"),
        ));

        let profile = parse(html).expect("one unreadable mark must not fail the profile");

        assert_eq!(profile.personal_bests.len(), 2);

        let placeholder = &profile.personal_bests[0];
        assert_eq!(placeholder.performance, None);
        assert_eq!(placeholder.display_performance, "h");
        assert_eq!(placeholder.date, NaiveDate::from_ymd_opt(2016, 6, 9).unwrap());
        assert_eq!(placeholder.location, "Venlo");
        assert_eq!(placeholder.country, "NLD");

        // and the row after it is still parsed normally
        assert_performance(profile.personal_bests[1].performance, 11.42);
    }

    #[test]
    fn empty_and_textual_marks_are_null_not_zero() {
        // an empty cell and a textual mark used to be an error (or would have become 0.00);
        // neither is a performance, so both become null
        let html = profile_with_pb_rows(&format!(
            "{}{}",
            pb_row("800 meter", "", "20160609Venlo (NLD)"),
            pb_row("1500 meter", "DNS", "20160609Venlo (NLD)"),
        ));

        let profile = parse(html).unwrap();

        assert_eq!(profile.personal_bests.len(), 2);
        assert_eq!(profile.personal_bests[0].performance, None);
        assert_eq!(profile.personal_bests[0].display_performance, "");
        assert_eq!(profile.personal_bests[1].performance, None);
        assert_eq!(profile.personal_bests[1].display_performance, "DNS");
    }

    #[test]
    fn performance_marks_with_and_without_minutes() {
        // the shapes athletics.app actually serves, including the hand-measured 'h' suffix
        let re = Regex::new(REGEX_PERFORMANCE).unwrap();

        assert_eq!(parse_performance(&re, "12,34"), Some((12.34, false)));
        assert_eq!(parse_performance(&re, "1:02,34"), Some((62.34, false)));
        assert_eq!(parse_performance(&re, "6,05"), Some((6.05, false)));
        assert_eq!(parse_performance(&re, "12,3h"), Some((12.3, true)));
        assert_eq!(parse_performance(&re, "h"), None);
        assert_eq!(parse_performance(&re, ""), None);
    }
}
