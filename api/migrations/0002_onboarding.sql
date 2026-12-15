-- First-run setup: a person picks their base currency and formats once, after their first sign-in.
-- NULL means setup hasn't been completed. People who already had an account count as set up.
ALTER TABLE users ADD COLUMN onboarded_at TIMESTAMPTZ;
UPDATE users SET onboarded_at = now();
