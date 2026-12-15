-- Penny Pilot database schema.
-- Sections are in the order they were built; later sections extend earlier ones.

-- ============================================================
-- init
-- ============================================================

CREATE EXTENSION IF NOT EXISTS pgcrypto;

CREATE TABLE users (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    email TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    password_hash TEXT,
    is_admin BOOLEAN NOT NULL DEFAULT FALSE,
    email_verified BOOLEAN NOT NULL DEFAULT FALSE,
    base_currency TEXT NOT NULL DEFAULT 'USD',
    locale TEXT NOT NULL DEFAULT 'en-US',
    timezone TEXT NOT NULL DEFAULT 'UTC',
    date_format TEXT NOT NULL DEFAULT 'YYYY-MM-DD',
    first_day_of_week SMALLINT NOT NULL DEFAULT 1,
    failed_logins INT NOT NULL DEFAULT 0,
    locked_until TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    user_agent TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ
);
CREATE INDEX sessions_user_idx ON sessions(user_id);

CREATE TABLE auth_events (
    id BIGSERIAL PRIMARY KEY,
    user_id UUID REFERENCES users(id) ON DELETE SET NULL,
    email TEXT,
    event TEXT NOT NULL,
    ip TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE accounts (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('cash','bank','credit_card','wallet','savings')),
    currency TEXT NOT NULL DEFAULT 'USD',
    opening_balance_minor BIGINT NOT NULL DEFAULT 0,
    archived BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX accounts_user_idx ON accounts(user_id);

CREATE TABLE categories (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    parent_id UUID REFERENCES categories(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('income','expense')),
    icon TEXT,
    color TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX categories_user_idx ON categories(user_id);

CREATE TABLE transactions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES accounts(id),
    category_id UUID REFERENCES categories(id) ON DELETE SET NULL,
    kind TEXT NOT NULL CHECK (kind IN ('income','expense','transfer')),
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    currency TEXT NOT NULL,
    occurred_on DATE NOT NULL,
    payee TEXT,
    note TEXT,
    transfer_pair_id UUID,
    transfer_dir TEXT CHECK (transfer_dir IN ('out','in')),
    recurring_rule_id UUID,
    idempotency_key TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ
);
CREATE INDEX txn_user_date_idx ON transactions(user_id, occurred_on DESC);
CREATE INDEX txn_user_cat_date_idx ON transactions(user_id, category_id, occurred_on);
CREATE INDEX txn_account_idx ON transactions(account_id);
CREATE UNIQUE INDEX txn_idem_idx ON transactions(user_id, idempotency_key) WHERE idempotency_key IS NOT NULL;

CREATE TABLE tags (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    UNIQUE (user_id, name)
);

CREATE TABLE transaction_tags (
    transaction_id UUID NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
    tag_id UUID NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (transaction_id, tag_id)
);

CREATE TABLE transaction_history (
    id BIGSERIAL PRIMARY KEY,
    transaction_id UUID NOT NULL,
    user_id UUID NOT NULL,
    action TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    snapshot JSONB NOT NULL
);
CREATE INDEX txn_history_idx ON transaction_history(transaction_id);

CREATE TABLE budgets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    category_id UUID REFERENCES categories(id) ON DELETE CASCADE,
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    period TEXT NOT NULL DEFAULT 'monthly',
    UNIQUE NULLS NOT DISTINCT (user_id, category_id)
);

CREATE TABLE recurring_rules (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('income','expense','transfer')),
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    account_id UUID NOT NULL REFERENCES accounts(id),
    to_account_id UUID REFERENCES accounts(id),
    category_id UUID REFERENCES categories(id) ON DELETE SET NULL,
    payee TEXT,
    note TEXT,
    frequency TEXT NOT NULL CHECK (frequency IN ('daily','weekly','monthly','yearly')),
    interval_n INT NOT NULL DEFAULT 1 CHECK (interval_n > 0),
    day_of_month INT,
    last_day_of_month BOOLEAN NOT NULL DEFAULT FALSE,
    start_on DATE NOT NULL,
    end_on DATE,
    max_occurrences INT,
    occurrences_generated INT NOT NULL DEFAULT 0,
    next_run_on DATE NOT NULL,
    mode TEXT NOT NULL DEFAULT 'confirm' CHECK (mode IN ('auto_post','confirm')),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','paused','ended')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX rules_due_idx ON recurring_rules(status, next_run_on);

CREATE TABLE recurring_occurrences (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    rule_id UUID NOT NULL REFERENCES recurring_rules(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    due_on DATE NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','posted','skipped')),
    transaction_id UUID REFERENCES transactions(id) ON DELETE SET NULL,
    amount_override BIGINT,
    UNIQUE (rule_id, due_on)
);

CREATE TABLE subscriptions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rule_id UUID NOT NULL UNIQUE REFERENCES recurring_rules(id) ON DELETE CASCADE,
    service_name TEXT NOT NULL,
    billing_cycle TEXT NOT NULL,
    trial_ends_on DATE,
    cancel_url TEXT,
    notes TEXT,
    remind_days_before INT NOT NULL DEFAULT 3,
    cancelled_at TIMESTAMPTZ
);

CREATE TABLE notifications (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    message TEXT NOT NULL,
    dedupe_key TEXT NOT NULL,
    read_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (user_id, dedupe_key)
);

-- ============================================================
-- currencies
-- ============================================================

-- Fiat currencies known to the app and their minor-unit digits (JPY=0, USD=2, KWD=3).
CREATE TABLE currencies (
    code TEXT PRIMARY KEY CHECK (code ~ '^[A-Z]{3}$'),
    name TEXT NOT NULL,
    symbol TEXT,
    minor_digits SMALLINT NOT NULL CHECK (minor_digits BETWEEN 0 AND 4)
);

-- Latest USD -> quote rates (USD is the base; the USD row is 1). Replaced atomically on refresh.
CREATE TABLE exchange_rates (
    quote TEXT PRIMARY KEY REFERENCES currencies(code),
    rate NUMERIC(28, 12) NOT NULL CHECK (rate > 0),
    as_of DATE NOT NULL,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Converts an integer amount of minor units between currencies using the stored rates.
-- Pure NUMERIC arithmetic (no floats). Returns NULL when a rate or currency is unknown.
CREATE FUNCTION convert_minor(amount BIGINT, from_c TEXT, to_c TEXT) RETURNS BIGINT
LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN from_c = to_c THEN amount
        ELSE round(
            amount::numeric * (rt.rate / rf.rate)
            * power(10::numeric, (ct.minor_digits - cf.minor_digits)::numeric)
        )::bigint
    END
    FROM exchange_rates rf, exchange_rates rt, currencies cf, currencies ct
    WHERE rf.quote = from_c AND rt.quote = to_c AND cf.code = from_c AND ct.code = to_c
$$;

-- Relabels an amount from one currency to another WITHOUT applying an exchange rate:
-- the displayed number is preserved (only minor-unit digit differences are adjusted).
CREATE FUNCTION relabel_minor(amount BIGINT, from_c TEXT, to_c TEXT) RETURNS BIGINT
LANGUAGE sql STABLE AS $$
    SELECT round(amount::numeric * power(10::numeric, (ct.minor_digits - cf.minor_digits)::numeric))::bigint
    FROM currencies cf, currencies ct
    WHERE cf.code = from_c AND ct.code = to_c
$$;

-- Audit trail of base-currency changes.
CREATE TABLE currency_changes (
    id BIGSERIAL PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    from_currency TEXT NOT NULL,
    to_currency TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('keep', 'convert', 'relabel')),
    rate NUMERIC(28, 12),
    rate_as_of DATE,
    accounts_changed INT NOT NULL DEFAULT 0,
    transactions_changed INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Built-in common currencies so the app works before the first rate refresh (or offline).
-- The daily refresh replaces/extends this with every fiat currency Frankfurter supports.
INSERT INTO currencies (code, name, symbol, minor_digits) VALUES
    ('USD', 'US Dollar', '$', 2), ('EUR', 'Euro', '€', 2), ('GBP', 'British Pound', '£', 2),
    ('INR', 'Indian Rupee', '₹', 2), ('JPY', 'Japanese Yen', '¥', 0), ('CAD', 'Canadian Dollar', 'CA$', 2),
    ('AUD', 'Australian Dollar', 'A$', 2), ('CHF', 'Swiss Franc', 'CHF', 2), ('CNY', 'Chinese Yuan', 'CN¥', 2),
    ('SGD', 'Singapore Dollar', 'S$', 2), ('AED', 'UAE Dirham', 'د.إ', 2), ('KRW', 'South Korean Won', '₩', 0),
    ('BRL', 'Brazilian Real', 'R$', 2), ('MXN', 'Mexican Peso', 'MX$', 2), ('ZAR', 'South African Rand', 'R', 2);
INSERT INTO exchange_rates (quote, rate, as_of) VALUES ('USD', 1, CURRENT_DATE);

-- ============================================================
-- credit limit
-- ============================================================

-- Credit cards track a credit limit (minor units, in the account's currency). Other account types leave it NULL.
ALTER TABLE accounts ADD COLUMN credit_limit_minor BIGINT CHECK (credit_limit_minor IS NULL OR credit_limit_minor > 0);

-- ============================================================
-- identities
-- ============================================================

-- Federated login (OIDC / GitHub), forced password change for bootstrapped admins.
ALTER TABLE users ADD COLUMN must_change_password BOOLEAN NOT NULL DEFAULT FALSE;

-- External identities are matched on (issuer, subject), never on email alone.
CREATE TABLE auth_identities (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    email TEXT,
    email_verified BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_login_at TIMESTAMPTZ,
    UNIQUE (issuer, subject)
);
CREATE INDEX auth_identities_user_idx ON auth_identities(user_id);

-- In-flight authorization requests (PKCE verifier, nonce). Short-lived, single use.
CREATE TABLE oauth_states (
    state_hash TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    code_verifier TEXT NOT NULL,
    nonce TEXT NOT NULL,
    link_user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL
);

-- ============================================================
-- planning
-- ============================================================

-- Net worth: manually valued assets and liabilities (property, gold, FDs, loan outstanding, ...)
CREATE TABLE holdings (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    class TEXT NOT NULL CHECK (class IN ('property','vehicle','gold','fixed_deposit','retirement','investment','loan','other')),
    is_liability BOOLEAN NOT NULL DEFAULT FALSE,
    currency TEXT NOT NULL REFERENCES currencies(code),
    archived BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX holdings_user_idx ON holdings(user_id);

-- Value history: one row per (holding, date); the latest row on or before a date is its value then.
CREATE TABLE holding_values (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    holding_id UUID NOT NULL REFERENCES holdings(id) ON DELETE CASCADE,
    as_of DATE NOT NULL,
    value_minor BIGINT NOT NULL CHECK (value_minor >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (holding_id, as_of)
);

-- Savings goals. A goal linked to an account saves whatever that account holds; otherwise manual contributions.
CREATE TABLE goals (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    target_minor BIGINT NOT NULL CHECK (target_minor > 0),
    currency TEXT NOT NULL REFERENCES currencies(code),
    target_date DATE,
    account_id UUID REFERENCES accounts(id) ON DELETE SET NULL,
    archived BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX goals_user_idx ON goals(user_id);

CREATE TABLE goal_contributions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    goal_id UUID NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    amount_minor BIGINT NOT NULL CHECK (amount_minor <> 0),
    made_on DATE NOT NULL,
    note TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX goal_contrib_idx ON goal_contributions(goal_id, made_on);

-- ============================================================
-- imports
-- ============================================================

-- Statement import: rows are staged and reviewed before anything becomes a transaction.
ALTER TABLE transactions ADD COLUMN import_batch_id UUID, ADD COLUMN import_ref TEXT;
CREATE INDEX txn_import_batch_idx ON transactions(import_batch_id) WHERE import_batch_id IS NOT NULL;

CREATE TABLE import_batches (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES accounts(id),
    filename TEXT NOT NULL,
    file_hash TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'staged' CHECK (status IN ('staged','committed','undone')),
    row_count INT NOT NULL DEFAULT 0,
    added_count INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    committed_at TIMESTAMPTZ,
    undone_at TIMESTAMPTZ
);
CREATE INDEX import_batches_user_idx ON import_batches(user_id, created_at DESC);

CREATE TABLE import_rows (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    batch_id UUID NOT NULL REFERENCES import_batches(id) ON DELETE CASCADE,
    idx INT NOT NULL,
    occurred_on DATE NOT NULL,
    amount_minor BIGINT NOT NULL CHECK (amount_minor <> 0), -- signed: negative = money out
    description TEXT NOT NULL,
    payee TEXT NOT NULL,
    reference TEXT,
    category_id UUID REFERENCES categories(id) ON DELETE SET NULL,
    category_source TEXT, -- rule | history | keyword | manual
    flag TEXT NOT NULL DEFAULT 'new' CHECK (flag IN ('new','duplicate','possible_duplicate')),
    skip BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE INDEX import_rows_batch_idx ON import_rows(batch_id, idx);

-- Remembered column mapping per account, so the next statement needs no setup.
CREATE TABLE import_mappings (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    mapping JSONB NOT NULL,
    PRIMARY KEY (user_id, account_id)
);

-- "Always categorize payees containing X as Y", learned from corrections during review.
CREATE TABLE category_rules (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    pattern TEXT NOT NULL,
    category_id UUID NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    UNIQUE (user_id, pattern)
);

-- ============================================================
-- admin settings
-- ============================================================

CREATE TABLE app_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- ============================================================
-- password resets
-- ============================================================

CREATE TABLE password_resets (
    token_hash TEXT PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX password_resets_user ON password_resets (user_id, created_at);

-- ============================================================
-- email
-- ============================================================

ALTER TABLE users ADD COLUMN email_notifications BOOLEAN NOT NULL DEFAULT TRUE;
-- Anything already in the inbox before email existed is never emailed.
ALTER TABLE notifications ADD COLUMN emailed_at TIMESTAMPTZ;
UPDATE notifications SET emailed_at = now();
CREATE TABLE email_verifications (
    token_hash TEXT PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX email_verifications_user ON email_verifications (user_id, created_at);

-- ============================================================
-- two factor
-- ============================================================

ALTER TABLE users ADD COLUMN totp_secret TEXT;
ALTER TABLE users ADD COLUMN totp_enabled BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE users ADD COLUMN totp_last_step BIGINT NOT NULL DEFAULT 0;
CREATE TABLE recovery_codes (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash TEXT NOT NULL,
    used_at TIMESTAMPTZ,
    PRIMARY KEY (user_id, code_hash)
);

-- ============================================================
-- user disabled
-- ============================================================

ALTER TABLE users ADD COLUMN disabled_at TIMESTAMPTZ;

-- ============================================================
-- splits
-- ============================================================

CREATE TABLE transaction_splits (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    transaction_id UUID NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
    category_id UUID NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0)
);
CREATE INDEX transaction_splits_txn ON transaction_splits (transaction_id);

-- Spending by category: a split transaction contributes one row per split, anything else one row as before.
CREATE VIEW txn_cat AS
SELECT t.id, t.user_id, t.account_id, s.category_id, t.kind, s.amount_minor, t.currency, t.occurred_on,
       t.payee, t.note, t.transfer_pair_id, t.transfer_dir, t.recurring_rule_id, t.deleted_at
FROM transactions t JOIN transaction_splits s ON s.transaction_id = t.id
UNION ALL
SELECT t.id, t.user_id, t.account_id, t.category_id, t.kind, t.amount_minor, t.currency, t.occurred_on,
       t.payee, t.note, t.transfer_pair_id, t.transfer_dir, t.recurring_rule_id, t.deleted_at
FROM transactions t
WHERE NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id);

-- ============================================================
-- budget periods
-- ============================================================

ALTER TABLE budgets ADD COLUMN rollover BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE budgets ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT now();
ALTER TABLE budgets ADD CONSTRAINT budgets_period_check CHECK (period IN ('weekly','monthly','quarterly','yearly'));

-- ============================================================
-- recurring extras
-- ============================================================

-- REC-10: the amount is an estimate; the person is asked for the real figure each time.
ALTER TABLE recurring_rules ADD COLUMN variable BOOLEAN NOT NULL DEFAULT FALSE;

-- REC-14: every time a rule's charge differs from the previous one.
CREATE TABLE price_changes (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rule_id UUID NOT NULL REFERENCES recurring_rules(id) ON DELETE CASCADE,
    changed_on DATE NOT NULL,
    old_minor BIGINT NOT NULL,
    new_minor BIGINT NOT NULL,
    UNIQUE (rule_id, changed_on)
);

-- REC-15: suggestions the person said no to.
CREATE TABLE dismissed_suggestions (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    payee_key TEXT NOT NULL,
    PRIMARY KEY (user_id, payee_key)
);

-- ============================================================
-- summary
-- ============================================================

CREATE TABLE summary_sent (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    month TEXT NOT NULL,
    sent_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, month)
);

-- ============================================================
-- api tokens
-- ============================================================

-- Bearer tokens for mobile and API clients: short-lived access tokens, rotating refresh tokens.
-- Every refresh token belongs to a family (one signed-in device); reusing an old one revokes the family.
CREATE TABLE api_tokens (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    family_id UUID NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('access','refresh')),
    token_hash TEXT NOT NULL UNIQUE,
    device_name TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    last_used_at TIMESTAMPTZ
);
CREATE INDEX api_tokens_user ON api_tokens (user_id);
CREATE INDEX api_tokens_family ON api_tokens (family_id);

-- ============================================================
-- market
-- ============================================================

-- Optional live price lookup for listed holdings (mutual funds, crypto, stocks).
CREATE TABLE holding_tracking (
    holding_id UUID PRIMARY KEY REFERENCES holdings(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('mf','crypto','stock')),
    symbol TEXT NOT NULL,
    units NUMERIC(24,8) NOT NULL CHECK (units > 0),
    last_price TEXT,
    last_price_currency TEXT,
    last_checked TIMESTAMPTZ,
    last_error TEXT
);

-- ============================================================
-- 2fa disable links
-- ============================================================

-- One-time emailed links that switch two-factor off for someone who lost their authenticator.
CREATE TABLE two_factor_disables (
    token_hash TEXT PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX two_factor_disables_user ON two_factor_disables (user_id, created_at);

-- ============================================================
-- sinking envelopes
-- ============================================================

ALTER TABLE goals ADD COLUMN kind TEXT NOT NULL DEFAULT 'goal' CHECK (kind IN ('goal','sinking'));

-- Envelope budgeting: give income a job by moving it into envelopes; spending in the linked category draws it down.
CREATE TABLE envelopes (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    category_id UUID REFERENCES categories(id) ON DELETE SET NULL,
    archived BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX envelopes_user_idx ON envelopes(user_id);
CREATE TABLE envelope_moves (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    envelope_id UUID NOT NULL REFERENCES envelopes(id) ON DELETE CASCADE,
    amount_minor BIGINT NOT NULL CHECK (amount_minor <> 0),
    made_on DATE NOT NULL DEFAULT CURRENT_DATE,
    note TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX envelope_moves_idx ON envelope_moves(envelope_id, made_on);

-- ============================================================
-- analytics
-- ============================================================

-- INS-4/5: saved custom reports (optionally emailed on a schedule). INS-6: opt-in AI summaries.
CREATE TABLE saved_reports (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    spec JSONB NOT NULL,
    schedule TEXT NOT NULL DEFAULT 'none' CHECK (schedule IN ('none','weekly','monthly')),
    last_sent_on DATE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX saved_reports_user ON saved_reports(user_id);
ALTER TABLE users ADD COLUMN ai_enabled BOOLEAN NOT NULL DEFAULT FALSE;
CREATE TABLE ai_usage (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX ai_usage_user ON ai_usage(user_id, at);

-- ============================================================
-- receipts
-- ============================================================

-- TXN-8: receipt images and PDFs attached to a transaction (stored in the database so backups cover them).
CREATE TABLE receipts (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    transaction_id UUID NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes INT NOT NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX receipts_txn ON receipts(transaction_id);

-- ============================================================
-- receipt storage
-- ============================================================

-- Receipts can live in the database ('db') or an S3-compatible bucket ('s3'); each row says where its bytes are.
ALTER TABLE receipts ALTER COLUMN data DROP NOT NULL;
ALTER TABLE receipts ADD COLUMN storage TEXT NOT NULL DEFAULT 'db' CHECK (storage IN ('db','s3'));
ALTER TABLE receipts ADD COLUMN object_key TEXT;
ALTER TABLE receipts ADD CONSTRAINT receipts_where CHECK ((storage = 'db' AND data IS NOT NULL) OR (storage = 's3' AND object_key IS NOT NULL));

-- Rows vanish through cascades (deleted transaction or account); queue their objects so a sweeper can remove them from the bucket.
CREATE TABLE receipt_garbage (
    object_key TEXT PRIMARY KEY,
    queued_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE FUNCTION receipt_to_garbage() RETURNS trigger AS $$
BEGIN
    IF OLD.storage = 's3' THEN
        INSERT INTO receipt_garbage (object_key) VALUES (OLD.object_key) ON CONFLICT DO NOTHING;
    END IF;
    RETURN OLD;
END $$ LANGUAGE plpgsql;
CREATE TRIGGER receipts_garbage AFTER DELETE ON receipts FOR EACH ROW EXECUTE FUNCTION receipt_to_garbage();

-- ============================================================
-- hardening
-- ============================================================

-- Deleting a category must never silently drop split money: the API now refuses while splits reference it, and the
-- foreign key stops cascading (NO ACTION is still checked at statement end, so deleting a whole user keeps working).
ALTER TABLE transaction_splits DROP CONSTRAINT IF EXISTS transaction_splits_category_id_fkey;
ALTER TABLE transaction_splits
    ADD CONSTRAINT transaction_splits_category_id_fkey FOREIGN KEY (category_id) REFERENCES categories(id);

-- Bounded retries for the monthly summary email.
CREATE TABLE IF NOT EXISTS summary_failures (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    month TEXT NOT NULL,
    attempts INT NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, month)
);

-- Indexes for the lookups the background workers and reports do all the time.
CREATE INDEX IF NOT EXISTS transactions_recurring_rule_idx ON transactions (recurring_rule_id) WHERE recurring_rule_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS recurring_occurrences_user_status_idx ON recurring_occurrences (user_id, status);
CREATE INDEX IF NOT EXISTS notifications_unemailed_idx ON notifications (emailed_at) WHERE emailed_at IS NULL;
CREATE INDEX IF NOT EXISTS transaction_tags_tag_idx ON transaction_tags (tag_id);
CREATE INDEX IF NOT EXISTS transaction_splits_category_idx ON transaction_splits (category_id);
CREATE INDEX IF NOT EXISTS recurring_rules_user_idx ON recurring_rules (user_id);
CREATE INDEX IF NOT EXISTS subscriptions_user_idx ON subscriptions (user_id);

-- ============================================================
-- splits fk deferred
-- ============================================================

-- Deleting a whole user cascades through categories and transactions in one statement; the split-category check has to
-- wait until every cascade has run, or it trips over rows that are about to disappear anyway.
ALTER TABLE transaction_splits DROP CONSTRAINT IF EXISTS transaction_splits_category_id_fkey;
ALTER TABLE transaction_splits
    ADD CONSTRAINT transaction_splits_category_id_fkey FOREIGN KEY (category_id) REFERENCES categories(id)
    DEFERRABLE INITIALLY DEFERRED;
