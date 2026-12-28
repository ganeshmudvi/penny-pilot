-- A same-currency "conversion" needs no exchange rate. Before, it returned NULL until rates had been downloaded, so
-- totals read zero on a new or offline install.
CREATE OR REPLACE FUNCTION convert_minor(amount BIGINT, from_c TEXT, to_c TEXT) RETURNS BIGINT
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN from_c = to_c THEN amount ELSE (
        SELECT round(
            amount::numeric * (rt.rate / rf.rate)
            * power(10::numeric, (ct.minor_digits - cf.minor_digits)::numeric)
        )::bigint
        FROM exchange_rates rf, exchange_rates rt, currencies cf, currencies ct
        WHERE rf.quote = from_c AND rt.quote = to_c AND cf.code = from_c AND ct.code = to_c
    ) END
$$;

-- Makes the parts of the user's split transactions add up to their totals again, keeping each part's share (the largest
-- part takes the rounding). Called whenever totals change without the parts being entered anew.
CREATE FUNCTION rebalance_splits(uid UUID) RETURNS VOID
LANGUAGE sql AS $$
    WITH bad AS (
        SELECT t.id, t.amount_minor AS total, SUM(s.amount_minor) AS parts
        FROM transactions t JOIN transaction_splits s ON s.transaction_id = t.id
        WHERE t.user_id = uid GROUP BY t.id HAVING SUM(s.amount_minor) <> t.amount_minor
    ), scaled AS (
        SELECT s.id, s.transaction_id, b.total,
               GREATEST(1, floor(s.amount_minor::numeric * b.total / b.parts))::bigint AS v,
               row_number() OVER (PARTITION BY s.transaction_id ORDER BY s.amount_minor DESC, s.id) AS rn
        FROM transaction_splits s JOIN bad b ON b.id = s.transaction_id
    ), done AS (
        SELECT id, (v + CASE WHEN rn = 1 THEN total - SUM(v) OVER (PARTITION BY transaction_id) ELSE 0 END)::bigint AS v
        FROM scaled
    )
    UPDATE transaction_splits s SET amount_minor = d.v FROM done d WHERE d.id = s.id AND d.v > 0
$$;

-- Repair parts left behind by earlier currency changes.
SELECT rebalance_splits(id) FROM users;
