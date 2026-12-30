-- A plan can use an investment account that was there before it. Deleting the plan then leaves the account and its entries.
ALTER TABLE investment_plans ADD COLUMN own_account BOOLEAN NOT NULL DEFAULT TRUE;
