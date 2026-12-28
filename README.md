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
- Recurring income, bills and subscriptions that post themselves or ask first, with price-change tracking and trial reminders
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
| `web` | The Next.js app, published on port 3000. Forwards `/api/v1` to the API at `API_URL` (a runtime setting) |
| `api` | The Rust API. Runs database migrations on start |
| `db` | PostgreSQL 16 |
| `rustfs` | S3-compatible storage for receipt files |
| `redis` | Cache for the heavier pages, and the shared rate limits for sign-ins and heavy jobs. Kept in memory only, so there is nothing to back up |

Only `web` is reachable from outside. `db`, `rustfs`, `redis` and `api` share an internal network with no outside access, and `api` and `web` share a second one. To put it on the internet, terminate HTTPS in front of `web` and set `COOKIE_SECURE=true`, `ALLOW_PRIVATE_ORIGINS=false` and `WEB_ORIGIN=https://your.domain` in `.env`.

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

### Repository layout

| Path | Contents |
|------|----------|
| `api/` | Rust API, SQL migrations (`api/migrations`), OpenAPI description (`api/openapi.yaml`) |
| `web/` | Next.js PWA |
| `docs/` | Setup guides (sign-in providers) |
| `docker-compose.yml` | The full stack |
| `docker-compose.dev.yml` | Dev override that publishes the database and storage on localhost |

## Configuration

Two files, two audiences:

- **Root `.env`**: read by Docker Compose. Holds the three passwords, plus optional `WEB_ORIGIN`, `COOKIE_SECURE`, `ALLOW_PRIVATE_ORIGINS`, `TRUST_PROXY`, `RECEIPTS_STORAGE` and `S3_BUCKET` overrides.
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
| `FX_API_URL` | Override the exchange-rate source (default [Frankfurter](https://frankfurter.dev)) |

Quote values that contain spaces, for example `SMTP_FROM="Penny Pilot <noreply@example.com>"`.

## Importing statements

Open **Import**, choose the account, then drop in the file. Penny Pilot detects the layout and suggests a column mapping that it remembers for next time. For a password-protected PDF, enter the password in the field on that page or when asked; it is used once and never stored. Set the account's opening balance before importing so balances line up with your statement. Review the rows, fix categories, then commit. **Undo** removes the whole batch.

## Currencies

Exchange rates are stored in Postgres, refreshed daily, and kept if a refresh fails. Conversion is exact decimal math in SQL and respects each currency's minor units (JPY 0, USD 2, KWD 3). Changing your base currency offers *Convert* (apply today's rate to everything), *Relabel* (same numbers, new currency) or *Keep* (leave accounts as they are). History is converted at today's rate, not each transaction's own date.

## Backups and upgrades

- Data lives in two Docker volumes: `pgdata` (everything except receipt files) and `rustfsdata` (receipt files). `docker compose down -v` deletes both.
- Back up Postgres: `docker compose exec -T db pg_dump -U fin -Fc fintracker > penny-pilot-$(date +%F).dump`. Restore into an empty database with `pg_restore -U fin -d fintracker --clean --if-exists`.
- Back up receipts by copying the `rustfsdata` volume while the stack is stopped, or mirror the bucket with any S3 tool.
- Migrations are forward-only and run when the API starts, so take a dump before upgrading.
- Changing `POSTGRES_PASSWORD` after the first start does not change the password inside the existing volume; change it in Postgres too.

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
