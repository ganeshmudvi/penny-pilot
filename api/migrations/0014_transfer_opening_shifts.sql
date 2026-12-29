-- Transfers read from one account's statement also land on the other account. When they are older than what that account
-- has recorded, its opening balance moves back past them. Kept so that undoing the import can put it back.
CREATE TABLE import_opening_shifts (
    batch_id UUID NOT NULL REFERENCES import_batches(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    shift_minor BIGINT NOT NULL,
    PRIMARY KEY (batch_id, account_id)
);
CREATE INDEX import_opening_shifts_account ON import_opening_shifts (account_id);
