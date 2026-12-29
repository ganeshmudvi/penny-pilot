-- What a statement says the account held before its first row and after its last one, and what the import did to the
-- account's opening balance, so that undoing the import can put it back.
ALTER TABLE import_batches
    ADD COLUMN statement_opening_minor BIGINT,
    ADD COLUMN statement_closing_minor BIGINT,
    ADD COLUMN opening_choice TEXT CHECK (opening_choice IN ('statement', 'keep')),
    ADD COLUMN opening_before_minor BIGINT,
    ADD COLUMN opening_after_minor BIGINT;
