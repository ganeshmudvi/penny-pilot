-- Deleting an account promises to remove everything in it, but each transaction's earlier versions (amounts, payees,
-- notes) had no link to their owner and stayed behind. Clear what earlier deletions left, then add the link.
DELETE FROM transaction_history h WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = h.user_id);
CREATE INDEX txn_history_user_idx ON transaction_history(user_id);
ALTER TABLE transaction_history
    ADD FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;
