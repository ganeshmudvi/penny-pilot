-- The entry a statement's skipped row matched. It shows that an entry is on that account's own statement, so taking a
-- transfer apart must not remove it.
ALTER TABLE import_rows ADD COLUMN matched_txn_id UUID REFERENCES transactions(id) ON DELETE SET NULL;
CREATE INDEX import_rows_matched_idx ON import_rows (matched_txn_id) WHERE matched_txn_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS import_rows_linked_idx ON import_rows (linked_txn_id) WHERE linked_txn_id IS NOT NULL;

UPDATE import_rows r SET matched_txn_id = (
    SELECT t.id FROM transactions t
    WHERE t.account_id = b.account_id AND t.deleted_at IS NULL AND t.transfer_pair_id IS NOT NULL
      AND t.amount_minor = abs(r.amount_minor) AND t.transfer_dir = CASE WHEN r.amount_minor > 0 THEN 'in' ELSE 'out' END
      AND t.occurred_on BETWEEN r.occurred_on - 3 AND r.occurred_on + 3
    ORDER BY abs(t.occurred_on - r.occurred_on), t.created_at LIMIT 1)
FROM import_batches b
WHERE b.id = r.batch_id AND b.status = 'committed' AND r.skip AND r.flag = 'duplicate';

-- The day a card bill was made. What was owed that day is known, whatever is imported, undone or imported again.
ALTER TABLE import_batches ADD COLUMN statement_on DATE;
-- The same, typed in by hand.
ALTER TABLE accounts ADD COLUMN matched_on DATE, ADD COLUMN matched_minor BIGINT;
