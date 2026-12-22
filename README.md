# atletiek-nu-api

A Rust library and HTTP API for scraping [athletics.app](https://athletics.app) (previously [atletiek.nu](https://atletiek.nu)) data.

## Cloudflare Turnstile

The athletics.app website now uses **Cloudflare Turnstile** anti-bot protection on most web-facing pages. This blocks the traditional web scraping endpoints. The **mobile endpoints** (`athleteapp.php`) are **not affected** and should be preferred.

| Endpoint type | Blocked by Cloudflare | Recommendation |
|---------------|----------------------|----------------|
| Web (`/atleet/`, `/wedstrijd/`, `feeder.php`) | Yes | Avoid — will return challenge pages |
| Mobile (`athleteapp.php`) | No | Preferred — reliable and richer data |

## API endpoints

### Mobile endpoints (recommended)

These endpoints use the athletics.app mobile API and are **not blocked by Cloudflare**.

---

#### `GET /mobile/athletes/profile/<id>`

Returns an athlete's personal bests with full per-event performance history, plus every
competition they took part in — the bulk direction of the `deelnemer_id` → athlete mapping.

**Parameters:**
- `id` — athlete ID (`ranglijst_score_koppel_id`)

**Response includes:**
- Personal bests with event name, performance, wind speed, hand-measured flag, indoor flag, location, country code, date
- Per-event performance history with wind speed, location, country code, delta/progression
- `participations`: every `deelnemer_id` of this athlete (newest first, each id once), with the
  competition, location, country code and date of the participation and a `kind` of
  `individual` or `relay`. The competition is **display text**: the origin names a competition id
  only for this athlete's last competition, so a row has none — use
  `/mobile/competitions/resolve` with the name and the date to get one

**Example response:**
```json
{
  "athlete_id": 870565,
  "name": "John Doe",
  "participations": [
    {
      "deelnemer_id": 2789025,
      "kind": "individual",
      "competition": "WACT Bronze EA - IFAM Outdoor",
      "location": "Oordegem",
      "country_code": "be",
      "year": 2026,
      "month": 8,
      "day": 1
    },
    {
      "deelnemer_id": 2476307,
      "kind": "relay",
      "competition": "Brabantse Kampioenschappen voor Pupillen Teams",
      "location": "Vught",
      "country_code": null,
      "year": 2025,
      "month": 9,
      "day": 13
    }
  ],
  "personal_bests": [
    {
      "event": "100m",
      "performance": "10.85",
      "performance_value": 10.85,
      "wind_speed": 1.2,
      "hand_measured": false,
      "location": "Amsterdam",
      "country_code": "nl",
      "date": "15 Jun 2024",
      "not_important": false,
      "indoor": false,
      "history": [
        {
          "performance": "10.85",
          "performance_value": 10.85,
          "wind_speed": 1.2,
          "hand_measured": false,
          "location": "Amsterdam",
          "country_code": "nl",
          "date": "15 Jun 2024",
          "delta": "-0.03"
        }
      ]
    }
  ]
}
```

---

#### `GET /mobile/competitions/search?country=<country>&start=<date>&end=<date>&query=<text>`

Search for competitions using the mobile API.

**Parameters:**
- `country` — ISO2 country code (e.g. `NL`, `BE`, `FR`)
- `start` — start date (`YYYY-MM-DD`)
- `end` — end date (`YYYY-MM-DD`)
- `query` — *(optional)* search text

**Response includes:**
- Competition ID, name, location, date display
- Number of registrations
- Club-only flag, World Athletics recognized flag, cancelled flag

A competition that spans several days is listed **once**, with `date_start` and `date_end`
(`"2024-05-04"` / `"2024-05-05"`); `date_end` equals `date_start` for a single-day competition.
`location` no longer carries the folded `Club members only` marketing prefix — use `club_only`.

---

#### `GET /mobile/competitions/resolve?name=<name>&date=<date>&country=<country>`

Resolve the competition a harvested name + date refers to — the direction a `participations` row
needs, since that row carries its competition as display text and no id.

**Parameters:**
- `name` — the competition name as the page printed it
- `date` — one competition day (`YYYY-MM-DD`)
- `country` — *(optional)* ISO2 country code, default `NL`

**Response:**
```json
{
  "name": "Reusel Meerkampen Loopdriekamp mei 2024",
  "date": "2024-05-05",
  "competition_id": 40330,
  "matches": [
    { "id": 40330, "name": "Reusel Meerkampen Loopdriekamp mei 2024", "date_start": "2024-05-04", "date_end": "2024-05-05", "...": "…" }
  ]
}
```

`competition_id` is `null` unless exactly one calendar entry carries that name on that day: names
are shared, so the candidates come back in `matches` rather than a guess. Name comparison ignores
case, repeated spaces and a trailing `(Location)` (the calendar prints `WACT Bronze EA - IFAM
Outdoor (Oordegem)`, a participation says `WACT Bronze EA - IFAM Outdoor`), and a `date` inside a
multi-day competition's range matches it — including a day after the competition started. Pass
`country` from the participation's `country_code`, uppercased. One calendar request per call.
Worker route: the standalone `api` binary does not mount it.

> Why not on the participation row itself: the profile page names a competition id only for the
> athlete's **last** competition (measured: one distinct `event_id` link across 180 participations
> of athlete 870565), so a per-row id would be filled on one row and `null` on the rest.

---

#### `GET /mobile/competitions/<id>/registrations?limit=<n>&cursor=<opaque>`

> ✅ **The supported way to list the participants of a competition.** Answers without a Cloudflare
> Turnstile challenge, unlike the web variant.

The `registration` list is a stable slice ordered by `participant_id`, so walking the cursor cannot
skip or repeat a participant:

```json
{
  "competition_id": 39688,
  "limit": 200,
  "participants": [ { "participant_id": 1768105, "name": "…", "category": "…", "events": ["…"] } ],
  "next_cursor": "v1-…"
}
```

- `limit` — page size, default `200`, clamped to `1..=1000`.
- `cursor` — opaque value from the previous response's `next_cursor` (also advertised as
  `Link: <…?limit=…&cursor=…>; rel="next"`). `next_cursor` is `null` on the last page. An unknown or
  malformed cursor yields the first page rather than an error.
- `GET /v1/competitions/registrations/<id>` is the **legacy alias**: it returns the bare array with no
  pagination, and it is not the route new clients should target.

---

#### `GET /mobile/events/<event_id>/results/tables`

How a client finds the `onderdeel_id`s of a competition. Every published table, with the id that
filters it and the section it belongs to:

```json
{
  "event_id": 40017,
  "tables": [
    { "onderdeel_id": 4880, "section_id": 366469, "section": "Senior Men · 60 meter sessie 2", "discipline": "60 meter sessie 2" },
    { "onderdeel_id": 4886, "section_id": 366470, "section": "Senior Women · 60 meter sessie 2", "discipline": "60 meter sessie 2" }
  ]
}
```

The ids appear nowhere else — not in the program, not in the detail payload — and they are scoped to
one competition, so group by `onderdeel_id` and feed one to the results route below. `discipline` is
**display text only**: it is omitted when the header names just the section, or names a *round*
(`Final`, `Semi-final`, `Heat 2`, …) instead of a discipline — a round says which race the table is,
not which discipline it belongs to — so never join on that string; `onderdeel_id` is the key. A
competition that has not opened its startlists yet answers `200` with an empty list —
`{"event_id": 40223, "tables": []}` — because nothing published is a normal state, not a server
error; the answer is cached like any other results payload. Only a page that is not a results page
at all stays an error.

---

#### `GET /mobile/events/<event_id>/results?onderdeel_id=<id>`

One field of one event, with both ids on every row.

**Parameters:**
- `event_id` — competition id
- `onderdeel_id` — the discipline id **this competition** uses (`12` for 39688's 100 m, `4880` for one
  of 40017's 60 m sessions). The ids are not global, so read one from the competition's own markup;
  omitting it returns every table of the competition (large: 457 rows / ~550 KB for a one-day meet).
  There is no `discipline=<name>` shortcut any more — a name→id table cannot be correct for
  competitions that number their own events, so that parameter is a `400` explaining this.

**Response:**

```json
{
  "event_id": 39688,
  "onderdeel_id": 12,
  "discipline": null,
  "rows": [
    {
      "position": 1, "participant_id": 1762647, "athlete_id": null,
      "section": "U20/U18 Vrouwen", "section_id": 351707,
      "raw_result": "12.11", "value": 12.11, "unit": null, "wind_speed": -0.3,
      "status": "finished", "points": 850, "is_hand_measured": false, "is_indoor": false
    }
  ]
}
```

`status` is one of `finished|dnf|dns|dq|no_mark`; a row without a numeric mark has `value: null`
(the crate never leaks the `-2`/`-3`/`9999996..8` sentinels). `athlete_id` is `null` here because the
page does not carry it — join with `/mobile/athletes/by-participant/<participant_id>`.

`unit` is `"s"` for a time and `"m"` for a field mark, and `null` when the page does not say. A mark
with a `:` is always a time; any other mark takes its unit from the discipline label in the section
header (`12.11` is seconds under `100 metres`, `5.98` is metres under `Long jump`). A filtered page
prints no discipline label, so its bare decimals stay `null` — labels also differ per language
(`100 metres` vs `Hoogspringen sessie 2`), and a combined event (`Meerkamp`) is never labelled.

`discipline` is filled only when a section header prints one (an unfiltered page does); a filtered
page's headers name sections only, so it is `null`. A header that names a *round* (`Final`, `Heat 2`)
prints no discipline either, so it stays `null` as well — the field is display text, never a join key.

`section`/`section_id` name the block a row belongs to (gender × age category), and `onderdeel_id`
is the id of the table the row came from, so an unfiltered payload is self-describing too. **Places
restart at 1 per section**, so one discipline with two sections (the 100 m has a women's block and a
men's block) yields two rows with `position: 1`; group by `section_id` before ranking.

---

#### `GET /mobile/athletes/by-participant/<deelnemer_id>`

Maps a per-competition participant id (`deelnemer_id`) to the athlete's global id
(`ranglijst_score_koppel_id`), which is the ground-truth link between participants and athletes.

```json
{ "deelnemer_id": 1768105, "athlete_id": 870444, "name": "Nikki Verweij" }
```

The parser refuses to answer if the page does not resolve to exactly one distinct athlete id, rather
than picking one.

This is the one-participant direction. A profile (`/mobile/athletes/profile/<id>`) carries the whole
`participations` list the other way round, ~180 ids per request, so profile-first harvesting costs a
few hundred calls where this route needs one per participant.

---

### Response format, caching and limits

- **Errors** are `application/json` with `Cache-Control: no-store`:
  `{"error": "human sentence", "kind": "invalid_input|upstream_blocked|upstream_error|internal|not_found", "retry_after": 300|null}`.
  A `503 upstream_blocked` carries `Retry-After`; honour it and back off the whole host instead of
  retrying single requests.
- **Successes** carry `Cache-Control` and a strong `ETag` per data class (calendar, detail/program,
  registrations, results), and answer `If-None-Match` with `304`. Compressed contract: the edge TTL
  table and the worker's measured cost per route live in
  [api-cfworker/README.md](./api-cfworker/README.md).
- **`GET /health`** answers `{"ok":true,"version":"…","cache":"ok"}` without touching athletics.app,
  so uptime monitors cost nothing upstream.
- The hosted worker is subject to Cloudflare's CPU limit and to athletics.app's own rate limiting
  (~50 requests per 10 minutes before the origin starts serving anti-bot challenges), which is what
  the caching above exists to avoid.

### Payload notes

- The federation flag is called `world_athletics_recognized` on **both** the calendar element and the
  competition detail. `federation_recognized` is still emitted on the detail object as a deprecated
  duplicate for one release.
- `personal_bests[].performance` is a number **or `null`** when the profile page carries a
  placeholder mark (`0:h,0`, `h`, `DNS`); the raw cell text is kept in `display_performance` and one
  unreadable mark no longer fails the whole profile.
- Profile `participations` are one entry per `deelnemer_id`, newest first. Relay teams the athlete ran
  in are included with `kind: "relay"` and are **not** the athlete's own entry: never map a relay
  `deelnemer_id` onto the athlete. `competition`/`location`/date can be `null` for a relay, because
  the origin only renders the context of the competition block it loaded.
- `competitions/results/<participant>` rows carry `event_id` next to `event_url`.
- Registration text (`name`, `category`, `club_name`, `team_name`, `events`) is HTML-decoded, so an
  apostrophe arrives as `Bibi van 't Veld` instead of `Bibi van &#039;t Veld`.
- Program `events` entries are the discipline names as printed (`"100 metres"`). They carry no
  `onderdeel_id`: that id is scoped to one competition, so it must be read from the competition's
  own tables with `/mobile/events/<event_id>/results/tables`.

---

### Web endpoints (legacy)

These endpoints scrape the athletics.app web pages directly. **Most are now blocked by Cloudflare Turnstile** and will fail with an anti-bot challenge error.

---

#### `GET /competitions/search?start=<date>&end=<date>&query=<text>`

> ⚠️ **Blocked by Cloudflare** — use `/mobile/competitions/search` instead.

Search for competitions in a given time period.

**Parameters:**
- `start` — start date (`YYYY-MM-DD`)
- `end` — end date (`YYYY-MM-DD`)
- `query` — *(optional)* search text

---

#### `GET /competitions/registrations/<id>`

> ⚠️ **Blocked by Cloudflare** — no mobile alternative with equivalent data.

List all registrations for a competition.

**Parameters:**
- `id` — competition ID

---

#### `GET /competitions/results/<id>`

> ⚠️ **Blocked by Cloudflare** — no mobile alternative.

List all performances for a participant ID, alongside competitions and timetable.

**Parameters:**
- `id` — participant ID

---

#### `GET /athletes/search/<query>`

Search for athletes by name. Uses the mobile endpoint internally, so this still works.

**Parameters:**
- `query` — search string

---

#### `GET /athletes/profile/<id>`

> ⚠️ **Blocked by Cloudflare** — use `/mobile/athletes/profile/<id>` instead (with richer data).

Returns the athlete's profile with personal bests.

**Parameters:**
- `id` — athlete ID

---

## Data comparison: Web vs Mobile

| Data field | Web profile | Mobile profile |
|------------|:-----------:|:--------------:|
| Personal bests | ✅ | ✅ |
| Wind speed (PR) | ❌ | ✅ |
| Hand-measured flag | ❌ | ✅ |
| Indoor flag | ❌ | ✅ |
| Country code | ❌ | ✅ |
| Performance history | ⚠️ Float + date only | ✅ Full details |
| History: wind speed | ❌ | ✅ |
| History: location | ❌ | ✅ |
| History: country | ❌ | ✅ |
| History: progression delta | ❌ | ✅ |

## Building

### Library

```bash
cargo build --release -p atletiek_nu_api
```

### HTTP API server

```bash
cargo build --release --bin api
```

A pre-built binary is also available from [GitHub Releases](https://github.com/zeskeertwee/atletiek-nu-api/releases).

## Cloudflare worker API

A hosted version is available at `https://atnapi.juandomingo.net` using Cloudflare Workers. See [api-cfworker/README.md](./api-cfworker/README.md) for details.

## Note

The scraper still has bugs and may not handle all pages. Please create an issue if you encounter a problem.
