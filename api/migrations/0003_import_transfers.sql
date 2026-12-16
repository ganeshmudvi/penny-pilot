-- An imported row can be marked as a transfer to another of the user's accounts (e.g. a card payment).
ALTER TABLE import_rows
    ADD COLUMN transfer_account_id UUID REFERENCES accounts(id) ON DELETE SET NULL,
    -- Set at commit when the other account already had the matching entry: that entry became this transfer's
    -- other half instead of a duplicate being added. Undo turns it back (with its old category).
    ADD COLUMN linked_txn_id UUID REFERENCES transactions(id) ON DELETE SET NULL,
    ADD COLUMN linked_prev_category_id UUID REFERENCES categories(id) ON DELETE SET NULL;
