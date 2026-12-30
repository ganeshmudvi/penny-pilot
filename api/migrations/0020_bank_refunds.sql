-- Money back on a purchase can reach a bank account too: a shop refund, a friend's share, a tax refund. When the user files
-- such an entry under a spending category, it lowers that spending instead of being income, as on a card since 0007.
CREATE OR REPLACE VIEW txn_flow AS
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
    WHEN t.kind <> 'income' THEN NULL
    WHEN a.type <> 'credit_card' THEN CASE WHEN c.id IS NOT NULL THEN 'refund' END
    WHEN c.id IS NULL AND is_card_payment_text(concat_ws(' ', t.payee, t.note)) THEN 'payment'
    ELSE 'refund' END AS card_credit) x;
