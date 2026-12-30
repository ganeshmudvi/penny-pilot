-- The interest of a loan belongs with the loans, not with taxes. As in 0016, nothing that a user has is changed: the name
-- is not repeated, and a main category they deleted does not come back.
INSERT INTO categories (user_id, parent_id, name, kind)
SELECT p.user_id, p.id, 'Loan interest', 'expense'
FROM (SELECT DISTINCT ON (user_id) id, user_id FROM categories
      WHERE kind = 'expense' AND parent_id IS NULL AND lower(btrim(name)) = 'loans' ORDER BY user_id, created_at) p
WHERE NOT EXISTS (SELECT 1 FROM categories c
    WHERE c.user_id = p.user_id AND c.kind = 'expense' AND lower(btrim(c.name)) = 'loan interest');
