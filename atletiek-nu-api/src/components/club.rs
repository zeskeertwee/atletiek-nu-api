//! The athlete's club, read from the `Club` row both mobile athlete pages carry.
//!
//! The profile page (`athleteapp.php?page=athlete&do=get`) and the by-participant page
//! (`do=getbydeelnemerid`) both show the athlete's club twice: in the summary block under
//! the athlete header and again in the bio tab, as a `div.row.page-content-white` whose
//! `div.col-40` label reads `Club` (the pages are requested with `language=en_GB`):
//!
//! ```html
//! <div class="row page-content-white" style="margin-top: 5px">
//!     <div class="col-40 small-30 text-color-gray">Club</div>
//!     <div class="col-60 small-70" style="font-weight: 600;">Phanos</div>
//! </div>
//! ```
//!
//! The rendered competition block carries a `Vereniging` row as well, but that is the club
//! the athlete represented in that one participation — not the athlete's club — so only the
//! `Club` label is matched, never `Vereniging`.

use scraper::{Html, Selector};

const SELECTOR_ROW: &str = "div.row.page-content-white";
const SELECTOR_ROW_LABEL: &str = "div.col-40";
const SELECTOR_ROW_VALUE: &str = "div.col-60";

/// The athlete's club, or `None` when the page lists no `Club` row with a value.
///
/// The first matching row in document order wins: the summary block precedes the bio tab
/// and the two copies agree. A `Club` row without a value is skipped so the second copy
/// can still answer.
pub fn parse(html: &Html) -> Option<String> {
    let row_sel = Selector::parse(SELECTOR_ROW).unwrap();
    let label_sel = Selector::parse(SELECTOR_ROW_LABEL).unwrap();
    let value_sel = Selector::parse(SELECTOR_ROW_VALUE).unwrap();

    for row in html.select(&row_sel) {
        let label = row
            .select(&label_sel)
            .next()
            .map(|element| normalize_whitespace(&element.text().collect::<String>()))
            .unwrap_or_default();
        if !label.eq_ignore_ascii_case("club") {
            continue;
        }

        let club = row
            .select(&value_sel)
            .next()
            .map(|element| normalize_whitespace(&element.text().collect::<String>()))
            .unwrap_or_default();
        if !club.is_empty() {
            return Some(club);
        }
    }

    None
}

/// Collapses the template indentation around the value into single spaces.
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_club_row() {
        let html = Html::parse_fragment(
            r#"<div class="row page-content-white" style="margin-top: 5px">
                 <div class="col-40 small-30 text-color-gray">Club</div>
                 <div class="col-60 small-70" style="font-weight: 600;">
                     Haag Atletiek
                 </div>
               </div>"#,
        );

        assert_eq!(parse(&html).as_deref(), Some("Haag Atletiek"));
    }

    #[test]
    fn ignores_the_per_participation_vereniging_row() {
        // The competition block's `Vereniging` is the club for that one participation,
        // not the athlete's club, so a page that only carries it answers no club.
        let html = Html::parse_fragment(
            r#"<div class="competitionContent_abc">
                 <div class="row page-content-white">
                   <div class="col-40">Vereniging</div>
                   <div class="col-60">AV Generaal Michaelis</div>
                 </div>
               </div>"#,
        );

        assert_eq!(parse(&html), None);
    }

    #[test]
    fn skips_a_club_row_without_a_value() {
        let html = Html::parse_fragment(
            r#"<div class="row page-content-white">
                 <div class="col-40">Club</div>
                 <div class="col-60"></div>
               </div>
               <div class="row page-content-white">
                 <div class="col-40">Club</div>
                 <div class="col-60">Phanos</div>
               </div>"#,
        );

        assert_eq!(parse(&html).as_deref(), Some("Phanos"));
    }

    #[test]
    fn answers_none_without_a_club_row() {
        let html = Html::parse_fragment(
            r#"<div class="row page-content-white">
                 <div class="col-40">Nationality</div>
                 <div class="col-60">Netherlands</div>
               </div>"#,
        );

        assert_eq!(parse(&html), None);
    }
}
