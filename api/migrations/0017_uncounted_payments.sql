-- A payment the app added for a past date may have left the bank before the balance the account started with, or be
-- missing from the bank's own statement. TRUE keeps such a payment out of the account's balance. FALSE is the user
-- saying that it counts. NULL, as for every other entry, counts too.
ALTER TABLE transactions ADD COLUMN uncounted BOOLEAN;
CREATE INDEX transactions_uncounted_idx ON transactions (user_id, account_id) WHERE uncounted;

-- The statement row that showed such a payment did happen, so that undoing the import can take that back.
ALTER TABLE import_rows ADD COLUMN confirmed BOOLEAN NOT NULL DEFAULT FALSE;
