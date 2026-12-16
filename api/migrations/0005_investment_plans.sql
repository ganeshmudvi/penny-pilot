-- A SIP, RD, FD or similar plan. Each one owns an investment account (created with it) that holds what has been put in,
-- and, for repeating plans, the recurring transfer that feeds it.
CREATE TABLE investment_plans (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id UUID NOT NULL UNIQUE REFERENCES accounts(id) ON DELETE CASCADE,
    rule_id UUID REFERENCES recurring_rules(id) ON DELETE SET NULL,
    kind TEXT NOT NULL CHECK (kind IN ('sip','rd','fd','other')),
    name TEXT NOT NULL,
    notes TEXT,
    maturity_on DATE,
    closed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX investment_plans_user_idx ON investment_plans(user_id);
