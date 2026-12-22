use std::fs::File;
use std::io::Write;
use crate::models::competitions_list::CompetitionsList;
use arc_swap;
use arc_swap::ArcSwapOption;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use reqwest::ClientBuilder;
use scraper::Html;
use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use urlencoding;

pub use crate::models::athlete_by_participant::AthleteByParticipant;
pub use crate::models::athlete_event_result::AthleteEventResults;
use crate::models::athlete_list::AthleteList;
pub use crate::models::athlete_profile_mobile::MobileAthleteProfile;
pub use crate::models::competition_detail_mobile::MobileCompetitionDetail;
pub use crate::models::competition_lookup::CompetitionLookup;
pub use crate::models::competition_program_mobile::MobileCompetitionProgram;
pub use crate::models::competitions_list_mobile::MobileCompetitionsList;
pub use crate::models::event_results_mobile::{
    EventResultRow, EventResultStatus, EventResultsMobile, ResultTable, ResultTables,
};
use crate::models::registrations_list::RegistrationsList;
use crate::traits::CompetitionID;
pub use chrono;
use log::{info, warn};
use rand::RngCore;
pub use scraper;

pub const GIT_VERSION: &str = git_version::git_version!();

/// How far back `resolve_competition` looks for the competition a day belongs to.
///
/// The origin files a competition under the day it starts, so a meeting entered on its second or
/// third day is only visible from a window that begins before it. A week covers every multi-day
/// athletics meeting the calendar has shown so far, and a week of one country's calendar is a
/// handful of entries.
const RESOLVE_LOOKBACK_DAYS: i64 = 7;

#[cfg(test)]
mod tests;

pub mod models;
mod traits;
mod util;
mod components;

use crate::models::competitions_list_web::CompetitionsWebList;
pub use reqwest::{Request, StatusCode};
use crate::models::athlete_profile::AthleteProfile;
use crate::models::registrations_list_web::RegistrationsWebList;

static REQUEST_SENDER: ArcSwapOption<SyncSender<(usize, Request)>> = ArcSwapOption::const_empty();
static STATUS_SENDER: ArcSwapOption<SyncSender<(usize, StatusCode)>> = ArcSwapOption::const_empty();
static REQUEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub fn set_request_callback(
    request_sender: SyncSender<(usize, Request)>,
    status_sender: SyncSender<(usize, StatusCode)>,
) {
    REQUEST_SENDER.store(Some(Arc::new(request_sender)));
    STATUS_SENDER.store(Some(Arc::new(status_sender)));
}

pub(crate) async fn send_request(url: &str) -> anyhow::Result<String> {
    send_request_with_headers(url, &[]).await
}

/// [`send_request`] with extra headers on the outgoing request.
///
/// The only caller that needs this today is the no-cache refetch of a degraded results
/// page in [`get_event_results_mobile`]: the origin intermittently serves that page with
/// every mark cell stripped, and the refetch asks its cache tiers to re-render.
pub(crate) async fn send_request_with_headers(
    url: &str,
    extra_headers: &[(&str, &str)],
) -> anyhow::Result<String> {
    let client = ClientBuilder::new()
        //.danger_accept_invalid_certs(true)
        .build()?;
    let mut builder = client
        .get(url)
        // Without this header the sortData spans are gone so it needs to be here
        .header(
            "User-Agent",
            "Mozilla/5.0 (X11; Linux x86_64; rv:109.0) Gecko/20100101 Firefox/114.0",
        );

    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }

    let req = builder.build()?;

    let id = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);

    if let Some(sender) = REQUEST_SENDER.load().deref() {
        sender.send((id, req.try_clone().unwrap()))?;
    }

    let res = client.execute(req).await?;

    if let Some(sender) = STATUS_SENDER.load().deref() {
        sender.send((id, res.status()))?;
    }

    let text = res.text().await?;

    if text.contains("challenges.cloudflare.com/turnstile")
        || text.contains("Checking your webbrowser")
        || text.contains("Checking your browser")
    {
        anyhow::bail!("athletics.app served an anti-bot challenge page (rate-limited?)");
    }

    if std::env::var("ATN_DUMP_REQ").is_ok() {
        let n = rand::thread_rng().next_u64();

        let mut file = File::create(format!("/tmp/atn_req_{}.html", n))?;
        file.write_all(text.as_bytes())?;
        info!("Dumped request to /tmp/atn_req_{}.html", n);
    }

    Ok(text)
}

#[deprecated]
pub async fn search_competitions(q: &str) -> anyhow::Result<CompetitionsList> {
    let url = format!("https://www.athletics.app/athleteapp.php?page=events&do=searchresults&country_iso2=NL&search={}&predefinedSearchTemplate=0&startDate=-30610225172&endDate=-30610225172&language=en_GB&version=1.16&improvePerformance=0", urlencoding::encode(q));
    let body = send_request(&url).await?;
    models::competitions_list::parse(Html::parse_fragment(&body))
}

pub async fn search_athletes(q: &str) -> anyhow::Result<AthleteList> {
    let url = format!("https://www.athletics.app/athleteapp.php?page=athletes&do=searchresults&name={}&language=en_GB&version=1.16&improvePerformance=0", urlencoding::encode(q));
    let body = send_request(&url).await?;
    models::athlete_list::parse(Html::parse_fragment(&body))
}

/// Fetch the registration list for a competition using the mobile endpoint.
///
/// This is the load-bearing way to list the participants of a competition: `athleteapp.php`
/// answers without a Cloudflare Turnstile challenge, while the web route
/// (`get_competition_registrations_web`) is blocked for most clients. The web variant is a
/// fallback, not the successor — the mobile list is the one the API serves under
/// `/mobile/competitions/:id/registrations`.
pub async fn get_competition_registrations<C: CompetitionID>(
    competition_id: &C,
) -> anyhow::Result<RegistrationsList> {
    let url = format!("https://www.athletics.app/athleteapp.php?page=event&do=registrations&event_id={}&version=1.16&language=en_GB&improvePerformance=0", competition_id.competition_id());
    let body = send_request(&url).await?;
    //println!("{}", body);
    models::registrations_list::parse(Html::parse_fragment(&body))
}

pub async fn get_competition_registrations_web<C: CompetitionID>(
    competition_id: &C,
) -> anyhow::Result<RegistrationsWebList> {
    let url = format!("https://www.athletics.app/wedstrijd/atleten/{}/", competition_id.competition_id());
    let body = send_request(&url).await?;
    models::registrations_list_web::parse(Html::parse_document(&body))
}

pub async fn get_athlete_event_result(participant_id: u32) -> anyhow::Result<AthleteEventResults> {
    let url = format!("https://www.athletics.app/atleet/main/{}/", participant_id);
    let body = send_request(&url).await?;
    //std::fs::write("dump.html", &body).unwrap();
    //panic!("done");
    //dbg!(&body);
    models::athlete_event_result::parse(Html::parse_document(&body))
}

pub async fn get_athlete_profile(athlete_id: u32) -> anyhow::Result<AthleteProfile> {
    let url = format!("https://www.athletics.app/atleet/profiel/{}", athlete_id);
    let body = send_request(&url).await?;
    models::athlete_profile::parse(Html::parse_document(&body))
}

/// Fetch an athlete's profile using the mobile endpoint (bypasses Cloudflare Turnstile).
///
/// This makes two requests:
/// 1. `do=get` to retrieve the athlete's name, club and participation list
/// 2. `do=records` to retrieve personal bests and per-event performance history
///
/// The mobile endpoint provides richer data than the web profile, including
/// wind speed, location, and country for each performance in the history.
///
/// The `do=get` page also carries the athlete's whole participation list — every
/// `deelnemer_id` of every competition they entered, ~180 on a long career — which is the
/// bulk direction of the identity mapping: one profile covers many participants, where
/// [`get_athlete_by_participant`] covers exactly one.
pub async fn get_athlete_profile_mobile(athlete_id: u32) -> anyhow::Result<MobileAthleteProfile> {
    // Fetch athlete name from the profile endpoint
    let name_url = format!(
        "https://www.athletics.app/athleteapp.php?page=athlete&do=get&ranglijst_score_koppel_id={}&language=en_GB&version=1.16",
        athlete_id
    );
    let name_body = send_request(&name_url).await?;
    let athlete_page = Html::parse_fragment(&name_body);
    let name = models::athlete_profile_mobile::parse_name(athlete_page.clone())?;
    let club = components::club::parse(&athlete_page);
    let participations = models::athlete_profile_mobile::parse_participations(&athlete_page);

    // Fetch records (personal bests + history)
    let records_url = format!(
        "https://www.athletics.app/athleteapp.php?page=athlete&do=records&ranglijst_score_koppel_id={}&language=en_GB&version=1.16",
        athlete_id
    );
    let records_body = send_request(&records_url).await?;
    models::athlete_profile_mobile::parse(
        Html::parse_fragment(&records_body),
        athlete_id,
        name,
        club,
        participations,
    )
}

/// Map a per-competition participant id (`deelnemer_id`) to the global athlete id.
///
/// A `deelnemer_id` identifies an athlete inside one competition only; the global
/// id is the `ranglijst_score_koppel_id` that `get_athlete_profile_mobile` accepts.
/// This uses the mobile endpoint that connects the two, which is not protected by
/// Cloudflare Turnstile.
///
/// Fails when the page does not carry exactly one distinct athlete id, rather than
/// guessing which one is meant.
pub async fn get_athlete_by_participant(deelnemer_id: u32) -> anyhow::Result<AthleteByParticipant> {
    let url = format!(
        "https://www.athletics.app/athleteapp.php?page=athlete&do=getbydeelnemerid&deelnemer_id={}&language=en_GB&version=1.16",
        deelnemer_id
    );
    let body = send_request(&url).await?;
    models::athlete_by_participant::parse(Html::parse_fragment(&body), deelnemer_id)
}

/// Search for competitions using the mobile endpoint (bypasses Cloudflare Turnstile).
///
/// Unlike `search_competitions_for_time_period` which uses `feeder.php` (blocked by
/// Cloudflare), this uses the `athleteapp.php` mobile endpoint.
pub async fn search_competitions_mobile(
    country: &str,
    start: NaiveDate,
    end: NaiveDate,
    q: &str,
) -> anyhow::Result<MobileCompetitionsList> {
    let start_ts = NaiveDateTime::new(start, NaiveTime::from_hms_opt(0, 0, 0).unwrap()).and_utc().timestamp();
    let end_ts = NaiveDateTime::new(end, NaiveTime::from_hms_opt(0, 0, 0).unwrap()).and_utc().timestamp();
    let url = format!(
        "https://www.athletics.app/athleteapp.php?page=events&do=searchresults&country_iso2={}&search={}&predefinedSearchTemplate=0&startDate={}&endDate={}&language=en_GB&version=1.16&improvePerformance=0",
        urlencoding::encode(country),
        urlencoding::encode(q),
        start_ts,
        end_ts
    );
    let body = send_request(&url).await?;
    models::competitions_list_mobile::parse(Html::parse_fragment(&body))
}

/// Resolve a competition name + date to the origin's competition id.
///
/// This is the identity bridge a harvested participation needs: the profile page names a
/// competition id only for the athlete's *last* competition (see
/// [`crate::models::competition_lookup`]), so a client that stored 5 000 `deelnemer_id`s as
/// display text can only turn them into crawl targets by asking which competition a name and a
/// day refer to.
///
/// One calendar request around that day, then an exact (case- and whitespace-insensitive) match on
/// the returned entries. Three measured rules shape the request, none of which a caller should
/// have to know:
///
/// * the name is **not** sent as the origin's `search=` term — it dropped `Reusel Meerkampen
///   Loopdriekamp mei 2024` on days whose calendar lists it;
/// * the window is never empty: `startDate == endDate` returned nothing while
///   `2024-05-04..2024-05-06` returned 40238, 40240 and 40330;
/// * the origin files a competition under the day it **starts** — `2024-05-05..2024-05-06`
///   answers nothing although those three run on the 5th — so the window looks a week back.
///
/// [`CompetitionLookup::competition_id`] is `None` unless exactly one competition matches — a
/// name can be shared, and the caller decides what an ambiguous answer is worth.
pub async fn resolve_competition(
    country: &str,
    name: &str,
    date: NaiveDate,
) -> anyhow::Result<CompetitionLookup> {
    let start = date - chrono::Duration::days(RESOLVE_LOOKBACK_DAYS);
    let end = date + chrono::Duration::days(1);
    let entries = search_competitions_mobile(country, start, end, "").await?;
    Ok(models::competition_lookup::lookup(&entries, name, &date.to_string()))
}

/// Fetch competition detail using the mobile endpoint (bypasses Cloudflare Turnstile).
///
/// Returns metadata (name, date, location, description) and the categories table
/// showing which age groups can participate with their available events and pricing.
pub async fn get_competition_detail_mobile(event_id: u32) -> anyhow::Result<MobileCompetitionDetail> {
    let url = format!(
        "https://www.athletics.app/athleteapp.php?page=event&do=get&event_id={}&language=en_GB&version=1.16",
        event_id
    );
    let body = send_request(&url).await?;
    models::competition_detail_mobile::parse(Html::parse_fragment(&body))
}

/// Fetch competition program using the mobile endpoint (bypasses Cloudflare Turnstile).
///
/// Returns the full program: gender groups → age categories → event groups → events.
/// More detailed than the categories table from `get_competition_detail_mobile`.
pub async fn get_competition_program_mobile(event_id: u32) -> anyhow::Result<MobileCompetitionProgram> {
    let url = format!(
        "https://www.athletics.app/athleteapp.php?page=event&do=program&event_id={}&language=en_GB&version=1.16",
        event_id
    );
    let body = send_request(&url).await?;
    models::competition_program_mobile::parse(Html::parse_fragment(&body))
}

/// The marker phrase [`get_event_results_mobile`] fails with when the origin keeps serving
/// a results page with every mark cell stripped, even after the no-cache refetch.
///
/// The worker's `classify_upstream_error` (api-cfworker/src/http_util.rs) matches on this
/// phrase to answer `502 upstream_error` with `Cache-Control: no-store`. That file is
/// compiled standalone (std only) and cannot import this constant, so the two spellings
/// must stay in sync.
pub const MARKS_STRIPPED_MARKER: &str = "every mark stripped";

/// Fetch the results of one competition event, optionally narrowed to one discipline.
///
/// `athleteapp.php?page=event&do=results` renders the whole competition's result tables,
/// which the web route (`/wedstrijd/uitslagenonderdeel/:id/:slug/`) cannot: that one is
/// behind a Cloudflare Turnstile challenge. Adding `onderdeel_id` filters the page down to
/// a single discipline, but the id is **scoped to one competition** (39688 calls the 100 m
/// `12`, 40017 numbers its tables `4880`, …) — take it from that competition's own markup,
/// never from a global list of discipline ids.
///
/// The rows carry both ids the API needs: `participant_id` (`deelnemer_id`, the key
/// `get_athlete_by_participant` accepts) per row, and `athlete_id`, which this page does
/// not have at all — it stays `None` rather than being fabricated, so linking an athlete
/// is one `get_athlete_by_participant` call per participant.
///
/// A payload whose every mark cell is empty while places/points are filled is the origin's
/// degraded render, not a result sheet: it is retried exactly once with
/// `Cache-Control: no-cache` and then refused with an error carrying
/// [`MARKS_STRIPPED_MARKER`]. A payload of no-mark rows that keeps its status text
/// (`NM`/`DNS`) or has neither places nor points is legitimate — a field event where
/// nobody marked, or a competition that has not published results yet — and is returned
/// as-is.
pub async fn get_event_results_mobile(
    event_id: u32,
    onderdeel_id: Option<u32>,
) -> anyhow::Result<EventResultsMobile> {
    let mut url = format!(
        "https://www.athletics.app/athleteapp.php?page=event&do=results&event_id={}&language=en_GB&version=1.16",
        event_id
    );

    if let Some(onderdeel_id) = onderdeel_id {
        url.push_str(&format!("&onderdeel_id={}", onderdeel_id));
    }

    let results = fetch_event_results(&url, event_id, onderdeel_id, &[]).await?;

    if !results.every_mark_stripped() {
        return Ok(results);
    }

    // Degraded render: places and points filled in, not one mark cell with text in it.
    // Refetch exactly once, asking every cache tier for a fresh render; a refetch that
    // comes back stripped too is an upstream failure, not a result sheet.
    warn!(
        "the results page for event_id {} arrived with every mark cell empty while places/points are filled; refetching once with Cache-Control: no-cache",
        event_id
    );

    let results =
        fetch_event_results(&url, event_id, onderdeel_id, &[("Cache-Control", "no-cache")])
            .await?;

    if results.every_mark_stripped() {
        anyhow::bail!(
            "athletics.app served the results for event_id {} with {} on the first request and on a no-cache refetch: refusing to pass off {} rows without a single mark as results",
            event_id,
            MARKS_STRIPPED_MARKER,
            results.rows.len()
        );
    }

    Ok(results)
}

/// One fetch + parse of the results page, with optional extra request headers (the no-cache
/// refetch of a degraded payload).
async fn fetch_event_results(
    url: &str,
    event_id: u32,
    onderdeel_id: Option<u32>,
    extra_headers: &[(&str, &str)],
) -> anyhow::Result<EventResultsMobile> {
    let body = send_request_with_headers(url, extra_headers).await?;
    models::event_results_mobile::parse(Html::parse_fragment(&body), event_id, onderdeel_id)
}

/// List the result tables of a competition: the `onderdeel_id` of every discipline it has
/// published tables for, with the section each table belongs to.
///
/// This is the discovery call for the ids [`get_event_results_mobile`] filters on. They are
/// scoped to one competition and the origin prints them nowhere else — not in the program,
/// not in the detail payload — so a client reads them here once and then asks for the field
/// it wants. A competition that has not opened its startlists yet is not an error: it
/// answers with an empty `tables` list, which the worker serves as a normal, cacheable 200.
pub async fn get_event_results_tables_mobile(event_id: u32) -> anyhow::Result<ResultTables> {
    let url = format!(
        "https://www.athletics.app/athleteapp.php?page=event&do=results&event_id={}&language=en_GB&version=1.16",
        event_id
    );
    let body = send_request(&url).await?;
    models::event_results_mobile::parse_tables(Html::parse_fragment(&body), event_id)
}

pub async fn get_competitions_for_time_period(
    start: NaiveDate,
    end: NaiveDate,
) -> anyhow::Result<CompetitionsWebList> {
    search_competitions_for_time_period(start, end, "").await
}

pub async fn search_competitions_for_time_period(
    start: NaiveDate,
    end: NaiveDate,
    q: &str,
) -> anyhow::Result<CompetitionsWebList> {
    let start = NaiveDateTime::new(start, NaiveTime::from_hms_opt(0, 0, 0).unwrap()).and_utc().timestamp();
    let end = NaiveDateTime::new(end, NaiveTime::from_hms_opt(0, 0, 0).unwrap()).and_utc().timestamp();
    let url = format!("https://www.athletics.app/feeder.php?page=search&do=events&country=NL&event_soort[]=in&event_soort[]=out&search={}&startDate={}&endDate={}", urlencoding::encode(q), start, end);
    let body = send_request(&url).await?;
    models::competitions_list_web::parse(Html::parse_document(&body))
}
