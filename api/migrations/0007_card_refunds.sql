-- A credit card never earns income: money credited to it is either a purchase coming back (a refund, a reversal,
-- cashback) or the bill being paid. Entries are stored as before; these views decide what they mean in reports.

-- Statement text that reads like a bill payment. A refund or reversal is money back on a purchase, whatever else it says.
CREATE FUNCTION is_card_payment_text(t TEXT) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
    SELECT t ~* '(payment|\mpaid\M|repay|bill ?pay|bbps|autopay|auto debit|thank you|\mneft\M|\mimps\M|\mupi\M)'
       AND t !~* '(refund|revers|cashback|chargeback)'
$$;

-- Every entry with the kind it has in reports:
--   a refund on a card is negative spending, in the spending category it is filed under;
--   an uncategorized card credit that reads like a bill payment is money moved between accounts, not earned or returned.
CREATE VIEW txn_flow AS
SELECT t.id, t.user_id, t.account_id,
       CASE WHEN x.card_credit IS NULL THEN t.category_id ELSE c.id END AS category_id,
       CASE x.card_credit WHEN 'refund' THEN 'expense' WHEN 'payment' THEN 'transfer' ELSE t.kind END AS kind,
       CASE x.card_credit WHEN 'refund' THEN -t.amount_minor ELSE t.amount_minor END AS amount_minor,
       t.currency, t.occurred_on, t.payee, t.note, t.transfer_pair_id, t.transfer_dir, t.recurring_rule_id, t.deleted_at,
       x.card_credit
FROM transactions t
JOIN accounts a ON a.id = t.account_id
LEFT JOIN categories c ON c.id = t.category_id AND c.kind = 'expense'
CROSS JOIN LATERAL (SELECT CASE
    WHEN t.kind <> 'income' OR a.type <> 'credit_card' THEN NULL
    WHEN c.id IS NULL AND is_card_payment_text(concat_ws(' ', t.payee, t.note)) THEN 'payment'
    ELSE 'refund' END AS card_credit) x;

DROP VIEW txn_cat;
CREATE VIEW txn_cat AS
SELECT t.id, t.user_id, t.account_id,
       CASE WHEN t.card_credit IS NULL THEN s.category_id ELSE c.id END AS category_id,
       t.kind, CASE t.card_credit WHEN 'refund' THEN -s.amount_minor ELSE s.amount_minor END AS amount_minor,
       t.currency, t.occurred_on, t.payee, t.note, t.transfer_pair_id, t.transfer_dir, t.recurring_rule_id, t.deleted_at
FROM txn_flow t
JOIN transaction_splits s ON s.transaction_id = t.id
LEFT JOIN categories c ON c.id = s.category_id AND c.kind = 'expense'
UNION ALL
SELECT t.id, t.user_id, t.account_id, t.category_id, t.kind, t.amount_minor, t.currency, t.occurred_on,
       t.payee, t.note, t.transfer_pair_id, t.transfer_dir, t.recurring_rule_id, t.deleted_at
FROM txn_flow t
WHERE NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id);
