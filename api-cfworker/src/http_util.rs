//! Pure, dependency-free helpers behind the worker's HTTP surface.
//!
//! Nothing in this module knows about `worker`, `wasm-bindgen` or the scraper crate: it is plain
//! Rust (std only), so the whole policy layer can be unit-tested on the host:
//!
//! ```text
//! rustc --test --edition 2021 -o /tmp/http_util_test api-cfworker/src/http_util.rs
//! ```
//!
//! What lives here:
//!
//! * [`DataClass`] / [`cache_policy`] — the per-data-class `Cache-Control` and edge TTL table.
//! * [`etag_for`] / [`etag_matches`] / [`is_not_modified`] — strong ETags and `If-None-Match`.
//! * [`paginate`] / [`encode_cursor`] / [`decode_cursor`] — cursor pagination over an ordered list.
//! * [`error_body`] / [`health_body`] — hand-rolled JSON (no `serde`) with correct escaping.
//! * [`classify_upstream_error`] — scraper error string → structured failure.

// The module is compiled twice: once as part of the worker (where every helper must be reachable
// from a route) and once standalone for the host unit tests, where some helpers are only used by
// tests. `dead_code` is allowed so both builds stay warning free.
#![allow(dead_code)]

/// `Retry-After` advertised when athletics.app serves an anti-bot challenge (seconds).
pub const CHALLENGE_RETRY_AFTER_SECS: u64 = 300;

/// `Retry-After` advertised for a Cloudflare worker limit (`error code: 1102`) (seconds).
pub const WORKER_LIMIT_RETRY_AFTER_SECS: u64 = 60;

pub const SECONDS_PER_MINUTE: u64 = 60;
pub const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
pub const SECONDS_PER_12_HOURS: u64 = 12 * SECONDS_PER_HOUR;
pub const SECONDS_PER_DAY: u64 = 24 * SECONDS_PER_HOUR;
pub const SECONDS_PER_WEEK: u64 = 7 * SECONDS_PER_DAY;
pub const SECONDS_PER_YEAR: u64 = 365 * SECONDS_PER_DAY;

// ---------------------------------------------------------------------------------------------
// Cache policy per data class
// ---------------------------------------------------------------------------------------------

/// The kinds of payload the worker serves, each with its own caching story.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataClass {
    /// Calendar search: `/competitions/search` and `/mobile/competitions/search`.
    Calendar,
    /// Competition detail: `/mobile/competitions/detail/:id`.
    CompetitionDetail,
    /// Competition program: `/mobile/competitions/program/:id`.
    CompetitionProgram,
    /// Athlete data: `/athletes/search/:query`, `/athletes/profile/:id`,
    /// `/mobile/athletes/profile/:id`.
    Athlete,
    /// Registrations: `/v1/competitions/registrations/:id`,
    /// `/competitions/registrations/:id`.
    Registrations,
    /// A participant's results: `/competitions/results/:id`.
    ParticipantResults,
    /// `GET /health`, which makes no upstream request.
    Health,
}

/// `Cache-Control` for the client plus the TTL the worker hands to `caches.default`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachePolicy {
    /// Value of the `Cache-Control` response header.
    pub cache_control: String,
    /// How long the entry may live in `caches.default` / `Expires`, in seconds.
    pub edge_ttl_secs: u64,
}

impl CachePolicy {
    fn new(max_age_secs: u64, edge_ttl_secs: u64, immutable: bool) -> Self {
        let mut cache_control = format!("public, max-age={}", max_age_secs);
        // A shared cache (the edge) is told its own, usually shorter, TTL with `s-maxage`.
        // `s-maxage` takes precedence over `max-age` for Cloudflare, so this is what actually
        // bounds how long the worker's cache entries live, independently of what browsers keep.
        if edge_ttl_secs != max_age_secs {
            cache_control.push_str(&format!(", s-maxage={}", edge_ttl_secs));
        }
        if immutable {
            cache_control.push_str(", immutable");
        }
        Self {
            cache_control,
            edge_ttl_secs,
        }
    }
}

/// Pick the cache policy for a data class.
///
/// `calendar_window_in_past` only matters for [`DataClass::Calendar`]: a window whose end date is
/// already behind us can never change again, so it is immutable and cached for a year on the
/// client, while a current or future window is revalidated hourly.
pub fn cache_policy(class: DataClass, calendar_window_in_past: bool) -> CachePolicy {
    match class {
        // Finished calendar windows are immutable: cache a year, keep them a day at the edge.
        DataClass::Calendar if calendar_window_in_past => {
            CachePolicy::new(SECONDS_PER_YEAR, SECONDS_PER_DAY, true)
        }
        // Current/future windows move (entries open, competitions get cancelled): an hour.
        DataClass::Calendar => CachePolicy::new(SECONDS_PER_HOUR, SECONDS_PER_DAY, false),
        // Detail and program barely ever change: one week, client and edge.
        DataClass::CompetitionDetail | DataClass::CompetitionProgram => {
            CachePolicy::new(SECONDS_PER_WEEK, SECONDS_PER_WEEK, false)
        }
        // Athlete profiles change when a new result lands: half a day.
        DataClass::Athlete => {
            CachePolicy::new(SECONDS_PER_12_HOURS, SECONDS_PER_12_HOURS, false)
        }
        // Registrations change until the entry deadline: an hour.
        DataClass::Registrations => CachePolicy::new(SECONDS_PER_HOUR, SECONDS_PER_HOUR, false),
        // Results are written during the competition day: a minute on the client, an hour at the
        // edge so a re-scan storm does not hammer the origin.
        DataClass::ParticipantResults => CachePolicy::new(SECONDS_PER_MINUTE, SECONDS_PER_HOUR, false),
        // Cheap, but not free: five minutes everywhere.
        DataClass::Health => {
            let five_minutes = 5 * SECONDS_PER_MINUTE;
            CachePolicy::new(five_minutes, five_minutes, false)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// ETag / If-None-Match
// ---------------------------------------------------------------------------------------------

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a, 64 bit: stable across runs, platforms and compiler versions (no random seed).
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// A strong ETag for a serialized body: `"<16 hex digits>-<byte length>"`.
///
/// Identical bodies always produce the identical tag; the length suffix makes accidental
/// collisions (and proxies that truncate) visible.
pub fn etag_for(body: &[u8]) -> String {
    format!("\"{:016x}-{}\"", fnv1a64(body), body.len())
}

/// Strip a `W/` weak prefix (RFC 7232 §2.3) and surrounding whitespace.
fn strip_weak(tag: &str) -> &str {
    let tag = tag.trim();
    if let Some(rest) = tag.strip_prefix("W/").or_else(|| tag.strip_prefix("w/")) {
        rest.trim()
    } else {
        tag
    }
}

/// Does an `If-None-Match` header value match `etag`?
///
/// Accepts comma separated lists, `W/` prefixes on either side (weak comparison, as RFC 7232
/// prescribes for `If-None-Match`) and `*`. An empty `etag` never matches.
pub fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let target = strip_weak(etag);
    if target.is_empty() {
        return false;
    }

    for candidate in if_none_match.split(',') {
        let candidate = candidate.trim();
        if candidate == "*" {
            return true;
        }
        let candidate = strip_weak(candidate);
        // `W/` alone, or an empty list entry, is not a match.
        if candidate.is_empty() {
            continue;
        }
        if candidate == target {
            return true;
        }
    }

    false
}

/// Should the request be answered with `304 Not Modified` for this ETag?
pub fn is_not_modified(if_none_match: Option<&str>, etag: &str) -> bool {
    match if_none_match {
        Some(value) => etag_matches(value, etag),
        None => false,
    }
}

// ---------------------------------------------------------------------------------------------
// Cursor pagination
// ---------------------------------------------------------------------------------------------

/// Page size used when a client does not pass `limit`.
pub const DEFAULT_PAGE_LIMIT: usize = 200;
/// Largest page a client may ask for (`limit` is clamped into `1..=MAX_PAGE_LIMIT`).
pub const MAX_PAGE_LIMIT: usize = 1000;

/// Prefix of every cursor this module emits, so the format can be versioned.
const CURSOR_PREFIX: &str = "v1-";
/// Salt applied to the index before encoding, so cursors are opaque and not guessable counts.
const CURSOR_SALT: u64 = 0x9e37_79b9_7f4a_7c15;

/// One page of an already ordered list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Index of the first element of this page.
    pub start: usize,
    /// Index one past the last element of this page.
    pub end: usize,
    /// Cursor for the next page, `None` on the last page.
    pub next_cursor: Option<String>,
}

impl Page {
    /// Number of elements in this page.
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Is this page empty (a cursor pointing past the end of the list)?
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Parse a `limit` query value: default [`DEFAULT_PAGE_LIMIT`], clamped to `1..=MAX_PAGE_LIMIT`.
pub fn parse_limit(limit: Option<&str>) -> usize {
    let parsed = limit
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_PAGE_LIMIT);
    parsed.clamp(1, MAX_PAGE_LIMIT)
}

/// Encode the index of the first element of the next page as an opaque cursor.
///
/// Format: `v1-` followed by the lowercase hex of `index XOR CURSOR_SALT`. The salt keeps the
/// cursor from looking like (or being editable into) a plain offset; the `v1-` prefix allows the
/// format to change later. Cursors are stable: the same index always yields the same string.
pub fn encode_cursor(next_start: usize) -> String {
    format!("{}{:x}", CURSOR_PREFIX, (next_start as u64) ^ CURSOR_SALT)
}

/// Decode a cursor produced by [`encode_cursor`]. `None` for anything malformed.
pub fn decode_cursor(cursor: &str) -> Option<usize> {
    let raw = cursor.trim().strip_prefix(CURSOR_PREFIX)?;
    let value = u64::from_str_radix(raw, 16).ok()?;
    usize::try_from(value ^ CURSOR_SALT).ok()
}

/// Slice an ordered list of `len` elements into one page.
///
/// * `limit` — raw query value; see [`parse_limit`].
/// * `cursor` — raw query value from a previous response. A missing or empty cursor starts at the
///   first page; a malformed cursor also falls back to the first page (never an error, and never a
///   silently skipped element); a well-formed cursor past the end yields an empty page with no
///   next cursor.
///
/// Pages are stable: the list is assumed to be already ordered by participant id, so the same
/// cursor over the same list always returns the same slice.
pub fn paginate(len: usize, limit: Option<&str>, cursor: Option<&str>) -> Page {
    let limit = parse_limit(limit);
    let start = match cursor {
        Some(value) if !value.trim().is_empty() => decode_cursor(value).unwrap_or(0).min(len),
        _ => 0,
    };
    let end = start.saturating_add(limit).min(len);
    let next_cursor = if end < len {
        Some(encode_cursor(end))
    } else {
        None
    };

    Page {
        start,
        end,
        next_cursor,
    }
}

// ---------------------------------------------------------------------------------------------
// JSON bodies (no serde on purpose: this file must build with a bare `rustc`)
// ---------------------------------------------------------------------------------------------

/// The error kinds a client is allowed to branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The request itself is malformed (bad id, query, date, limit, ...).
    InvalidInput,
    /// athletics.app served an anti-bot challenge: back off, honour `Retry-After`.
    UpstreamBlocked,
    /// The upstream answered, but scraping or parsing it failed.
    UpstreamError,
    /// Something broke inside the worker (including a Cloudflare-level limit).
    Internal,
    /// No such route or resource.
    NotFound,
}

impl ErrorKind {
    /// The wire representation used in the `kind` field.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::InvalidInput => "invalid_input",
            ErrorKind::UpstreamBlocked => "upstream_blocked",
            ErrorKind::UpstreamError => "upstream_error",
            ErrorKind::Internal => "internal",
            ErrorKind::NotFound => "not_found",
        }
    }
}

/// A structured error, ready to be turned into an `error_response`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: ErrorKind,
    pub status: u16,
    pub retry_after: Option<u64>,
    pub message: String,
}

/// Map a message from the scraper crate (or from a Cloudflare error page) onto a [`Failure`].
///
/// * an anti-bot challenge becomes `503 upstream_blocked` with `Retry-After: 300`;
/// * a Cloudflare `error code: 1102` becomes `500 internal` with `retry_after: 60`;
/// * a results page that kept arriving with every mark stripped — even after the scraper's
///   single no-cache refetch — becomes `502 upstream_error`: the payload was degraded
///   upstream, and serving it would file every athlete as `no_mark`. The 502 (rather than
///   the generic 500) is what a client can branch on to retry later;
/// * anything else (scraping/parsing failure) becomes `500 upstream_error`.
///
/// Every failure goes out through `error_response`, which carries `Cache-Control: no-store`,
/// and only 2xx responses are written to `caches.default` — so none of these is ever stored.
pub fn classify_upstream_error(message: &str) -> Failure {
    if message.contains("anti-bot challenge") {
        Failure {
            kind: ErrorKind::UpstreamBlocked,
            status: 503,
            retry_after: Some(CHALLENGE_RETRY_AFTER_SECS),
            message: "Rate limited by athletics.app, retry later".to_string(),
        }
    } else if message.contains("error code: 1102") {
        Failure {
            kind: ErrorKind::Internal,
            status: 500,
            retry_after: Some(WORKER_LIMIT_RETRY_AFTER_SECS),
            message: "The worker hit a Cloudflare limit (error code: 1102), retry later".to_string(),
        }
    } else if message.contains(MARKS_STRIPPED_MARKER) {
        Failure {
            kind: ErrorKind::UpstreamError,
            status: 502,
            retry_after: None,
            message: format!("Scraping error: {}", message),
        }
    } else {
        Failure {
            kind: ErrorKind::UpstreamError,
            status: 500,
            retry_after: None,
            message: format!("Scraping error: {}", message),
        }
    }
}

/// The marker phrase `atletiek_nu_api::get_event_results_mobile` fails with when the origin
/// keeps serving a results page with every mark cell stripped, even after its no-cache
/// refetch. This file is compiled standalone (std only, `rustc --test`) and cannot import
/// the scraper crate's `MARKS_STRIPPED_MARKER` constant, so the two spellings must stay in
/// sync.
const MARKS_STRIPPED_MARKER: &str = "every mark stripped";

/// Escape `value` into `out` as a JSON string body (without the surrounding quotes).
fn escape_json_into(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
}

/// Serialize an error body: `{"error":"...","kind":"...","retry_after":300|null}`.
pub fn error_body(message: &str, kind: &str, retry_after: Option<u64>) -> String {
    let mut out = String::with_capacity(message.len() + kind.len() + 48);
    out.push_str("{\"error\":\"");
    escape_json_into(&mut out, message);
    out.push_str("\",\"kind\":\"");
    escape_json_into(&mut out, kind);
    out.push_str("\",\"retry_after\":");
    match retry_after {
        Some(secs) => out.push_str(&secs.to_string()),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// Serialize the `/health` body: `{"ok":true,"version":"...","cache":"ok"}`.
pub fn health_body(version: &str) -> String {
    let mut out = String::with_capacity(version.len() + 40);
    out.push_str("{\"ok\":true,\"version\":\"");
    escape_json_into(&mut out, version);
    out.push_str("\",\"cache\":\"ok\"}");
    out
}

// ---------------------------------------------------------------------------------------------
// Tests (`rustc --test --edition 2021 api-cfworker/src/http_util.rs`)
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_is_stable_and_descriptive() {
        let body = br#"[{"id":39688,"name":"Zomerwedstrijd"}]"#;
        let first = etag_for(body);
        let second = etag_for(body);

        assert_eq!(first, second, "identical bodies must give identical ETags");
        assert!(first.starts_with('"') && first.ends_with('"'), "quoted: {}", first);
        assert!(!first.starts_with("W/"), "strong ETag, not weak: {}", first);
        assert_eq!(
            first,
            format!("\"{:016x}-{}\"", fnv1a64(body), body.len()),
            "shape is \"<hex>-<len>\""
        );
        assert!(first.ends_with(&format!("-{}\"", body.len())));
        // Different content, same length: different tag.
        let other = etag_for(br#"[{"id":39689,"name":"Zomerwedstrijd"}]"#);
        assert_ne!(first, other);
        // Empty body still yields a usable tag.
        assert_eq!(etag_for(b""), "\"cbf29ce484222325-0\"");
    }

    #[test]
    fn etag_matches_exact_weak_lists_and_star() {
        let etag = etag_for(b"hello");

        assert!(etag_matches(&etag, &etag), "exact match");
        assert!(etag_matches(&format!("W/{}", etag), &etag), "weak request prefix");
        assert!(
            etag_matches(&etag, &format!("W/{}", etag)),
            "weak response prefix"
        );
        assert!(
            etag_matches(&format!("\"aaa\", {}, \"bbb\"", etag), &etag),
            "comma separated list"
        );
        assert!(
            etag_matches(&format!("\"aaa\",W/{},\"bbb\"", etag), &etag),
            "list with weak member"
        );
        assert!(etag_matches("*", &etag), "wildcard");
        assert!(etag_matches("  *  ", &etag), "wildcard with whitespace");
        assert!(etag_matches(&format!(" {} ", etag), &etag), "surrounding space");

        assert!(!etag_matches("\"nope\"", &etag));
        assert!(!etag_matches("", &etag));
        assert!(!etag_matches("W/", &etag));
        assert!(!etag_matches(&etag, ""), "no ETag to match");
        assert!(!etag_matches("\"nope\", \"other\"", &etag));
        // ETags are case sensitive opaque strings.
        assert!(!etag_matches(&etag.to_uppercase(), &etag));
    }

    #[test]
    fn not_modified_decision() {
        let etag = etag_for(b"{\"ok\":true}");

        assert!(!is_not_modified(None, &etag), "no header: always 200");
        assert!(is_not_modified(Some(&etag), &etag), "matching header: 304");
        assert!(
            is_not_modified(Some(&format!("\"x\", {}", etag)), &etag),
            "matching list entry: 304"
        );
        assert!(!is_not_modified(Some("\"stale\""), &etag), "stale tag: 200");
        assert!(!is_not_modified(Some(&etag), ""), "empty ETag: 200");
    }

    #[test]
    fn cache_policy_per_data_class() {
        // Calendar for a window that already ended: immutable for a year, a day at the edge.
        let past = cache_policy(DataClass::Calendar, true);
        assert_eq!(past.cache_control, "public, max-age=31536000, s-maxage=86400, immutable");
        assert_eq!(past.edge_ttl_secs, SECONDS_PER_DAY);

        // Current/future calendar window.
        let current = cache_policy(DataClass::Calendar, false);
        assert_eq!(current.cache_control, "public, max-age=3600, s-maxage=86400");
        assert_eq!(current.edge_ttl_secs, SECONDS_PER_DAY);

        // Detail and program: one week, client and edge.
        for class in [DataClass::CompetitionDetail, DataClass::CompetitionProgram] {
            let policy = cache_policy(class, false);
            assert_eq!(policy.cache_control, "public, max-age=604800");
            assert_eq!(policy.edge_ttl_secs, SECONDS_PER_WEEK);
        }

        // The `calendar_window_in_past` flag is irrelevant for every other class.
        assert_eq!(
            cache_policy(DataClass::CompetitionDetail, true),
            cache_policy(DataClass::CompetitionDetail, false)
        );

        let athlete = cache_policy(DataClass::Athlete, false);
        assert_eq!(athlete.cache_control, "public, max-age=43200");
        assert_eq!(athlete.edge_ttl_secs, SECONDS_PER_12_HOURS);

        let registrations = cache_policy(DataClass::Registrations, false);
        assert_eq!(registrations.cache_control, "public, max-age=3600");
        assert_eq!(registrations.edge_ttl_secs, SECONDS_PER_HOUR);

        // Results refresh fast for clients, but the edge keeps them for an hour.
        let results = cache_policy(DataClass::ParticipantResults, false);
        assert_eq!(results.cache_control, "public, max-age=60, s-maxage=3600");
        assert_eq!(results.edge_ttl_secs, SECONDS_PER_HOUR);

        let health = cache_policy(DataClass::Health, false);
        assert_eq!(health.cache_control, "public, max-age=300");
        assert_eq!(health.edge_ttl_secs, 300);

        // Every policy is public and positive-TTL.
        for (class, past) in [
            (DataClass::Calendar, true),
            (DataClass::Calendar, false),
            (DataClass::CompetitionDetail, false),
            (DataClass::CompetitionProgram, false),
            (DataClass::Athlete, false),
            (DataClass::Registrations, false),
            (DataClass::ParticipantResults, false),
            (DataClass::Health, false),
        ] {
            let policy = cache_policy(class, past);
            assert!(policy.cache_control.starts_with("public, max-age="));
            assert!(policy.edge_ttl_secs > 0);
        }
    }

    #[test]
    fn cursor_round_trip() {
        for index in [0usize, 1, 199, 200, 1268, usize::MAX] {
            let encoded = encode_cursor(index);
            assert!(encoded.starts_with(CURSOR_PREFIX), "{}", encoded);
            assert_ne!(
                &encoded[CURSOR_PREFIX.len()..],
                format!("{:x}", index),
                "the cursor must not be the plain index in hex"
            );
            assert_eq!(decode_cursor(&encoded), Some(index));
        }

        assert_eq!(encode_cursor(200), encode_cursor(200), "stable");
        assert_eq!(decode_cursor(""), None);
        assert_eq!(decode_cursor("garbage"), None);
        assert_eq!(decode_cursor("v1-"), None);
        assert_eq!(decode_cursor("v1-zzzz"), None);
        assert_eq!(decode_cursor("v2-1234"), None, "unknown version");
    }

    #[test]
    fn pagination_first_middle_last() {
        // A list of 450 participants ordered by participant_id.
        let len = 450;

        // First page: default limit.
        let first = paginate(len, None, None);
        assert_eq!((first.start, first.end), (0, DEFAULT_PAGE_LIMIT));
        assert_eq!(first.len(), 200);
        assert_eq!(first.next_cursor, Some(encode_cursor(200)));

        // Second page follows the cursor.
        let cursor = first.next_cursor.clone().unwrap();
        let second = paginate(len, None, Some(&cursor));
        assert_eq!((second.start, second.end), (200, 400));
        assert_eq!(second.next_cursor, Some(encode_cursor(400)));

        // Last page: short, and no next cursor.
        let cursor = second.next_cursor.clone().unwrap();
        let last = paginate(len, None, Some(&cursor));
        assert_eq!((last.start, last.end), (400, 450));
        assert_eq!(last.len(), 50);
        assert_eq!(last.next_cursor, None);

        // An exact fit on the boundary has no next cursor either.
        let exact = paginate(400, Some("200"), Some(&encode_cursor(200)));
        assert_eq!((exact.start, exact.end), (200, 400));
        assert_eq!(exact.next_cursor, None);

        // Empty list.
        let empty = paginate(0, Some("10"), None);
        assert_eq!((empty.start, empty.end), (0, 0));
        assert!(empty.is_empty());
        assert_eq!(empty.next_cursor, None);

        // Walking all pages yields every element exactly once.
        let mut seen = 0;
        let mut cursor: Option<String> = None;
        loop {
            let page = paginate(len, Some("100"), cursor.as_deref());
            assert_eq!(page.len(), 100.min(len - seen));
            seen += page.len();
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
            assert!(seen <= len, "pagination must terminate");
        }
        assert_eq!(seen, len);
    }

    #[test]
    fn pagination_limit_and_cursor_edge_cases() {
        assert_eq!(parse_limit(None), DEFAULT_PAGE_LIMIT);
        assert_eq!(parse_limit(Some("")), DEFAULT_PAGE_LIMIT);
        assert_eq!(parse_limit(Some("abc")), DEFAULT_PAGE_LIMIT);
        assert_eq!(parse_limit(Some("-5")), DEFAULT_PAGE_LIMIT);
        assert_eq!(parse_limit(Some("0")), 1, "clamped up to 1");
        assert_eq!(parse_limit(Some("1")), 1);
        assert_eq!(parse_limit(Some("10")), 10);
        assert_eq!(parse_limit(Some("1000")), MAX_PAGE_LIMIT);
        assert_eq!(parse_limit(Some("5000")), MAX_PAGE_LIMIT, "clamped down");
        assert_eq!(parse_limit(Some(" 25 ")), 25, "whitespace tolerated");

        assert_eq!(paginate(10, Some("5000"), None).len(), 10);
        assert_eq!(paginate(10, Some("0"), None).len(), 1);

        // Garbage cursor is safe: first page, not an error, not a silent skip.
        let garbage = paginate(10, Some("5"), Some("definitely-not-a-cursor"));
        assert_eq!((garbage.start, garbage.end), (0, 5));
        assert_eq!(garbage.next_cursor, Some(encode_cursor(5)));
        assert_eq!(paginate(10, Some("5"), Some("")).start, 0, "empty cursor");
        assert_eq!(paginate(10, Some("5"), Some("  ")).start, 0, "blank cursor");

        // Cursor past the end: empty page, no next cursor.
        let past_end = paginate(10, Some("5"), Some(&encode_cursor(10)));
        assert_eq!((past_end.start, past_end.end), (10, 10));
        assert!(past_end.is_empty());
        assert_eq!(past_end.next_cursor, None);

        // Absurd cursor value clamps to the end instead of panicking.
        let clamped = paginate(10, Some("5"), Some(&encode_cursor(usize::MAX)));
        assert_eq!(clamped.start, 10);
        assert_eq!(clamped.next_cursor, None);

        // Slicing with the returned indices never panics.
        let items: Vec<u32> = (0..10).collect();
        let page = paginate(items.len(), Some("3"), Some(&encode_cursor(3)));
        assert_eq!(&items[page.start..page.end], &[3, 4, 5]);
    }

    #[test]
    fn error_body_json() {
        assert_eq!(
            error_body("Unable to parse ID", "invalid_input", None),
            "{\"error\":\"Unable to parse ID\",\"kind\":\"invalid_input\",\"retry_after\":null}"
        );
        assert_eq!(
            error_body("Rate limited by athletics.app, retry later", "upstream_blocked", Some(300)),
            "{\"error\":\"Rate limited by athletics.app, retry later\",\"kind\":\"upstream_blocked\",\"retry_after\":300}"
        );
        assert_eq!(
            error_body("worker limit", "internal", Some(0)),
            "{\"error\":\"worker limit\",\"kind\":\"internal\",\"retry_after\":0}"
        );

        // Escaping: quotes, backslashes, newlines, tabs, control characters.
        assert_eq!(
            error_body("a\"b\\c", "internal", None),
            "{\"error\":\"a\\\"b\\\\c\",\"kind\":\"internal\",\"retry_after\":null}"
        );
        assert_eq!(
            error_body("line\nbreak\ttab\rcr", "upstream_error", None),
            "{\"error\":\"line\\nbreak\\ttab\\rcr\",\"kind\":\"upstream_error\",\"retry_after\":null}"
        );
        assert_eq!(
            error_body("bell\u{07}bs\u{08}ff\u{0c}", "internal", None),
            "{\"error\":\"bell\\u0007bs\\bff\\f\",\"kind\":\"internal\",\"retry_after\":null}"
        );
        // Non-ASCII passes through as UTF-8, not as escapes.
        assert_eq!(
            error_body("Wédstrijd — 100m", "invalid_input", None),
            "{\"error\":\"Wédstrijd — 100m\",\"kind\":\"invalid_input\",\"retry_after\":null}"
        );

        // Braces or commas in the message cannot break the object.
        let body = error_body("}{ nope", "internal", Some(60));
        assert_eq!(
            body,
            "{\"error\":\"}{ nope\",\"kind\":\"internal\",\"retry_after\":60}"
        );
        assert_eq!(body.matches("retry_after").count(), 1);

        // Every kind serializes to its documented spelling and nothing else.
        assert_eq!(ErrorKind::InvalidInput.as_str(), "invalid_input");
        assert_eq!(ErrorKind::UpstreamBlocked.as_str(), "upstream_blocked");
        assert_eq!(ErrorKind::UpstreamError.as_str(), "upstream_error");
        assert_eq!(ErrorKind::Internal.as_str(), "internal");
        assert_eq!(ErrorKind::NotFound.as_str(), "not_found");
    }

    #[test]
    fn upstream_failures_are_classified() {
        let blocked = classify_upstream_error(
            "athletics.app served an anti-bot challenge page (rate-limited?)",
        );
        assert_eq!(blocked.kind, ErrorKind::UpstreamBlocked);
        assert_eq!(blocked.status, 503);
        assert_eq!(blocked.retry_after, Some(300));

        let limited = classify_upstream_error("upstream said: error code: 1102");
        assert_eq!(limited.kind, ErrorKind::Internal);
        assert_eq!(limited.status, 500);
        assert_eq!(limited.retry_after, Some(60));

        let parse = classify_upstream_error("performance regex did not match: 0:h,0");
        assert_eq!(parse.kind, ErrorKind::UpstreamError);
        assert_eq!(parse.status, 500);
        assert_eq!(parse.retry_after, None);
        assert_eq!(parse.message, "Scraping error: performance regex did not match: 0:h,0");

        // The message survives the round trip through the body serializer.
        assert!(error_body(&parse.message, parse.kind.as_str(), parse.retry_after)
            .contains("Scraping error: performance regex did not match: 0:h,0"));
    }

    #[test]
    fn a_results_page_with_every_mark_stripped_is_a_502() {
        // The message the scraper fails with after its single no-cache refetch came back
        // stripped too (atletiek_nu_api::MARKS_STRIPPED_MARKER).
        let stripped = classify_upstream_error(
            "athletics.app served the results for event_id 40430 with every mark stripped on the first request and on a no-cache refetch: refusing to pass off 777 rows without a single mark as results",
        );
        assert_eq!(stripped.kind, ErrorKind::UpstreamError);
        assert_eq!(stripped.status, 502);
        assert_eq!(stripped.retry_after, None);
        assert!(stripped.message.contains("every mark stripped"));

        // Distinguishable from the generic scraping failure, which stays a 500.
        let parse = classify_upstream_error("performance regex did not match: 0:h,0");
        assert_eq!(parse.kind, ErrorKind::UpstreamError);
        assert_eq!(parse.status, 500);

        // A legitimate no-mark payload never produces this message, so a plain parse error
        // about marks must not be misclassified either.
        let no_mark = classify_upstream_error("row 12 has no mark");
        assert_eq!(no_mark.status, 500);

        // The 502 survives the round trip through the body serializer with its kind.
        let body = error_body(&stripped.message, stripped.kind.as_str(), stripped.retry_after);
        assert!(body.contains("\"kind\":\"upstream_error\""), "{}", body);
        assert!(body.contains("every mark stripped"), "{}", body);
    }

    #[test]
    fn health_body_json() {
        assert_eq!(
            health_body("bcf266a"),
            "{\"ok\":true,\"version\":\"bcf266a\",\"cache\":\"ok\"}"
        );
        assert_eq!(
            health_body("v1\"x"),
            "{\"ok\":true,\"version\":\"v1\\\"x\",\"cache\":\"ok\"}"
        );
    }
}
