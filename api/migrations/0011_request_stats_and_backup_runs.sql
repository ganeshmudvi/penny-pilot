-- How long requests took, added up by every copy of the API in five-minute slots. Counts per band of time rather than an
-- average, so the slowest few in a hundred (the 95th percentile) can be worked out for any period.
CREATE TABLE request_stats (
    slot TIMESTAMPTZ NOT NULL,
    -- Method and pattern, as in "GET /api/v1/goals/{id}". Never the address itself, which can name people's things.
    route TEXT NOT NULL,
    -- Answered within this many milliseconds, and not within the next band down.
    within_ms INT NOT NULL,
    requests BIGINT NOT NULL,
    -- Of those, how many failed on our side (5xx).
    errors BIGINT NOT NULL,
    PRIMARY KEY (slot, route, within_ms)
);

-- Written by the backup service after each run, so the app can say when the last good one was.
CREATE TABLE backup_runs (
    id BIGSERIAL PRIMARY KEY,
    started_at TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ok BOOLEAN NOT NULL,
    size_bytes BIGINT,
    -- Where it went wrong, or what was made.
    detail TEXT
);
CREATE INDEX backup_runs_finished_idx ON backup_runs(finished_at);
