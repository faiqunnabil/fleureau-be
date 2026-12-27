# Fleureau server

The small server behind [Fleureau](https://github.com/faiqunnabil/fleureau-fe), a drink-water reminder for Android. It connects two phones, so partners see each other's day, plant one garden together and can poke each other. The app works without it.

Rust, axum and SQLite in one container.

## What it stores

- Per phone: a nickname, the chosen animal, today's amount and target, the streak, the time of the last drink, and optionally the Firebase installation ID of the app, sent as `push_token`. There are no accounts. A phone is known by a random token, and only its SHA-256 hash is stored.
- Per couple: the plots of the shared garden.

It never receives drink history or the symptom diary, and rejects fields it does not know. When one of the two leaves, everything they shared is deleted. A phone that never paired is forgotten after a day.

## API

Every call except the first two needs `Authorization: Bearer <token>`.

| Call | Does |
|---|---|
| `GET /healthz` | 204 when the database answers |
| `POST /v1/devices` | Creates a phone and returns its `token` |
| `POST /v1/invites` | Returns a `code` that works once, for ten minutes |
| `POST /v1/couple` | Pairs with the phone that made `code` |
| `POST /v1/sync` | Sends this phone's day and changed plots, returns the partner's day and plots newer than `since` |
| `POST /v1/pokes` | Pokes the partner, or answers 429 with `wait_seconds` |
| `DELETE /v1/device` | Leaves the couple and deletes the shared data |

Sync rules: the last change that reaches the server wins, per plot. With `merge` set, plots that are taken stay as they are. When `couple` is not the current couple, sent plots are ignored and the whole garden is returned.

## Run

Only Docker is needed.

```sh
cp .env.example .env
mkdir -p secrets
docker compose up --build --wait
curl -i http://127.0.0.1:3001/healthz
```

The port is only open on the machine itself. [`deploy/nginx-fleureau.conf`](deploy/nginx-fleureau.conf) serves it under a subpath; TLS has to end at the proxy. If that proxy sits behind another one, fill in the two `real_ip` lines, otherwise all phones count as one caller.

The machine that runs it does not have to build it: `docker save fleureau-be | gzip | ssh host 'gunzip | docker load'`, then `docker compose up -d --no-build --wait`.

Settings are listed in [`.env.example`](.env.example). Back up the `data` volume if you want to keep pairings after losing the machine. Without a backup, the phones keep their own data and only need to pair again.

## Develop

```sh
git config core.hooksPath .githooks
docker compose -f compose.dev.yaml run --rm cargo test
docker compose -f compose.dev.yaml run --rm cargo clippy --all-targets -- -D warnings
docker compose -f compose.dev.yaml run --rm cargo fmt
```

Commits follow [Conventional Commits](https://www.conventionalcommits.org/).
