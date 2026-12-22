mod http_util;

use std::collections::HashMap;
use worker::*;
use atletiek_nu_api::chrono::{Duration, NaiveDate, offset, ParseError, DateTime, Utc};
use urlencoding;
use console_error_panic_hook;

use atletiek_nu_api::models::registrations_list::RegistrationsListElement;
use http_util::{DataClass, ErrorKind};

const GIT_VERSION: &str = git_version::git_version!();

const CACHE_CONTROL_NO_STORE: &str = "no-store";

fn parse_naive_date(s: &str) -> std::result::Result<NaiveDate, ParseError> {
    NaiveDate::parse_from_str(&s, "%Y-%m-%d")
}

fn format_http_timestamp(time: DateTime<Utc>) -> String {
    time.format("%a, %d %b %Y %H:%M:%S %Z").to_string()
}

/// The body of `GET /mobile/competitions/:id/registrations`:
/// `{"competition_id":39688,"limit":200,"participants":[…],"next_cursor":"v1-…"|null}`.
///
/// `participants` is one page of the registration list ordered by `participant_id`, so the same
/// cursor over unchanged upstream data always yields the same slice. `next_cursor` is the opaque
/// cursor of the following page (`null` on the last page) and is mirrored in the `Link` header.
/// The bare array survives on the legacy `/v1/competitions/registrations/:id` alias.
#[derive(serde::Serialize)]
struct RegistrationsPage<'a> {
    competition_id: u32,
    limit: usize,
    participants: &'a [RegistrationsListElement],
    next_cursor: Option<String>,
}

/// The one and only error constructor.
///
/// Every error is a JSON body `{"error": ..., "kind": ..., "retry_after": ...}` with
/// `Cache-Control: no-store` (never `no-cache`: an error must not be stored at all) and, when a
/// retry is meaningful, a `Retry-After` header. Errors are never written to `caches.default`.
fn error_response(
    status: u16,
    kind: &str,
    message: impl Into<String>,
    retry_after: Option<u64>,
) -> Result<Response> {
    let body = http_util::error_body(&message.into(), kind, retry_after);

    let headers = Headers::new();
    headers.set("Content-Type", "application/json")?;
    headers.set("Cache-Control", CACHE_CONTROL_NO_STORE)?;
    if let Some(seconds) = retry_after {
        headers.set("Retry-After", &seconds.to_string())?;
    }

    Ok(Response::builder()
        .with_status(status)
        .with_headers(headers)
        .fixed(body.into_bytes()))
}

/// Map a scraper failure onto a structured error: an anti-bot challenge becomes
/// `503 upstream_blocked` + `Retry-After: 300`, a Cloudflare `error code: 1102` becomes
/// `500 internal` with `retry_after: 60`, a results page that kept arriving with every mark
/// stripped — even after the scraper's single no-cache refetch — becomes `502 upstream_error`
/// (so a client can tell "degraded upstream, retry later" apart from a plain parse failure),
/// and every other scraping/parse failure becomes `500 upstream_error`.
///
/// Every error goes through [`error_response`], which sets `Cache-Control: no-store`, and
/// `main` only writes 2xx responses to `caches.default` (`cacheable_response` passes non-2xx
/// through untouched), so the 502 is never stored — the next request re-asks the origin
/// instead of being served a cached failure.
fn map_scraper_error(msg: &str) -> Result<Response> {
    let failure = http_util::classify_upstream_error(msg);
    console_error!(
        "Upstream failure ({}): {}",
        failure.kind.as_str(),
        failure.message
    );

    error_response(
        failure.status,
        failure.kind.as_str(),
        failure.message,
        failure.retry_after,
    )
}

/// The `If-None-Match` header of the incoming request, if any.
fn if_none_match(req: &Request) -> Option<String> {
    req.headers().get("If-None-Match").ok().flatten()
}

/// Did the runtime (not this worker) produce this response as `text/plain`?
fn is_plain_text(response: &Response) -> bool {
    match response.headers().get("Content-Type").ok().flatten() {
        Some(value) => value.starts_with("text/plain"),
        None => true,
    }
}

/// An empty `304 Not Modified` carrying the same validators as the response it replaces.
fn not_modified(etag: &str, cache_control: Option<String>) -> Result<Response> {
    let headers = Headers::new();
    headers.set("ETag", etag)?;
    if let Some(cache_control) = cache_control {
        if !cache_control.is_empty() {
            headers.set("Cache-Control", &cache_control)?;
        }
    }

    Ok(Response::builder()
        .with_status(304)
        .with_headers(headers)
        .empty())
}

/// Attach the `Cache-Control`/`ETag` policy of `class` to a successful response and answer a
/// matching `If-None-Match` with `304`. Non-2xx responses are passed through untouched.
fn cacheable_response(
    response: Response,
    class: DataClass,
    calendar_window_in_past: bool,
    if_none_match: Option<&str>,
) -> Result<Response> {
    if !(200..300).contains(&response.status_code()) {
        return Ok(response);
    }

    let policy = http_util::cache_policy(class, calendar_window_in_past);

    // The ETag is a hash of the serialized body, so identical payloads always produce the same
    // tag, across workers, restarts and cache tiers.
    let etag = match response.body() {
        ResponseBody::Body(body) => http_util::etag_for(body),
        _ => http_util::etag_for(&[]),
    };

    if http_util::is_not_modified(if_none_match, &etag) {
        console_log!("If-None-Match matched {}, answering 304", etag);
        return not_modified(&etag, Some(policy.cache_control));
    }

    let mut response = response;
    let headers = response.headers_mut();
    headers.set("Cache-Control", &policy.cache_control)?;
    headers.set("ETag", &etag)?;
    // `Expires` is the belt to `s-maxage`'s braces: caches that ignore `Cache-Control` still see
    // when this data class goes stale.
    let expires = offset::Utc::now() + Duration::seconds(policy.edge_ttl_secs as i64);
    headers.set("Expires", &format_http_timestamp(expires))?;

    Ok(response)
}

/// Serve a hit from `caches.default`, still answering a matching `If-None-Match` with `304`:
/// the cached entry carries the ETag it was stored with.
fn cached_response(cached: Response, req: &Request) -> Result<Response> {
    console_log!("Response from cache");

    let etag = cached
        .headers()
        .get("ETag")
        .ok()
        .flatten()
        .unwrap_or_default();
    let cache_control = cached.headers().get("Cache-Control").ok().flatten();
    // Pagination metadata travels with the entry, so a revalidated page keeps its `Link`.
    let link = cached.headers().get("Link").ok().flatten();

    let mut response = if http_util::is_not_modified(if_none_match(req).as_deref(), &etag) {
        console_log!("Cached response matches If-None-Match, answering 304");
        let mut not_modified_response = not_modified(&etag, cache_control)?;
        if let Some(link) = link {
            not_modified_response.headers_mut().set("Link", &link)?;
        }
        not_modified_response
    } else {
        cached
    };

    let _ = response.headers_mut().set("X-ATNAPI-Version", GIT_VERSION);

    Ok(response)
}

/// Parse the query string of a request into a map.
fn query_pairs(req: &Request) -> Result<HashMap<String, String>> {
    Ok(req
        .url()?
        .query_pairs()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect())
}

/// A calendar window whose end date has already passed can never change again.
fn calendar_window_in_past(end_date: NaiveDate) -> bool {
    end_date < offset::Utc::now().date_naive()
}

#[event(fetch)]
async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    console_error_panic_hook::set_once();

    let poke_cache = if let Ok(Some(header)) = req.headers().get("X-poke-cache") {
        header == "true"
    } else {
        false
    };

    let cache = Cache::default();

    if poke_cache {
        console_log!("Ignoring cache");
    } else {
        match cache.get(&req, false).await {
            Ok(Some(cached)) => return cached_response(cached, &req),
            Err(e) => console_error!("Failed to get from cache: {}", e),
            Ok(None) => (),
        }
    }

    let router = Router::new();

    let mut response = router
        .get_async("/health", |req, _ctx| async move {
            // No upstream request: an uptime monitor must cost nothing but this body.
            let headers = Headers::new();
            headers.set("Content-Type", "application/json")?;
            let response = Response::builder()
                .with_headers(headers)
                .fixed(http_util::health_body(GIT_VERSION).into_bytes());

            cacheable_response(response, DataClass::Health, false, if_none_match(&req).as_deref())
        })
        .get_async("/competitions/results/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse() {
                    match atletiek_nu_api::get_athlete_event_result(id).await {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::ParticipantResults,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching results {}: {}", id, msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        .get_async("/athletes/search/:query", |req, ctx| async move {
            console_log!("Query {:?}", ctx.param("query"));
            if let Some(query) = ctx.param("query") {
                let query = match urlencoding::decode(query) {
                    Ok(q) => q,
                    Err(e) => {
                        console_error!("Error decoding query: {}", e);
                        return error_response(
                            400,
                            ErrorKind::InvalidInput.as_str(),
                            "Query decode error",
                            None,
                        );
                    }
                };
                match atletiek_nu_api::search_athletes(&query).await {
                    Ok(r) => cacheable_response(
                        Response::from_json(&r)?,
                        DataClass::Athlete,
                        false,
                        if_none_match(&req).as_deref(),
                    ),
                    Err(e) => {
                        let msg = e.to_string();
                        console_error!("Error searching athletes: {}", msg);
                        map_scraper_error(&msg)
                    }
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing query", None)
            }
        })
        .get_async("/athletes/profile/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse() {
                    match atletiek_nu_api::get_athlete_profile(id).await {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::Athlete,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching profile {}: {}", id, msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        .get_async("/mobile/athletes/profile/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse() {
                    let result = atletiek_nu_api::get_athlete_profile_mobile(id).await;
                    match result {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::Athlete,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching mobile profile: {}", msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        // The only route that turns a per-competition `deelnemer_id` into the global athlete id
        // (`ranglijst_score_koppel_id`), which is what every athlete route accepts.
        .get_async("/mobile/athletes/by-participant/:deelnemer_id", |req, ctx| async move {
            let Some(raw) = ctx.param("deelnemer_id") else {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "Missing deelnemer_id",
                    None,
                );
            };

            let deelnemer_id = match raw.parse::<u32>() {
                Ok(deelnemer_id) => deelnemer_id,
                Err(_) => {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        format!("Invalid deelnemer_id: {}", raw),
                        None,
                    )
                }
            };

            match atletiek_nu_api::get_athlete_by_participant(deelnemer_id).await {
                Ok(r) => cacheable_response(
                    Response::from_json(&r)?,
                    DataClass::Athlete,
                    false,
                    if_none_match(&req).as_deref(),
                ),
                Err(e) => {
                    let msg = e.to_string();
                    console_error!(
                        "Error resolving athlete for participant {}: {}",
                        deelnemer_id,
                        msg
                    );
                    map_scraper_error(&msg)
                }
            }
        })
        .get_async("/mobile/competitions/detail/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse() {
                    match atletiek_nu_api::get_competition_detail_mobile(id).await {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::CompetitionDetail,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching competition detail {}: {}", id, msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        .get_async("/mobile/competitions/program/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse() {
                    match atletiek_nu_api::get_competition_program_mobile(id).await {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::CompetitionProgram,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching competition program {}: {}", id, msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        .get_async("/mobile/competitions/search", |req, _ctx| async move {
            let pairs = match query_pairs(&req) {
                Ok(pairs) => pairs,
                Err(e) => {
                    console_error!("Error reading query string: {}", e);
                    return error_response(
                        500,
                        ErrorKind::Internal.as_str(),
                        "Internal error",
                        None,
                    );
                }
            };

            let country = pairs.get("country").map(|v| v.as_str()).unwrap_or("NL");

            let start_date = if let Some(v) = pairs.get("start") {
                if let Ok(v) = parse_naive_date(v) {
                    v
                } else {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Malformed start date",
                        None,
                    );
                }
            } else {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "Missing start date",
                    None,
                );
            };

            let end_date = if let Some(v) = pairs.get("end") {
                if let Ok(v) = parse_naive_date(v) {
                    v
                } else {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Malformed end date",
                        None,
                    );
                }
            } else {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "Missing end date",
                    None,
                );
            };

            if end_date < start_date {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "End date is before start date",
                    None,
                );
            }

            let query = pairs.get("query").map(|v| v.as_str()).unwrap_or("");

            match atletiek_nu_api::search_competitions_mobile(country, start_date, end_date, query)
                .await
            {
                Ok(r) => cacheable_response(
                    Response::from_json(&r)?,
                    DataClass::Calendar,
                    calendar_window_in_past(end_date),
                    if_none_match(&req).as_deref(),
                ),
                Err(e) => {
                    let msg = e.to_string();
                    console_error!("Error searching competitions (mobile): {}", msg);
                    map_scraper_error(&msg)
                }
            }
        })
        // Which competition is this harvested name + date? A participation row carries the
        // competition as display text, and the profile page names an id only for the athlete's
        // *last* competition (see `models::competition_lookup`), so identity coverage has to be
        // resolved from the calendar, which pairs a name and a day with an id.
        // `competition_id` is null unless exactly one competition matches: a shared name is the
        // client's call, not the worker's.
        .get_async("/mobile/competitions/resolve", |req, _ctx| async move {
            let pairs = match query_pairs(&req) {
                Ok(pairs) => pairs,
                Err(e) => {
                    console_error!("Error reading query string: {}", e);
                    return error_response(
                        500,
                        ErrorKind::Internal.as_str(),
                        "Internal error",
                        None,
                    );
                }
            };

            let name = match pairs.get("name").map(|v| v.trim()) {
                Some(name) if !name.is_empty() => name.to_string(),
                _ => {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Missing name",
                        None,
                    );
                }
            };

            let date = match pairs.get("date") {
                Some(v) => match parse_naive_date(v) {
                    Ok(v) => v,
                    Err(_) => {
                        return error_response(
                            400,
                            ErrorKind::InvalidInput.as_str(),
                            "Malformed date",
                            None,
                        );
                    }
                },
                None => {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Missing date",
                        None,
                    );
                }
            };

            let country = pairs.get("country").map(|v| v.as_str()).unwrap_or("NL");

            match atletiek_nu_api::resolve_competition(country, &name, date).await {
                Ok(r) => cacheable_response(
                    Response::from_json(&r)?,
                    DataClass::Calendar,
                    calendar_window_in_past(date),
                    if_none_match(&req).as_deref(),
                ),
                Err(e) => {
                    let msg = e.to_string();
                    console_error!("Error resolving competition {:?} on {}: {}", name, date, msg);
                    map_scraper_error(&msg)
                }
            }
        })
        // The whole field of one event, with both ids per row. One discipline per request:
        // `onderdeel_id` is the id **this competition** filters on — it is not global, so
        // there is no name lookup; see the tables route below for how to discover it.
        .get_async("/mobile/events/:event_id/results", |req, ctx| async move {
            let event_id = match ctx.param("event_id") {
                Some(raw) => match raw.parse::<u32>() {
                    Ok(event_id) => event_id,
                    Err(_) => {
                        return error_response(
                            400,
                            ErrorKind::InvalidInput.as_str(),
                            format!("Invalid event_id: {}", raw),
                            None,
                        )
                    }
                },
                None => {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Missing event_id",
                        None,
                    )
                }
            };

            let pairs = match query_pairs(&req) {
                Ok(pairs) => pairs,
                Err(e) => {
                    console_error!("Error reading query string: {}", e);
                    return error_response(
                        500,
                        ErrorKind::Internal.as_str(),
                        "Internal error",
                        None,
                    );
                }
            };

            // `onderdeel_id` is exactly what the origin filters on. It is scoped to this
            // competition, so the worker cannot resolve one from a discipline name and does
            // not pretend to: a `discipline` parameter is refused with that explanation.
            if let Some(name) = pairs.get("discipline") {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    format!(
                        "The discipline parameter was removed: onderdeel_id is scoped to one \
                         competition, so pass the numeric id this competition uses for '{}'",
                        name
                    ),
                    None,
                );
            }

            let onderdeel_id = match pairs.get("onderdeel_id") {
                Some(raw) => {
                    let raw = raw.trim();
                    match raw.parse::<u32>() {
                        Ok(onderdeel_id) => Some(onderdeel_id),
                        Err(_) => {
                            return error_response(
                                400,
                                ErrorKind::InvalidInput.as_str(),
                                format!(
                                    "Invalid onderdeel_id: '{}' (expected a numeric discipline id)",
                                    raw
                                ),
                                None,
                            )
                        }
                    }
                }
                None => None,
            };

            match atletiek_nu_api::get_event_results_mobile(event_id, onderdeel_id).await {
                Ok(r) => cacheable_response(
                    Response::from_json(&r)?,
                    DataClass::ParticipantResults,
                    false,
                    if_none_match(&req).as_deref(),
                ),
                Err(e) => {
                    let msg = e.to_string();
                    console_error!(
                        "Error fetching event results {} (onderdeel_id {:?}): {}",
                        event_id,
                        onderdeel_id,
                        msg
                    );
                    map_scraper_error(&msg)
                }
            }
        })
        // How a client learns the `onderdeel_id`s: every table the competition has published,
        // with the section it belongs to. The origin prints the ids nowhere else and they are
        // competition-scoped, so this is the discovery call for the route above.
        .get_async("/mobile/events/:event_id/results/tables", |req, ctx| async move {
            let event_id = match ctx.param("event_id") {
                Some(raw) => match raw.parse::<u32>() {
                    Ok(event_id) => event_id,
                    Err(_) => {
                        return error_response(
                            400,
                            ErrorKind::InvalidInput.as_str(),
                            format!("Invalid event_id: {}", raw),
                            None,
                        )
                    }
                },
                None => {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Missing event_id",
                        None,
                    )
                }
            };

            match atletiek_nu_api::get_event_results_tables_mobile(event_id).await {
                Ok(tables) => cacheable_response(
                    Response::from_json(&tables)?,
                    DataClass::ParticipantResults,
                    false,
                    if_none_match(&req).as_deref(),
                ),
                Err(e) => {
                    let msg = e.to_string();
                    console_error!("Error listing result tables {}: {}", event_id, msg);
                    map_scraper_error(&msg)
                }
            }
        })
        // The supported registrations route: the mobile endpoint is the only Turnstile-proof
        // participant spine, so this is the one clients should use. It pages the list with an
        // opaque cursor and wraps it in an envelope.
        .get_async("/mobile/competitions/:id/registrations", |req, ctx| async move {
            let id = match ctx.param("id") {
                Some(id) => match id.parse::<u32>() {
                    Ok(id) => id,
                    Err(_) => {
                        return error_response(
                            400,
                            ErrorKind::InvalidInput.as_str(),
                            format!("Invalid id: {}", id),
                            None,
                        )
                    }
                },
                None => {
                    return error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
                }
            };

            let pairs = match query_pairs(&req) {
                Ok(pairs) => pairs,
                Err(e) => {
                    console_error!("Error reading query string: {}", e);
                    return error_response(
                        500,
                        ErrorKind::Internal.as_str(),
                        "Internal error",
                        None,
                    );
                }
            };

            let limit = pairs.get("limit").map(|value| value.as_str());
            let cursor = pairs.get("cursor").map(|value| value.as_str());

            // A missing or empty `limit` means "use the default"; anything else has to be a
            // number, because silently reinterpreting `limit=abc` as 200 hides a client bug.
            // (`http_util::parse_limit` clamps a numeric value into `1..=1000`.)
            if let Some(raw) = limit {
                let raw = raw.trim();
                if !raw.is_empty() && raw.parse::<usize>().is_err() {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        format!("Invalid limit: {}", raw),
                        None,
                    );
                }
            }

            let fetched = atletiek_nu_api::get_competition_registrations(&id).await;
            let mut registrations = match fetched {
                Ok(r) => r,
                Err(e) => {
                    let msg = e.to_string();
                    console_error!("Error fetching registrations {}: {}", id, msg);
                    return map_scraper_error(&msg);
                }
            };

            // A page is only a stable slice if the order is ours, not the origin's.
            registrations.sort_by_key(|registration| registration.participant_id);

            // An unknown or garbled cursor is not an error: it starts at the first page, so an
            // invented cursor gets a well-defined answer instead of a 500.
            let page = http_util::paginate(registrations.len(), limit, cursor);
            let limit = http_util::parse_limit(limit);

            let body = RegistrationsPage {
                competition_id: id,
                limit,
                participants: &registrations[page.start..page.end],
                next_cursor: page.next_cursor.clone(),
            };

            let mut response = cacheable_response(
                Response::from_json(&body)?,
                DataClass::Registrations,
                false,
                if_none_match(&req).as_deref(),
            )?;

            // The `Link` header (RFC 8288) mirrors `next_cursor`, so a client can page without
            // parsing the body. It is set after the cache policy so a `304` carries it too.
            if let Some(next_cursor) = page.next_cursor.as_deref() {
                response.headers_mut().set(
                    "Link",
                    &format!(
                        "</mobile/competitions/{}/registrations?limit={}&cursor={}>; rel=\"next\"",
                        id, limit, next_cursor
                    ),
                )?;
            }

            Ok(response)
        })
        // Legacy alias of the route above: same upstream call, the bare array, no pagination.
        // Kept so existing clients keep working; new clients should use the mobile route.
        .get_async("/v1/competitions/registrations/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse::<u32>() {
                    match atletiek_nu_api::get_competition_registrations(&id).await {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::Registrations,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching registrations {}: {}", id, msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        .get_async("/competitions/registrations/:id", |req, ctx| async move {
            if let Some(id) = ctx.param("id") {
                if let Ok(id) = id.parse::<u32>() {
                    match atletiek_nu_api::get_competition_registrations_web(&id).await {
                        Ok(r) => cacheable_response(
                            Response::from_json(&r)?,
                            DataClass::Registrations,
                            false,
                            if_none_match(&req).as_deref(),
                        ),
                        Err(e) => {
                            let msg = e.to_string();
                            console_error!("Error fetching web registrations {}: {}", id, msg);
                            map_scraper_error(&msg)
                        }
                    }
                } else {
                    error_response(400, ErrorKind::InvalidInput.as_str(), "Unable to parse ID", None)
                }
            } else {
                error_response(400, ErrorKind::InvalidInput.as_str(), "Missing ID", None)
            }
        })
        .get_async("/competitions/search", |req, _ctx| async move {
            let pairs = match query_pairs(&req) {
                Ok(pairs) => pairs,
                Err(e) => {
                    console_error!("Error reading query string: {}", e);
                    return error_response(
                        500,
                        ErrorKind::Internal.as_str(),
                        "Internal error",
                        None,
                    );
                }
            };

            let start_date = if let Some(v) = pairs.get("start") {
                if let Ok(v) = parse_naive_date(v) {
                    v
                } else {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Malformed date",
                        None,
                    );
                }
            } else {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "Missing start date",
                    None,
                );
            };

            let end_date = if let Some(v) = pairs.get("end") {
                if let Ok(v) = parse_naive_date(v) {
                    v
                } else {
                    return error_response(
                        400,
                        ErrorKind::InvalidInput.as_str(),
                        "Malformed date",
                        None,
                    );
                }
            } else {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "Missing end date",
                    None,
                );
            };

            if end_date < start_date {
                return error_response(
                    400,
                    ErrorKind::InvalidInput.as_str(),
                    "End date is before start date",
                    None,
                );
            }

            let query = pairs.get("query").map(|v| v.to_owned()).unwrap_or_default();

            match atletiek_nu_api::search_competitions_for_time_period(start_date, end_date, &query)
                .await
            {
                Ok(r) => cacheable_response(
                    Response::from_json(&r)?,
                    DataClass::Calendar,
                    calendar_window_in_past(end_date),
                    if_none_match(&req).as_deref(),
                ),
                Err(e) => {
                    let msg = e.to_string();
                    console_error!("Error searching competitions: {}", msg);
                    map_scraper_error(&msg)
                }
            }
        })
        .run(req.clone().unwrap(), env)
        .await?;

    // The router answers unknown paths (404) and wrong methods (405) with a plain text body; turn
    // those into the same structured errors as everything else, so a client never parses prose.
    // A route that deliberately returns a JSON 404 keeps its own message.
    if matches!(response.status_code(), 404 | 405) && is_plain_text(&response) {
        response = if response.status_code() == 404 {
            error_response(404, ErrorKind::NotFound.as_str(), "Unknown route", None)?
        } else {
            error_response(405, ErrorKind::InvalidInput.as_str(), "Method not allowed", None)?
        };
    }

    let _ = response.headers_mut().set("X-ATNAPI-Version", GIT_VERSION);

    // Only successful responses are cacheable: an error (or a 304) never enters `caches.default`,
    // and the entry's TTL comes from the `Cache-Control`/`Expires` this data class set above.
    if (200..300).contains(&response.status_code()) {
        match response.cloned() {
            Ok(cache_resp) => {
                if let Err(e) = cache.put(&req, cache_resp).await {
                    console_error!("Failed to write to cache: {}", e);
                }
            }
            Err(e) => console_error!("Failed to clone response for the cache: {}", e),
        }
    }

    Ok(response)
}
