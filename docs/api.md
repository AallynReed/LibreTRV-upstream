# The HTTP API

trvd gives its data as JSON at `auth.public_url`, for a dashboard, the launcher or another program. trvd has no
dashboard of its own. The API is off until `trvd.yaml` has it on:

```yaml
api:
  enabled: true
  off: [market]
```

`off` lists the parts that stay off: `status`, `boards`, `players`, `market`, `clubs`, `winners`, `events` and `me`. A
part that is off answers 404 with the error `off`.

## For everyone

| Address | What it gives |
|---|---|
| `/api/v1/status` | The server's name, build, players online and when it started |
| `/api/v1/boards` | The leaderboards |
| `/api/v1/boards/{id}` | A leaderboard's places. `period` is `current` or `last` |
| `/api/v1/players/{name}` | The classes, mastery, power rank and primary club of a player whose profile is public |
| `/api/v1/players/{name}/boards` | The player's places |
| `/api/v1/players/by-id/{id}` | The same two by account number, also with `/boards` |
| `/api/v1/players?name=` | The players with a public profile whose name starts with it: at least 3 letters, and 20 players at most |
| `/api/v1/market` | What the Marketplace asks for each item in each currency. `item` picks an item by its path and `name` those whose name holds it |
| `/api/v1/clubs` | The clubs with their level and number of members. `name` picks those whose name holds it |
| `/api/v1/clubs/{id}` | A club with the members whose profile is public |
| `/api/v1/winners` | The last daily and weekly contests with their first three |
| `/api/v1/winners/{board}` | Everyone who won a tier of one of them |
| `/api/v1/events` | The events and bonuses that are on or start within `days` (30, at most 90) |

Lists come in pages: `page` starts at 1 and `per_page` is at most 100. Answers are kept for a minute and have an `ETag`.

A profile is private until its player shows it. A player may also be left off the leaderboards. Contests of clubs are not
in `winners`, since trvd keeps their members' places and not the club's.

## A player's own data

Post `username`, `password` and `keep=1` to `/launcher/signin`. The answer has a `token`, which ends 30 days after its
last use, when the password changes or when an admin revokes the account's tickets. Send it as `Authorization: Bearer`.

The token signs in to the game too. So a browser gives the answer only to pages of the sites in `api.sites`; list there
what you run yourself:

```yaml
api:
  enabled: true
  sites: [https://dashboard.example.org]
```

| Address | What it gives |
|---|---|
| `/api/v1/me` | Name, account number, classes and levels, when the player joined and last logged in |
| `/api/v1/me/inventory` | The items held |
| `/api/v1/me/currencies` | Credits and cubits |
| `/api/v1/me/playtime` | Seconds played |
| `/api/v1/me/claims` | The Claims window |
| `/api/v1/me/collections` | Collections, recipes, badges and titles, or one collection with `kind`, such as `?kind=mount` |
| `/api/v1/me/stats` | The game's counters |
| `/api/v1/me/clubs` | Clubs and the rank in each |
| `/api/v1/me/privacy` | What others see. Post `public_profile=1` to show the profile and `off_boards=1` to stay off the leaderboards; what is left out is off |

Nothing in the API changes anything in the game.

## The launcher

These answer whether the API is on or off.

| Address | What it does |
|---|---|
| `GET /launcher.json` | The server's name, addresses and client, for `auth.public_url`, and `launcher` in `trvd.yaml` |
| `POST /launcher/register` | Makes an account from `login`, `password` and, where sign-up is by invite, `code`. `waits` in the answer is true when an admin has to let it in first. A refusal is JSON with `error`, a sentence, and `field`, what it is about |
| `POST /launcher/signin` | Takes `username` and `password`, and gives the game's `ticket`; with `keep=1` a `token` too |
| `POST /launcher/resume` | Takes a `token` and gives another ticket. A refusal that ends the token has `X-LibreTRV-Ended` |
| `POST /launcher/signout` | Forgets a `token` |

## Limits

An address may ask 60 times a minute, 20 of them searches for players, and a player's own data 120 times a minute. Past
a limit the answer is 429 with `Retry-After`. `/launcher/resume` and `/launcher/signout` take 30 a minute together, and
`/launcher/signin` 5 wrong passwords. Answers with a player's own data say how it stands: `RateLimit-Limit`,
`RateLimit-Remaining` and `RateLimit-Reset`.

An error is JSON with `error`, a word for programs, and `message`, a sentence. The launcher's addresses answer an error
with plain text, but for `/launcher/register`, which takes 10 sign-ups an hour. Pages of any site may call `/api/v1/` and `/launcher.json`, those of `api.sites` the sign-in too.
