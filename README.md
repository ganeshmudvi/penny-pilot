# Penny Pilot

A self-hosted personal finance tracker. Keep your accounts, transactions, budgets, goals and bills in one place that you run yourself, on a phone-friendly web app you can install to your home screen.

Rust (Axum + SQLx) API · PostgreSQL · Next.js PWA · RustFS (S3-compatible) for receipts · Redis (cache) · Docker Compose

## Features

**Everyday tracking**
- Accounts with balances worked out from their transactions; transfers between accounts; split a transaction across categories
- Quick-add, search and filters, tags, categories (a sensible set is created for you), edit history, receipt attachments (photo or PDF; photos are stored as WebP)
- A short first-run setup picks your base currency, number and date format, timezone and week start (prefilled from your device), then offers to add your first account
- Multiple currencies with daily exchange rates; each account keeps its own currency and totals are shown in your base currency

**Planning**
- Budgets by week, month, quarter or year, with optional rollover and alerts at 80% and 100%
- Envelope budgeting, savings goals and sinking funds
- Recurring income, bills and subscriptions that post themselves or ask first, with price-change tracking and trial reminders. Make one from any transaction, or let the app look through all of them for ones you don't track yet
- Loans with the interest in each EMI, the end date and the effect of extra payments
- Messages before bills, EMIs, card bills and maturities, and when a balance is low
- Cash-flow forecast with low-balance warnings, a safe-to-spend figure, and what-if scenarios

**Insights**
- Dashboard, month-in-review, month-over-month and year-over-year comparisons, unusual-spending flags
- Custom reports with CSV, Excel and PDF export, and scheduled report emails
- Net worth from accounts plus assets and loans, with optional price lookup for mutual funds, crypto and stocks
- Optional AI summaries through any OpenAI-compatible endpoint (a local model works). Off until you configure it and each person opts in; only monthly totals are sent

**Getting your data in**
- Import statements from your bank or card issuer as CSV, Excel (`.xls`/`.xlsx`), fixed-width text or PDF, including password-protected PDFs. You review every row, duplicates are caught, and a whole import can be undone. Scanned (image-only) PDFs are not supported

**Accounts and security**
- Email and password (Argon2id) with lockout, authenticator-app two-factor with recovery codes, sign-in with Google, GitHub, Microsoft or any OpenID Connect server
- Mobile and API access tokens, per-device sign-out, an admin area, full data export and self-service account deletion
- Email for password resets, reminders and summaries (optional, needs SMTP)

## Quick start (Docker)

You need Docker with Compose. From the repository root:

```bash
cp .env.example .env
```

Open `.env` and set `POSTGRES_PASSWORD`, `S3_ACCESS_KEY` and `S3_SECRET_KEY` to long random values (`openssl rand -base64 24` works well). Then:

```bash
docker compose up -d --build
```

The first build compiles the API from scratch and takes around 10-15 minutes; later builds reuse cached layers. When it finishes, open http://localhost:3000 and create an account. The first person to sign up becomes the administrator.

Optional settings (sign-in providers, email, a default admin, AI, market prices) live in `api/.env`. Copy the template and fill in what you need; the API container reads it when the file exists:

```bash
cp api/.env.example api/.env
```

### What runs

| Service | Role |
|---------|------|
| `lb` | HAProxy, published on port 3000. Shares visitors out between the copies of `web`, and `web`'s requests between the copies of `api` |
| `web` | The Next.js app, two copies. Forwards `/api/v1` to the API at `API_URL` (a runtime setting) |
| `api` | The Rust API, two copies. Runs database migrations on start, and the background jobs |
| `db` | PostgreSQL 16 |
| `rustfs` | S3-compatible storage for receipt files |
| `redis` | Cache for the heavier pages, and the shared rate limits for sign-ins and heavy jobs. Kept in memory only, so there is nothing to back up |
| `backup` | A checked backup of the database and receipts every day, in `./backups` |

Only `lb` is reachable from outside. `db`, `rustfs`, `redis`, `api` and `backup` share an internal network with no outside access, and `lb`, `web`, `api` and `backup` share a second one. To put it on the internet, terminate HTTPS in front of `lb` and set `COOKIE_SECURE=true`, `ALLOW_PRIVATE_ORIGINS=false` and `WEB_ORIGIN=https://your.domain` in `.env`.

## Development

Run the database and storage in Docker, and the API and web app on your machine:

```bash
cp .env.example .env && cp api/.env.example api/.env   # first time only
docker compose -f docker-compose.yml -f docker-compose.dev.yml up -d db rustfs redis
cd api && cargo run                                    # API on :8080
cd web && npm install && npm run dev                   # web on :3000
```

The dev override publishes Postgres on `127.0.0.1:5433` and RustFS on `127.0.0.1:9000`. Requires Rust (stable) and Node 22 or newer.

Checks, also run by CI:

```bash
cd api && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cd web && npm run lint && npx tsc --noEmit && npm run build
```

`cargo test` includes integration tests (`api/src/apitests.rs`) that send requests to the whole API with a real Postgres. Each makes an empty database for itself on the server in `TEST_DATABASE_URL`, or else `DATABASE_URL`, and drops it afterwards; your own database isn't touched. `ops/test-stack.sh` tries the published setup from end to end in about three minutes: install, upgrade, two broken versions that must be rolled back, and a restore. CI runs both.

### Repository layout

| Path | Contents |
|------|----------|
| `api/` | Rust API, SQL migrations (`api/migrations`), OpenAPI description (`api/openapi.yaml`) |
| `web/` | Next.js PWA |
| `docs/` | [Application guide](docs/app-guide.md) (how it works and where the code is) and sign-in provider setup |
| `AGENTS.md` | Rules for coding agents; `CLAUDE.md` and `.cursor/rules` point to it |
| `docker-compose.yml` | The full stack |
| `haproxy.cfg` | The load balancer's settings |
| `ops/` | Backups, deploys, the stack test and the monitoring dashboard |
| `docker-compose.dev.yml` | Dev override that publishes the database and storage on localhost |

## Configuration

Two files, two audiences:

- **Root `.env`**: read by Docker Compose. Holds the three passwords, plus optional `WEB_ORIGIN`, `COOKIE_SECURE`, `ALLOW_PRIVATE_ORIGINS`, `TRUST_PROXY`, `RECEIPTS_STORAGE` and `S3_BUCKET` overrides, `API_REPLICAS` and `WEB_REPLICAS`, and the backup, log and monitoring settings below.
- **`api/.env`**: read by the API. Every variable is documented in `api/.env.example`.

| Setting | What it does |
|---------|--------------|
| `WEB_ORIGIN`, `PUBLIC_URL`, `EXTRA_ORIGINS` | Where people reach the app; used for CSRF checks and sign-in redirect URLs |
| `GOOGLE_*`, `GITHUB_*`, `MICROSOFT_*`, `OIDC_*`, `AUTH_PROVIDERS` | Turn on sign-in providers; blank means off. See [docs/oauth-setup.md](docs/oauth-setup.md) |
| `SMTP_*` | Email for resets, verification, reminders and reports; blank keeps email off |
| `ADMIN_EMAIL`, `ADMIN_PASSWORD` | A default administrator, created or promoted on every start. Blank turns it off. Their timezone comes from the server's `TZ` variable |
| `ADMIN_CURRENCY`, `ADMIN_LOCALE` | Optional, set both (for example `INR` and `en-IN`) to start that administrator fully set up. Blank means they choose on the first-run screen |
| `MARKET_STOCK_API_KEY` | Alpha Vantage key for stock prices. Mutual funds and crypto need no key |
| `AI_BASE_URL`, `AI_API_KEY`, `AI_MODEL` | OpenAI-compatible endpoint for opt-in AI summaries |
| `RECEIPTS_STORAGE`, `S3_*`, `RECEIPT_QUOTA_MB` | `s3` (default in Docker) stores receipts in RustFS or any S3-compatible bucket; `db` keeps them in Postgres. Each receipt remembers where it was saved, so you can switch at any time |
| `REDIS_URL` | Address of a Redis 7+ server, e.g. `redis://redis:6379`. Used as a cache and to share the sign-in and heavy-job rate limits between copies of the API, so set it if you run more than one. Blank turns it off; if Redis goes down, the app keeps working from the database and each copy applies those limits on its own |
| `TRUST_PROXY` | Set `true` when the API sits behind a proxy that sets `X-Forwarded-For` (Docker Compose does). Otherwise every visitor looks like the proxy and shares one rate limit |
| `DB_MAX_CONNECTIONS` | Database connections each copy of the API may hold, 10 unless set |
| `APP_ROLE` | What a copy of the API does: `all` (default), `api` (requests only) or `worker` (background jobs only) |
| `LOG_FORMAT` | `json` (default in Docker) or `text` |
| `P95_ALERT_MS` | Administrators are told when 1 request in 20 takes longer than this, 1000 unless set |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Where to send traces and metrics, e.g. `http://collector:4318`. Blank sends nothing. Set it on both `api` and `web` |
| `BACKUP_HOUR`, `BACKUP_KEEP_DAYS`, `BACKUP_DIR`, `BACKUP_REMOTE` | See [Backups](#backups) |
| `FX_API_URL` | Override the exchange-rate source (default [Frankfurter](https://frankfurter.dev)) |

Quote values that contain spaces, for example `SMTP_FROM="Penny Pilot <noreply@example.com>"`.

## Scaling

Copies of `web` and `api` keep nothing to themselves: sessions, jobs and records are in Postgres, rate limits and cached pages in Redis, receipts in object storage. So you can run as many as you like:

```bash
docker compose up -d --scale api=4 --scale web=3
```

- **Load balancing.** `lb` finds new copies by itself, sends each request to the least busy one, and checks every copy every two seconds. A copy that is asked to stop says so first, then finishes what it has in hand.
- **Background jobs.** Emails, recurring entries, exchange rates and clean-ups are rows in the `jobs` table. Each is done by one copy, tried up to five times over about 40 minutes, and picked up by another copy within five minutes if the first one dies. Administrators see late and failed ones under Admin, Overview. With many copies, run some with `APP_ROLE=api` and at least one with `APP_ROLE=worker`. Reading a statement stays part of the request, so the file and its password are never written down; each copy reads two at a time.
- **Circuit breakers.** After five failures in a row, the mail server, receipt storage, AI service, price and exchange rate services and each sign-in provider are left alone for 30 seconds (Redis for five), and people get an answer at once instead of waiting. Emails wait without using up their attempts.
- **Idempotency keys.** The web app sends an `Idempotency-Key` with every change and repeats the request when the connection drops. The API makes the change once and repeats the answer. API clients can do the same; see `api/openapi.yaml`.
- **Limits.** Each copy of `api` holds up to `DB_MAX_CONNECTIONS` (10) database connections and Postgres allows 100 in all, so past about nine copies raise Postgres's `max_connections` or lower the setting. Postgres, Redis, RustFS and `lb` still run as one copy each; for more, use managed or clustered versions.

## Importing statements

Open **Import**, choose the account, then drop in the file. Penny Pilot detects the layout and suggests a column mapping that it remembers for next time. For a password-protected PDF, enter the password in the field on that page or when asked; it is used once and never stored. For bank accounts, the opening balance is read from the statement when it prints one; you are asked only when it disagrees with the balance you already have. For credit cards, the latest bill's amount due sets what the card owes on that day, in whatever order you import your bills. Review the rows, fix categories, then commit. **Undo** removes the whole batch.

## Currencies

Exchange rates are stored in Postgres, refreshed daily, and kept if a refresh fails. Conversion is exact decimal math in SQL and respects each currency's minor units (JPY 0, USD 2, KWD 3). Changing your base currency offers *Convert* (apply today's rate to everything), *Relabel* (same numbers, new currency) or *Keep* (leave accounts as they are). History is converted at today's rate, not each transaction's own date.

## Backups

The `backup` service makes a backup every day at `BACKUP_HOUR` (UTC, 2 unless set), and the first one as soon as it starts. Each is restored into a scratch database and compared, table by table, before it is kept, so a backup in the folder is one that works. **Admin, Overview** shows the last one, and administrators are told, in the app and by email, when there hasn't been a good one for 26 hours.

They are in `./backups` (`BACKUP_DIR`), outside Docker's volumes: `db/` has one file per day, `receipts/` the receipt files. They are kept for `BACKUP_KEEP_DAYS` (14), and never fewer than the last three. They hold everything people have entered, unencrypted, and what someone deletes stays in them until they expire.

```bash
docker compose exec backup backup now     # one right away
docker compose exec backup backup list    # what there is
```

**Keep a copy somewhere else.** Backups on the same machine are lost with it. Set `BACKUP_REMOTE` to any place [rclone](https://rclone.org/overview/) knows and every backup is copied there too. With the repository's `docker-compose.yml` these go in a file called `.env.backup`:

```bash
BACKUP_REMOTE=offsite:my-bucket/penny-pilot
RCLONE_CONFIG_OFFSITE_TYPE=s3
RCLONE_CONFIG_OFFSITE_PROVIDER=Other
RCLONE_CONFIG_OFFSITE_ENDPOINT=https://s3.example.com
RCLONE_CONFIG_OFFSITE_ACCESS_KEY_ID=
RCLONE_CONFIG_OFFSITE_SECRET_ACCESS_KEY=
```

**Restoring** puts the database and receipts back as they were. What was entered since is no longer in the app; the database it replaces is kept under another name, which the command tells you.

```bash
docker compose stop web api
docker compose run --rm --no-deps backup restore 20261228T020000Z.dump
docker compose restart redis
docker compose up -d
```

On a new machine, copy the `backups` folder there, start the stack once, and do the same.

## Upgrades

With the published images, in the folder that has `docker-compose.yml`:

```bash
ops/deploy.sh 0.1.0-alpha.6
```

It fetches the version, makes a backup, starts it, and watches it for a minute. If it doesn't start, stops answering, keeps restarting or fails more than five requests, the version before is put back and the command fails. Expect some seconds without service while containers are replaced. The version in use is `PENNY_PILOT_VERSION` in `.env`; to go back later, deploy the older version the same way.

Going back works because the database only gains things in an upgrade, and the version before ignores what it doesn't know. A test holds new migrations to that. Versions up to 0.1.0-alpha.5 are the exception: they refuse to start on a newer database, so going back to one also needs the backup made before the upgrade. The command then prints the steps.

- `docker compose down -v` deletes the data: `pgdata` (everything except receipt files) and `rustfsdata` (receipt files).
- Changing `POSTGRES_PASSWORD` after the first start does not change the password inside the existing volume; change it in Postgres too.

## Logs and monitoring

- **Logs.** The API writes one JSON line per event to standard output, and one for every request: route, status, time taken, person's id and request id. Requests over two seconds are warnings, server errors are errors. The browser gets the same id in `X-Request-Id`, so a report from someone can be found in the logs. Routes appear as patterns and people as ids; amounts, names, searches and email addresses are left out.
- **Response times.** **Admin, Overview** shows the 95th percentile over all copies for the last day and week, and the slowest routes. Administrators are told when it stays over `P95_ALERT_MS` for 15 minutes, or 5% of requests fail.
- **Traces and metrics.** With `OTEL_EXPORTER_OTLP_ENDPOINT` set, both go to any OpenTelemetry collector over HTTP. A trace follows a request from the web server through the API to its database queries and calls to other services. To look around locally, a Grafana with a ready-made dashboard comes with the repository, on http://localhost:3001 (admin / admin):

  ```bash
  OTEL_EXPORTER_OTLP_ENDPOINT=http://monitoring:4318 docker compose --profile monitoring up -d
  ```

- **Time limits.** Every wait ends: requests after 60 seconds (180 for statements and receipts), database queries after 45, waiting for a lock after 10, calls to other services after 20. The web server and the browser wait slightly longer than the API, so people see its message rather than a broken connection.

## Security notes

- Every query is scoped to the signed-in user. Sessions are HttpOnly cookies, state-changing requests with a foreign `Origin` are rejected, and requests are rate limited.
- Rate limits are token buckets that fill steadily: 600 requests at once and 600 a minute after that, and 40 heavy jobs (imports, exports, receipts, AI) at once and 40 a minute after that. Signed-in people are counted by account and everyone else by address, so people sharing an office network or VPN don't use up each other's limit.
- Sign-in attempts are counted by address: 20 at once, then 10 a minute. Successful sign-ins don't count. A refused request gets a `429` whose `Retry-After` says how many seconds to wait.
- Five wrong passwords or codes pause sign-in to an account for 15 minutes. Browsers that have signed in to it before are remembered by a cookie for a year and have their own count, so a stranger guessing at the account can't lock its owner out. On a new device, the owner can reset the password by email instead of waiting.
- Money is stored as integer minor units; no floats touch stored amounts.
- The web app sends HSTS and a report-only Content-Security-Policy. Switch the policy to enforcing once you have checked your pages for violations.
- Keep `.env` files and your own statements out of version control (the repository's `.gitignore` already does).

## API

The API is described in `api/openapi.yaml` and served at `/api/v1/openapi.yaml`. The file is hand-maintained; a unit test fails if a route is added without being documented. Mobile and script access uses bearer tokens from `POST /api/v1/auth/token`.

## Not included

- Bank sync (import statements instead)
- OCR for scanned statements and receipts
- Per-date historical exchange rates
- Postgres row-level security (queries are scoped by user in the API instead)
