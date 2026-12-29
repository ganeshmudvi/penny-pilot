-- New accounts get "Salaries" with household staff under it (see DEFAULT_EXPENSE in auth.rs); this gives it to everyone
-- already here. Anyone with a "Salaries" of their own is left alone, and names they already use are not repeated.
WITH added AS (
    INSERT INTO categories (user_id, name, kind)
    SELECT u.id, 'Salaries', 'expense' FROM users u
    WHERE NOT EXISTS (SELECT 1 FROM categories c
        WHERE c.user_id = u.id AND c.kind = 'expense' AND lower(btrim(c.name)) = 'salaries')
    RETURNING id, user_id
)
INSERT INTO categories (user_id, parent_id, name, kind)
SELECT a.user_id, a.id, s.name, 'expense'
FROM added a
CROSS JOIN unnest(ARRAY['Maid', 'Cook', 'Driver', 'Cleaner', 'Nanny', 'Gardener', 'Security guard', 'Caregiver', 'Tutor']) AS s(name)
WHERE NOT EXISTS (SELECT 1 FROM categories c
    WHERE c.user_id = a.user_id AND c.kind = 'expense' AND lower(btrim(c.name)) = lower(s.name));
