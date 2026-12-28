-- Browsers that have signed in to an account before. Wrong passwords from one of these are counted against that browser,
-- everyone else's against the account, so a stranger guessing at an account can't lock its owner out.
CREATE TABLE known_devices (
    -- Hash of a random value in a cookie. One browser can be known to several accounts.
    token_hash TEXT NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    failed_logins INT NOT NULL DEFAULT 0,
    locked_until TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, token_hash)
);
CREATE INDEX known_devices_token_idx ON known_devices(token_hash);
