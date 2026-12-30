-- Where a notification leads.
ALTER TABLE notifications ADD COLUMN link TEXT;

-- How many days before it is due a bill is announced. 0 is never. Subscriptions have their own.
ALTER TABLE recurring_rules ADD COLUMN remind_days INT NOT NULL DEFAULT 3 CHECK (remind_days BETWEEN 0 AND 60);

-- The day of the month a card bill is due, and the balance below which the user wants to be told.
ALTER TABLE accounts ADD COLUMN due_day SMALLINT CHECK (due_day BETWEEN 1 AND 31), ADD COLUMN low_balance_minor BIGINT;

-- A loan owns an account (created with it) whose balance is what is still owed, below zero, and the repeating transfer
-- that pays it. The interest of each month is an expense on that account, so only interest is spending.
ALTER TABLE accounts DROP CONSTRAINT accounts_type_check;
ALTER TABLE accounts ADD CONSTRAINT accounts_type_check
    CHECK (type IN ('cash','bank','credit_card','wallet','savings','investment','loan'));
CREATE TABLE loans (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id UUID NOT NULL UNIQUE REFERENCES accounts(id) ON DELETE CASCADE,
    rule_id UUID REFERENCES recurring_rules(id) ON DELETE SET NULL,
    -- Yearly rate in thousandths of a percent: 8.65% is 8650.
    rate_milli INT NOT NULL CHECK (rate_milli BETWEEN 0 AND 100000),
    borrowed_minor BIGINT CHECK (borrowed_minor > 0),
    notes TEXT,
    closed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX loans_user_idx ON loans(user_id);
