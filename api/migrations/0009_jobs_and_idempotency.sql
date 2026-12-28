-- Work done outside a request, shared by every copy of the API. Each job is taken by one copy at a time, tried again
-- after a failure, and picked up by another copy if the one doing it stops.
CREATE TABLE jobs (
    id BIGSERIAL PRIMARY KEY,
    kind TEXT NOT NULL,
    -- Whom it is for, if anyone. Never secrets: an email's link is made when it is sent.
    user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    payload JSONB NOT NULL DEFAULT '{}',
    -- While a job with this key is waiting or running, another isn't added.
    dedupe_key TEXT,
    run_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    attempts INT NOT NULL DEFAULT 0,
    -- The copy working on it, and until when it may.
    locked_by UUID,
    locked_until TIMESTAMPTZ,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ,
    failed BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE UNIQUE INDEX jobs_dedupe_idx ON jobs(dedupe_key) WHERE finished_at IS NULL;
CREATE INDEX jobs_waiting_idx ON jobs(run_at) WHERE finished_at IS NULL;
CREATE INDEX jobs_user_idx ON jobs(user_id, kind, created_at);

-- Answers to changes sent with an Idempotency-Key, so that sending one again repeats the answer and not the change.
CREATE TABLE idempotency_keys (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    -- Hash of the method, address and body. The same key with anything else is a mistake.
    fingerprint TEXT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- NULL until it is done.
    status SMALLINT,
    body BYTEA,
    PRIMARY KEY (user_id, key)
);
CREATE INDEX idempotency_keys_age_idx ON idempotency_keys(started_at);
