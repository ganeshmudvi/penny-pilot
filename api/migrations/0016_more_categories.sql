-- Many more categories (see DEFAULT_EXPENSE and DEFAULT_INCOME in auth.rs) for the people already here. Nothing of theirs
-- changes: a name they already use is not repeated, and a main category they deleted does not come back. Running it again
-- adds nothing.
INSERT INTO categories (user_id, name, kind)
SELECT u.id, n.name, 'expense' FROM users u
CROSS JOIN unnest(ARRAY['Bills', 'Personal care', 'Family', 'Pets', 'Insurance', 'Loans', 'Taxes & fees', 'Gifts & donations', 'Work']) AS n(name)
WHERE NOT EXISTS (SELECT 1 FROM categories c
    WHERE c.user_id = u.id AND c.kind = 'expense' AND c.parent_id IS NULL AND lower(btrim(c.name)) = lower(n.name));

INSERT INTO categories (user_id, parent_id, name, kind)
SELECT p.user_id, p.id, n.name, 'expense'
FROM (VALUES
    ('Housing', 'Society charges'),
    ('Housing', 'Repairs'),
    ('Housing', 'Furniture'),
    ('Housing', 'Appliances'),
    ('Housing', 'Property tax'),
    ('Bills', 'Electricity'),
    ('Bills', 'Water'),
    ('Bills', 'Cooking gas'),
    ('Bills', 'Internet'),
    ('Bills', 'Mobile'),
    ('Bills', 'TV'),
    ('Food', 'Food delivery'),
    ('Food', 'Snacks'),
    ('Food', 'Fruits & vegetables'),
    ('Food', 'Milk & dairy'),
    ('Food', 'Bars & drinks'),
    ('Transport', 'Parking'),
    ('Transport', 'Tolls'),
    ('Transport', 'Vehicle service'),
    ('Health', 'Hospital'),
    ('Health', 'Lab tests'),
    ('Health', 'Dentist'),
    ('Health', 'Eye care'),
    ('Health', 'Fitness'),
    ('Health', 'Mental health'),
    ('Entertainment', 'Movies'),
    ('Entertainment', 'Games'),
    ('Entertainment', 'Hobbies'),
    ('Entertainment', 'Books'),
    ('Shopping', 'Clothing'),
    ('Shopping', 'Electronics'),
    ('Shopping', 'Home goods'),
    ('Shopping', 'Jewellery'),
    ('Personal care', 'Salon'),
    ('Personal care', 'Cosmetics'),
    ('Personal care', 'Laundry'),
    ('Personal care', 'Spa'),
    ('Education', 'School fees'),
    ('Education', 'College fees'),
    ('Education', 'Courses'),
    ('Education', 'Books & supplies'),
    ('Education', 'Exam fees'),
    ('Travel', 'Flights'),
    ('Travel', 'Trains & buses'),
    ('Travel', 'Hotels'),
    ('Travel', 'Visa & passport'),
    ('Travel', 'Sightseeing'),
    ('Subscriptions', 'Software & apps'),
    ('Subscriptions', 'Cloud storage'),
    ('Subscriptions', 'News & magazines'),
    ('Subscriptions', 'Memberships'),
    ('Family', 'Childcare'),
    ('Family', 'Kids'' activities'),
    ('Family', 'Baby supplies'),
    ('Family', 'Elder care'),
    ('Family', 'Pocket money'),
    ('Pets', 'Pet food'),
    ('Pets', 'Vet'),
    ('Insurance', 'Life insurance'),
    ('Insurance', 'Health insurance'),
    ('Insurance', 'Vehicle insurance'),
    ('Insurance', 'Home insurance'),
    ('Loans', 'Home loan'),
    ('Loans', 'Car loan'),
    ('Loans', 'Personal loan'),
    ('Loans', 'Education loan'),
    ('Loans', 'EMI'),
    ('Taxes & fees', 'Income tax'),
    ('Taxes & fees', 'Bank charges'),
    ('Taxes & fees', 'Card fees'),
    ('Taxes & fees', 'Late fees'),
    ('Taxes & fees', 'Interest paid'),
    ('Taxes & fees', 'Professional fees'),
    ('Taxes & fees', 'Government services'),
    ('Gifts & donations', 'Gifts given'),
    ('Gifts & donations', 'Donations'),
    ('Gifts & donations', 'Festivals'),
    ('Gifts & donations', 'Weddings'),
    ('Housing', 'Rent deposit'),
    ('Housing', 'Moving costs'),
    ('Transport', 'Vehicle purchase'),
    ('Transport', 'EV charging'),
    ('Transport', 'Traffic fines'),
    ('Transport', 'Vehicle rental'),
    ('Personal care', 'Tobacco'),
    ('Education', 'Hostel fees'),
    ('Education', 'Coaching'),
    ('Pets', 'Pet grooming'),
    ('Taxes & fees', 'GST'),
    ('Taxes & fees', 'Courier & postage'),
    ('Work', 'Office expenses'),
    ('Work', 'Business travel'),
    ('Work', 'Tools & equipment')
) AS n(parent, name)
JOIN (SELECT DISTINCT ON (user_id, lower(btrim(name))) id, user_id, lower(btrim(name)) AS name FROM categories
      WHERE kind = 'expense' AND parent_id IS NULL ORDER BY user_id, lower(btrim(name)), created_at) p ON p.name = lower(n.parent)
WHERE NOT EXISTS (SELECT 1 FROM categories c
    WHERE c.user_id = p.user_id AND c.kind = 'expense' AND lower(btrim(c.name)) = lower(n.name));

INSERT INTO categories (user_id, name, kind)
SELECT u.id, n.name, 'income' FROM users u
CROSS JOIN unnest(ARRAY['Bonus', 'Freelance', 'Commission', 'Rental income', 'Dividends', 'Capital gains', 'Cashback & rewards', 'Refunds', 'Tax refund', 'Reimbursements', 'Pension', 'Allowance', 'Sale of items', 'Insurance claim', 'Scholarship', 'Government benefits', 'Prizes']) AS n(name)
WHERE NOT EXISTS (SELECT 1 FROM categories c
    WHERE c.user_id = u.id AND c.kind = 'income' AND lower(btrim(c.name)) = lower(n.name));
