# Fleureau server

> The small server that connects two phones running [Fleureau](https://github.com/faiqunnabil/fleureau-fe), a drink-water reminder for Android.

[![CI](https://github.com/faiqunnabil/fleureau-be/actions/workflows/ci.yml/badge.svg)](https://github.com/faiqunnabil/fleureau-be/actions/workflows/ci.yml)
![Rust 1.100](https://img.shields.io/badge/Rust-1.100-000000?logo=rust&logoColor=white)
![SQLite](https://img.shields.io/badge/SQLite-003B57?logo=sqlite&logoColor=white)
![Docker](https://img.shields.io/badge/Docker-2496ED?logo=docker&logoColor=white)

**Fleureau** joins the French *fleur* (flower) and *eau* (water): the water you drink makes a garden grow. Say it "fluh-ROH", /flœ.ʁo/.

With this server, partners see each other's day, plant one garden together and can poke each other. The app works without it.

## Features

- **Pairing without accounts:** a six-character code that works once, for ten minutes.
- **One shared garden and each person's day**, synced so that both phones keep working offline.
- **Pokes**, at most one per person every 30 minutes, delivered within seconds if Firebase is set up.
- **Little to look after:** one container with an SQLite file, limited to 128 MB of memory.

## Quick start

Requires Docker with Compose v2.

```sh
cp .env.example .env
mkdir -p secrets
docker compose up --build --wait
curl -i http://127.0.0.1:3001/healthz   # 204 when it works
```

## Configuration

Set these in `.env`.

| Variable | Default | Purpose |
|---|---|---|
| `FLEUREAU_PORT` | `3001` | Port on `127.0.0.1` that the reverse proxy forwards to |
| `FCM_SERVICE_ACCOUNT_FILE` | empty | Firebase service account, placed in `./secrets`, for example `/secrets/firebase.json`. Without it, phones only find a poke when they sync by themselves |
| `RUST_LOG` | see [`.env.example`](.env.example) | Log filter. Logs are JSON lines |

The service account has to be readable by user 65532, which runs the server in the container. Never commit it.

## Deployment

The port is only open on the machine itself, so put a reverse proxy in front of it. TLS has to end at the proxy.

1. For nginx, copy [`deploy/nginx-fleureau.conf`](deploy/nginx-fleureau.conf) to `/etc/nginx/snippets/fleureau.conf`, include it in the site's `server` block, then run `sudo nginx -t && sudo systemctl reload nginx`. It serves the API under `/fleureau/`.
2. If that proxy sits behind another one, fill in the two `real_ip` lines. Otherwise all phones count as one caller.
3. Set the public address as `url` in the app's `server.properties` and build the app.

The machine that runs the server does not have to build it: `docker save fleureau-be | gzip | ssh host 'gunzip | docker load'`, then `docker compose up -d --no-build --wait`.

Back up the `data` volume if you want to keep pairings after losing the machine. Without a backup, the phones keep their own data and only need to pair again.

## Privacy and security

**Stored per phone:** a nickname, the chosen animal, today's amount and target, the streak, the time of the last drink, and optionally the Firebase installation ID of the app, sent as `push_token`. **Stored per couple:** the plots of the shared garden.

- Drink history and the symptom diary are never received, and requests with unknown fields are rejected.
- A phone is known by a random token. Only its SHA-256 hash is stored.
- When one of the two leaves, everything they shared is deleted. A phone that never paired is forgotten after a day.
- At most 1,000 phones can be registered, 50 a day from one network, and each can sync 60 times a minute.
- Pairing attempts are limited to 10 a minute per phone. The limits per address are looser, because mobile carriers put many phones behind one address.
- The container runs without root, without capabilities, and on a read-only file system.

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

### Sync rules

The last change that reaches the server wins, per plot. With `merge` set, plots that are taken stay as they are. When `couple` is not the current couple, sent plots are ignored and the whole garden is returned.

## Development

Rust does not have to be installed, everything runs in Docker.

```sh
git config core.hooksPath .githooks   # format check before each commit
docker compose -f compose.dev.yaml run --rm cargo test
docker compose -f compose.dev.yaml run --rm cargo clippy --all-targets -- -D warnings
docker compose -f compose.dev.yaml run --rm cargo fmt
```

CI also builds and starts the image, and checks dependencies for known vulnerabilities and licences. Commits follow [Conventional Commits](https://www.conventionalcommits.org/).

### Project structure

```text
src/api.rs     routes, validation, attempt limits
src/store.rs   SQLite schema and queries
src/push.rs    wakes a phone through Firebase
src/main.rs    configuration, logging, health check
tests/api.rs   tests against the whole API
deploy/        nginx snippet
```

### Why these choices

- **Rust and axum:** one small program with a low memory footprint, so it fits beside other services.
- **SQLite:** a couple writes a few rows a day. A database server would be more to run and back up without a benefit at this size.
- **Last change wins, per plot:** two people rarely touch the same plot at once, so anything smarter would cost more than it solves.

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## License

[MIT](LICENSE). The name "Fleureau" is not covered: please give a changed version that you publish another name.
