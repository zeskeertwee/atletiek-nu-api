# Cloudflare worker API endpoints

A thin, cached JSON front-end for `athletics.app`. The `atletiek_nu_api` crate does the
scraping/parsing; this worker only routes, caches and shapes errors. Everything is served from
`https://atnapi.juandomingo.net`.

Two route families exist:

* **mobile** (`/mobile/...`) — talks to `athleteapp.php`, which is **not** behind Cloudflare
  Turnstile. **This is the supported, recommended family** for anything automated. Registrations
  live at `/mobile/competitions/{id}/registrations` (the supported, paginated route);
  `/v1/competitions/registrations/{id}` is its legacy alias.
* **web** (`/competitions/search`, `/competitions/results/{id}`,
  `/competitions/registrations/{id}`, `/athletes/profile/{id}`) — talks to the public website,
  which *is* behind Cloudflare Turnstile and will answer `503 upstream_blocked` from time to
  time. Keep them for compatibility and for data only they carry (a participant's full results).

---

## Routes

`GET /health`
---
`200 {"ok":true,"version":"<git sha>","cache":"ok"}`

Liveness only: **no upstream request**, so an uptime monitor costs nothing. Use this (not the
data routes) to decide whether the deployment is alive.

`GET /competitions/results/[id]` — web family
---
`id`: a valid participant ID

Returns all performances for the participant ID, alongside all competitions they participated in, and the timetable for the competition (for the specific athlete).

`GET /competitions/registrations/[id]` — web family
---
`id`: a valid competition ID

Returns all registrations for the given competition. Uses the `get_competition_registrations_web`
function (parses the website).

`GET /mobile/competitions/[id]/registrations?[limit]&[cursor]` — mobile family, **supported**
---
`id`: a valid competition ID

`limit`: *optional* page size — defaults to `200`, clamped into `1..=1000`

`cursor`: *optional* opaque cursor, taken verbatim from a previous `next_cursor` (or from the
`Link` header)

One page of the competition's registration list, ordered by `participant_id` so that a page is a
stable slice:

```json
{
  "competition_id": 39688,
  "limit": 10,
  "participants": [
    {
      "participant_id": 1768105,
      "name": "Nikki Verweij",
      "category": "MD",
      "club_name": "AV Fortius",
      "team_name": null,
      "events": ["100m", "verspringen"],
      "out_of_competition": false
    }
  ],
  "next_cursor": "v1-9e3779b97f4a7c1f"
}
```

This is the **supported** registrations route: it scrapes the mobile `athleteapp.php` endpoint,
which is not behind Cloudflare Turnstile, and it is the one that will keep gaining fields.

* `next_cursor` is `null` on the last page (and for an empty competition).
* When it is not `null`, the same response also carries
  `Link: </mobile/competitions/39688/registrations?limit=10&cursor=v1-…>; rel="next"`, so a client
  can page without parsing the body. Header and body always agree, and the `304` for a matching
  `If-None-Match` carries the same `Link`.
* A **missing or empty** `limit` uses the default. Anything that is not a plain non-negative
  integer (`?limit=abc`, `?limit=-5`, `?limit=1.5`, a 24-digit number) is a `400` with
  `kind: invalid_input` — this route refuses to hide a client bug behind a default. A representable
  numeric value outside `1..=1000` is clamped (`limit=0` → `1`, `limit=99999` → `1000`), and the
  envelope reports the *effective* limit, not what was asked.
* A cursor is opaque and version-prefixed: never build one yourself. An **unknown, truncated or
  garbled** cursor is not an error — it falls back to the first page — so a stale or hand-edited
  cursor restarts the walk instead of failing with a `500` or silently skipping participants.
* Cursors are positions in the *sorted* list, so a page is stable as long as the upstream
  registration list is: fetching `?limit=10` three times in a row returns the same ten ids. If
  athletes register in between, later pages shift; treat `participant_id`s (not positions) as the
  source of truth for completeness.
* Each page is its own cache entry — the full URL is the key — so a sweep of 7 pages costs 7 origin
  requests on a cold cache, and `If-None-Match` works per page like everywhere else.
* Text fields (`name`, `category`, `club_name`, `team_name`, `events`) are HTML-decoded, so an
  apostrophe arrives as `Bibi van 't Veld` and not as `Bibi van &#039;t Veld`. The origin serves
  these lists escaped inside a `<script>` element; decoding happens in the parser, for both this
  route and the `/v1` alias.

`GET /v1/competitions/registrations/[id]` — mobile family, **legacy alias**
---
`id`: a valid competition ID

The same registrations as the route above, **unpaginated and as a bare JSON array** (`[{…}]`), with
no envelope and no `Link` header. It ignores `limit`/`cursor` (an `?limit=abc` here is silently
ignored, not a `400`). It is kept so existing clients keep working; it is the legacy alias, not the
future. New clients should use `/mobile/competitions/{id}/registrations`, which can grow fields (an
envelope can, a bare array cannot) and which is the only paginated registrations route.

`GET /competitions/search?[start]&[end]&[query]` — web family
---
`start`: the start date of the timeframe (`YYYY-MM-DD`)

`end`: the end date of the timeframe (`YYYY-MM-DD`)

`query`: *optional* search query

Returns all competitions in the given timeframe matching the query, if given.

`GET /mobile/competitions/search?[start]&[end]&[query]&[country]` — mobile family, **recommended**
---
Same parameters as above plus `country` (ISO-2, default `NL`). Same shape, no Turnstile. This is
the expensive route (up to ~235 KB and seconds of scraping for a year of competitions), which is
exactly why it is cached for a day at the edge — see the cache table.

`GET /mobile/competitions/resolve?name=[name]&date=[date]&[country]` — mobile family
---
`name`: the competition name as a participation printed it
`date`: one competition day (`YYYY-MM-DD`)
`country`: *optional* ISO-2 country code, default `NL` — pass the participation's `country_code`
uppercased, or a Belgian meeting will not be found

`{name, date, competition_id, matches}`: the calendar entries whose name equals `name` (case and
repeated whitespace ignored, and a trailing `(Location)` that the calendar prints while a
participation strips it is ignored too) and whose `date_start`/`date_end` contain `date`. `competition_id` is
the origin's id **only when exactly one entry matches** — two meetings can share a name, so an
ambiguous name comes back as `null` with the candidates in `matches` instead of a guess. One
calendar request per call, cached as a calendar window (a day already behind us is immutable).

This exists because a participation row carries its competition as display text: the profile page
names a competition id only for the athlete's *last* competition, so the id cannot come from
there. See [`models::competition_lookup`](../atletiek-nu-api/src/models/competition_lookup.rs).

`GET /mobile/competitions/detail/[id]` — mobile family
---
`id`: a valid competition ID

Competition metadata (name, date, location, description) plus the categories table: age groups,
their events and pricing.

`GET /mobile/competitions/program/[id]` — mobile family
---
`id`: a valid competition ID

The full program: gender groups → age categories → event groups → events, e.g.

```json
{
  "gender_groups": [
    {
      "gender": "Men",
      "categories": [
        {
          "name": "U18 Men",
          "event_groups": [
            { "label": "Track Events", "events": [
                "100 metres",
                "400 metres hurdles (84cm)"
            ] }
          ]
        }
      ]
    }
  ]
}
```

Events are the discipline names as the program prints them. There is deliberately **no
`onderdeel_id`** on them: this endpoint carries no ids, and `onderdeel_id` is scoped to one
competition — 39688 numbers the 100 m `12`, while competition 40017 numbers its 60 m sessions
`4880` — so an id resolved from the name would filter to nothing for the competitions that number
their own events. To learn the ids, call `/mobile/events/{event_id}/results/tables` (below).

`GET /mobile/events/[event_id]/results/tables` — mobile family, **how to find the ids**
---
`event_id`: a valid competition ID

Every result table the competition has published, one entry per `div.startlist-athlete-list`, with
the id that filters it and the section it belongs to:

```json
{
  "event_id": 40017,
  "tables": [
    { "onderdeel_id": 4880, "section_id": 366469, "section": "Senior Men · 60 meter sessie 2", "discipline": "60 meter sessie 2" },
    { "onderdeel_id": 4886, "section_id": 366470, "section": "Senior Women · 60 meter sessie 2", "discipline": "60 meter sessie 2" }
  ]
}
```

* This is the discovery call for `?onderdeel_id=` on the route below. The ids exist nowhere else:
  the program and the detail payloads have none, and the origin scopes them to one competition.
* `onderdeel_id` is the filter; `section_id`/`section` say which block of that discipline the table
  is; `discipline` is filled when the header prints one (a filtered page's header names only the
  section). It is display text only and is **omitted** when the header names a round (`Final`,
  `Semi-final`, `Heat 2`, …) rather than a discipline — key on `onderdeel_id`, never on the string.
  Group the entries by `onderdeel_id` to see the sections of one discipline.
* It costs one upstream page and no row parsing, and it is cached like a results payload
  (`public, max-age=60`, an hour at the edge).
* A competition that has not opened its startlists yet has no tables at all: that is a `200` with
  an empty `tables` list, not an error — nothing published is a normal state of a competition, and
  a `500` would push clients into retry ladders for it. A broken scrape stays distinguishable: only
  a page that has the results wrapper (`div.page-content.page-event-startlist` with the matching
  `data-event_id`) but no table answers empty; a page with neither wrapper nor table is still an
  error.

`GET /mobile/events/[event_id]/results?[onderdeel_id]` — mobile family, **recommended**
---
`event_id`: a valid competition ID

`onderdeel_id`: *optional* discipline id **of this competition** — the id the origin itself filters
the table on (`12` for 39688's 100 m, `4880` for one of 40017's 60 m sessions). It is not a global
constant; take it from the competition's own markup or from a response you already have. There is no
`discipline` parameter: the worker has no name→id table, because such a table would be wrong for
every competition that numbers its own events. Passing `discipline` is a `400` that says so.

The whole field of one event — one row per participant in **one** discipline, carrying both ids:

```json
{
  "event_id": 39688,
  "onderdeel_id": 12,
  "discipline": null,
  "rows": [
    {
      "position": 1,
      "participant_id": 1762647,
      "athlete_id": null,
      "section": "U20/U18 Vrouwen",
      "section_id": 351707,
      "raw_result": "12.11",
      "value": 12.11,
      "unit": null,
      "wind_speed": -0.3,
      "status": "finished",
      "points": 850,
      "is_hand_measured": false,
      "is_indoor": false
    }
  ]
}
```

This is the per-field route the web family cannot offer (`/wedstrijd/uitslagenonderdeel/...` is
Turnstile-blocked). It is the ~9× request reduction a backfill wants: one request per event and
discipline instead of one per participant.

* **One discipline per request, by id.** `onderdeel_id` is the only filter, and the worker does not
  map names to ids (there is no such table any more): **the ids are scoped to one
  competition** — 39688 numbers the 100 m `12`, 40017 numbers its 60 m sessions `4880`, and asking
  40017 for `12` matches no table at all. Take an id from the competition's own markup or from a
  response you already have for that competition.
* A filter that matches **no** table in that competition is an error (`upstream_error`, message
  saying the ids are scoped to one competition) rather than `{"rows": []}`: an empty field is
  indistinguishable from "nobody competed".
* A **non-numeric or empty** `onderdeel_id` is a `400` (`Invalid onderdeel_id: '<value>' (expected a
  numeric discipline id)`), and so is the removed `discipline` parameter — its `400` says the ids are
  scoped to one competition and to pass the numeric one.
* Omitting the parameter returns **every** result table of the competition — allowed, but large
  (457 rows for 39688, ≈91 KB of JSON from ≈560 KB of upstream HTML) and rarely what you want;
  `?onderdeel_id=12` narrows the same competition to 43 rows (≈8.5 KB).
* Row fields: `position` (`null` when the athlete has no place, e.g. DNS), `participant_id` (the
  `deelnemer_id` used by `/mobile/competitions/{id}/registrations` and
  `/mobile/athletes/by-participant/{deelnemer_id}`), `athlete_id` — **always `null`**: this page
  carries no global athlete id at all, so the join is one
  `/mobile/athletes/by-participant/{participant_id}` hop rather than a fabricated `0`. `section` and
  `section_id` name the block a row belongs to (gender × age category, e.g. `U20/U18 Vrouwen` /
  `351707`), and `onderdeel_id` is the id of the table the row came from — so an unfiltered payload
  is self-describing too. **Places restart at 1 in every section**, so group by `section_id` before
  ranking anything — a payload for one discipline usually holds two sections (here 21 women's rows
  and 22 men's). `raw_result` is
  the mark exactly as printed (`12.11`, `2:15.98`, `DNS`, `NM`); `value` is that mark as a number
  (`2:15.98` → `135.98`); a sentinel (`-2`, `-3`, `9999996…`) or a status row never leaks through as
  a number — `value` is `null` and `status` says why. `unit` is `"s"` for a time and `"m"` for a
  field mark, `null` when the page does not say: a mark with a `:` is always a time, and any other
  mark takes its unit from the discipline label in the section header (`12.11` under
  `100 metres` is seconds, `5.98` under `Long jump` is metres). A filtered page prints no discipline
  label, so its bare decimals stay `null`; the labels are per language and a combined event
  (`Meerkamp`) is never labelled.
  `wind_speed` is m/s as printed (also on rows without a mark); `points` the points footer;
  `is_hand_measured` a trailing `h` on the mark; `is_indoor` is always `false` — this markup has no
  indoor marker.
* `discipline` is only filled when a section header prints one (an unfiltered page does:
  `U20/U18 Vrouwen · 100 metres`); on a filtered page the headers name sections only, so it is
  `null`. A header that names a round (`Final`, `Heat 2`) prints no discipline either, so it stays
  `null` — display text, never a join key.
* `status` is one of `finished`, `dnf`, `dns`, `dq`, `no_mark` (an empty mark cell, `NM`, or a mark
  that is not a number are all `no_mark`).
* Cached as a results payload: `public, max-age=60`, an hour at the edge, with the usual `ETag` /
  `If-None-Match` → `304`. Errors are `no-store`.
* The origin only renders mark text when the request carries a browser `User-Agent`; the worker
  always sends one, so a page of nothing but `no_mark` rows means the competition really has no
  results yet, not that something was dropped.

`GET /athletes/search/[query]`
---
`query`: the search string

Returns a list of all athletes with a name matching `query`

`GET /athletes/profile/[id]` — web family
---
`id`: a valid athlete ID

Returns information on the athlete's profile

`GET /mobile/athletes/profile/[id]` — mobile family, **recommended**
---
`id`: a valid athlete ID

Name, personal bests and performance history (with wind speed, location and country per
performance), plus `participations`: every `deelnemer_id` of this athlete, newest first, each id
once, with `kind` (`individual`/`relay`), competition, location, country code and date. That list is
the bulk direction of the identity mapping — one profile covers ~180 participants, where
`by-participant` covers one. Makes two upstream requests per cache miss (the list comes on the same
`do=get` page as the name).

`GET /mobile/athletes/by-participant/[deelnemer_id]` — mobile family, **recommended**
---
`deelnemer_id`: a valid participant ID — the per-competition `participant_id` that
`/mobile/competitions/{id}/registrations` returns

The one hop from a registration row to an athlete: a `deelnemer_id` only identifies an athlete
*inside* one competition, while every athlete route takes the global id.

```json
{"deelnemer_id": 1768105, "athlete_id": 870444, "name": "Nikki Verweij"}
```

`athlete_id` is the global id (`ranglijst_score_koppel_id`) that `/mobile/athletes/profile/{id}` and
`/athletes/profile/{id}` accept. The upstream page repeats that id in several places (season
selector, result links, follow widget); if two copies disagree, or the page carries none, the
worker answers `500 upstream_error` instead of guessing which athlete was meant. A non-numeric
`deelnemer_id` is a `400` with `kind: invalid_input` (`Invalid deelnemer_id: <value>`). Cached as an
athlete payload — see the cache table.

---

## Errors

Every non-2xx response is `application/json` with this body:

```json
{"error": "human sentence", "kind": "invalid_input", "retry_after": null}
```

`kind` is one of:

| `kind` | status | meaning | what a client should do |
|---|---|---|---|
| `invalid_input` | 400 | bad id, query, date, page size, method | fix the request, do not retry |
| `upstream_blocked` | 503 | athletics.app served an anti-bot challenge | honour `Retry-After`, back off |
| `upstream_error` | 500 | the origin answered but scraping/parsing failed | do not retry immediately; report it |
| `internal` | 500 | the worker itself failed (incl. a Cloudflare limit) | back off, see `retry_after` |
| `not_found` | 404 | no such route | fix the request |

`retry_after` mirrors the `Retry-After` header (seconds) when one is set.

**A `503` is not a per-route problem.** The worker is one host fronting one origin: an anti-bot
challenge means *every* route will fail the same way for the next few minutes. Honour
`Retry-After` (300 s on a challenge), back off the **whole host**, not just the failed path, and
add jitter — retrying other routes immediately will only extend the block.

Errors are never cached: they always carry `Cache-Control: no-store` and are never written to the
edge cache, so a transient failure cannot be pinned to a path (an earlier design could serve a
`503` for an hour).

All responses, including errors and `304`s, carry `X-ATNAPI-Version: <git sha>` so a client can
tell which deployment answered.

---

## Caching

Every 2xx JSON response carries an `ETag` (a strong tag: FNV-1a hash of the body plus its length)
and a `Cache-Control`. Send `If-None-Match` on a re-scan and the worker answers `304 Not
Modified` (no body, same `ETag`/`Cache-Control`) — that is cheap for both sides and works the same
whether the response came from the origin or from the worker's own cache.

| Data class | `Cache-Control` (client) | Edge TTL (`caches.default`) |
|---|---|---|
| calendar, window already ended | `public, max-age=31536000, immutable` | 1 day |
| calendar, current/future window | `public, max-age=3600` | 1 day |
| competition detail / program | `public, max-age=604800` | 1 week |
| athlete search / profile / `by-participant` | `public, max-age=43200` | 12 hours |
| registrations — each page of `/mobile/competitions/:id/registrations`, and the `/v1` alias | `public, max-age=3600` | 1 hour |
| participant results (`/competitions/results/:id`) and event results (`/mobile/events/:event_id/results`, each discipline) | `public, max-age=60` | 1 hour |
| `/health` | `public, max-age=300` | 5 minutes |
| any non-2xx | `no-store` | never cached, no `ETag` |

Where the two differ, the response says so with `s-maxage`, and an `Expires` header repeats the
edge TTL for caches that ignore `Cache-Control`.

Cache keys are the **full request URL**, query string included, so every `?limit=`/`?cursor=` page
of a paginated route is cached on its own for the same TTL. Send `If-None-Match` per page.

Debug header: `X-poke-cache: true` skips the cache read for one request (the new response is
still written back), useful to force a re-scrape.

---

## Worker limits, and why the cache table matters

The worker runs inside Cloudflare's CPU budget and Cloudflare's per-worker limits. Measured on
2026-12-08: after roughly **fifty requests in ten minutes** every route answered
`error code: 1102` (a Cloudflare worker-side limit) for about a minute, then recovered. From the
outside that is indistinguishable from a broken deployment, which is why the error contract above
exists and why errors are never cached.

The cost is not spread evenly:

| Route | Measured |
|---|---|
| `/mobile/competitions/search` (calendar) | 234 416 bytes / 1 074 competitions, 2 504–4 550 ms |
| detail, program | ~1 KB, 50–100 ms |
| `/mobile/competitions/:id/registrations` | 350 771 bytes of upstream HTML for 295 participants; the largest competition declares 1 268 (≈233 KB as one array, ≈37 KB per 200-row page) |
| `/mobile/events/:event_id/results` | 559 777 bytes of upstream HTML / 457 rows for a whole competition (≈91 KB JSON); 104 184 bytes / 43 rows for one discipline (≈8.5 KB JSON) |

So:

* **Treat the worker as rate-limited, not infinite.** The calendar is edge-cached for a day and
  detail/program for a week precisely so re-scans do not reach the origin.
* **Send `If-None-Match`** on every re-scan of a route you have already fetched.
* **Keep registration pages small when you do not need them all.** `?limit=50` on a 1 268-entry
  competition is ~9 KB per response instead of ~233 KB. Pagination happens inside the worker, so
  the origin parses the whole list for *every* page: a cold 7-page sweep is 7 origin requests, which
  is why the pages are cached individually.
* **Ask for one discipline** on `/mobile/events/:event_id/results`: `?onderdeel_id=12` is 43 rows
  where the unfiltered page is 457 for the same competition, and the origin does the filtering.
* **On `503`, stop the host, not the path**: honour `Retry-After`, sleep with jitter, resume
  gradually. On `internal` with `retry_after: 60`, the worker itself is being throttled — the same
  advice applies.
* **Use `/health` for liveness.** It makes no upstream request and costs nothing, so a monitor
  that polls it does not consume the budget the data routes need.
* Prefer the mobile family (one origin request per result-scoped resource, no Turnstile
  interstitial) and fetch the smallest resource that answers the question.
