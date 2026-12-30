# Penny Pilot: application guide

> **Language standard.** This document uses ASD-STE100 Simplified Technical English (STE).
> Use STE for all new documents in this repository.
> Agents must also use STE in all messages to the user.
> See [Writing rules](#11-writing-rules).

## 1. Purpose of this document

This document tells you what Penny Pilot does and how its parts work together.
Read it before you change the code.

| To find | Read |
|---------|------|
| How to install, configure, back up and upgrade | [README.md](../README.md) |
| Rules for agents | [AGENTS.md](../AGENTS.md) |
| Each API route | [api/openapi.yaml](../api/openapi.yaml) |
| Sign-in provider setup | [oauth-setup.md](oauth-setup.md) |

## 2. What the application does

Penny Pilot is a personal finance application. Many users can use one installation.
Each user sees only their own data.

A user can do these tasks:

- Record income, expenses and transfers.
- Import statements from a bank or a card issuer.
- Track subscriptions, bills and investments that repeat.
- Set budgets, envelopes and savings goals.
- See forecasts, reports and net worth.

## 3. Terms

Use one term for one thing. Use these terms in code, on screens and in documents.

| Term | Meaning |
|------|---------|
| Account | A place that holds money or debt. The types are bank, savings, cash, wallet, credit card and investment. |
| Transaction | One movement of money. The kinds are income, expense and transfer. |
| Transfer | A pair of transactions. One takes money out of an account. One puts it into a different account. |
| Rule | A repeating item in the table `recurring_rules`. It has an amount, an account and a rhythm. |
| Rhythm | How often a rule repeats, for example each month or each 3 months. |
| Occurrence | One date of a rule. It can have a transaction. |
| Subscription | A rule for a service, with a name, a trial date and a reminder. |
| Plan | An investment that has a rule and its own account, for example a SIP, an RD or an FD. |
| Suggestion | Payments that look like a repeating item, but do not have a rule yet. |
| Statement | A file from a bank or a card issuer. |
| Minor unit | The smallest unit of a currency, for example one paisa. |

## 4. System parts

```text
browser -> lb (HAProxy) -> web (Next.js) -> lb -> api (Rust) -> db (PostgreSQL)
                                                          -> redis (cache and limits)
                                                          -> rustfs (receipt files)
```

- `web` shows the screens. It sends each `/api/v1` request to the API. It contains no finance logic that the API does not check.
- `api` contains all finance logic. It also does the background jobs.
- `db` is the source of truth. You can lose `redis` and keep all data.
- `backup` makes a tested backup each day.

You can run more than one copy of `web` and `api`. Do not keep state in the memory of one copy.

## 5. Where to find the code

### 5.1 API (`api/src`)

| Subject | Files |
|---------|-------|
| Start, routes, configuration | `main.rs` |
| Sign-in, new users, default categories | `auth.rs`, `oauth.rs`, `twofa.rs`, `tokens.rs`, `reset.rs` |
| Accounts and categories | `accounts.rs` |
| Transactions, transfers, splits | `txns.rs` |
| Home screen numbers | `reports.rs` |
| Rules, subscriptions, due dates | `recurring.rs` |
| Changes to a rule, end dates, start again | `corrections.rs` |
| Payments that belong together, suggestions | `series.rs` |
| Investments | `investments.rs` |
| Statement import | `imports.rs`, `pdfstmt.rs`, `sheets.rs` |
| Statement balances and card bills | `balances.rs` |
| Old payments that no transaction confirms | `unconfirmed.rs` |
| Budgets, envelopes, goals, net worth | `budgets.rs`, `envelopes.rs`, `planning.rs` |
| Forecast and safe-to-spend | `insights.rs` |
| Reports and AI summaries | `analytics.rs`, `summary.rs` |
| Exchange rates and currency changes | `fx.rs` |
| Background jobs | `jobs.rs` |
| Limits, cache, repeated requests | `guard.rs`, `cache.rs`, `idempotency.rs` |
| Tests of the full API | `apitests.rs` |

The database changes are in `api/migrations`.

### 5.2 Web (`web`)

| Subject | Files |
|---------|-------|
| Screens | `app/(app)/<name>/page.tsx` |
| Page frame, navigation, short messages | `components/shell.tsx` |
| Basic controls | `components/ui.tsx`, `components/date-field.tsx` |
| Add or change a transaction | `components/txn-form.tsx`, `components/txn-edit-modal.tsx` |
| Make a payment into a repeating item | `components/repeat-form.tsx` |
| Dates and amount of a repeating item | `components/schedule-fields.tsx` |
| List of suggestions | `components/subscription-suggestions.tsx` |
| API types and requests | `lib/api.ts`, `lib/hooks.ts` |
| Money and dates as text | `lib/format.ts` |

## 6. Money rules

1. Store money as whole minor units. Do not use floating-point numbers for a stored amount.
2. Each account keeps its own currency. Totals use the base currency of the user.
3. The balance of an account is the opening balance plus all its transactions. Do not store a balance.
4. A transfer is not income and not an expense.
5. A refund on a credit card decreases the expenses. It is not income.
6. A payment to a credit card is a transfer. It is not an expense.
7. A bill sets what a card owes on the date of that bill. The import sequence of the bills has no effect.
8. When a user changes a transaction and then changes it back, all balances must go back to the initial values.
9. A payment that the application added for a past date, and that nothing confirms, does not change the balance. See section 7.6.

### 6.1 Home screen balance

The home screen shows the **available balance**. This is money that the user can use today.

| Account type | In the available balance |
|--------------|--------------------------|
| Bank, savings, cash, wallet | Yes |
| Credit card | No. The debt shows on a different line. |
| Investment (SIP, RD, FD) | No. See the Net worth screen. |

The API gives this value as `available_minor`. The value `net_balance_minor` includes all accounts.

## 7. Repeating items

A rule is the base of each repeating item. A subscription and a plan add their own data to a rule.

### 7.1 How a rule starts

A user can start a rule in these places:

- The Subscriptions, Upcoming and Investments screens.
- An existing transaction ("Make it a subscription").
- A new transaction ("This repeats").
- The "Find subscriptions" button, which examines all transactions.
- The list of suggestions after an import.

The last four use the same form, `repeat-form.tsx`. The API finds the payments that belong together.
These payments become the history of the rule. The API does not make payments for months without a payment.

### 7.2 How the application finds payments that belong together

The code is in `series.rs`. Payments belong together when all these conditions are true:

- They have the same account, kind and amount.
- They follow the rhythm. A small difference in days is permitted, and one payment can be missing.
- They do not have a rule yet.

One payment is sufficient for a suggestion when the payment goes to a known service.
Items that the user already tracks do not show. This includes investments.

### 7.3 When a rule ends

- A suggestion that missed its last payment starts as "ended". The user can change this.
- The user can give the date of the last payment for each rule. This date can be in the past.
- After an end date, the API removes the payments that the application added.
- Payments from a statement stay. They become ordinary transactions.
- The user can start an ended rule again. The API does not add payments for the time between.

### 7.4 When a price or a plan changes

Example: a service costs 499 until July, and 649 after that, on a different day of the month.

1. The user opens one of the payments and selects "Make it a subscription".
2. The form shows the payments with the same amount. It also shows the other price.
3. The user saves. The old price becomes an ended subscription. The new price becomes a running subscription.

If the old price is already a running subscription, the form offers to end it.
If the same amount is already a running item, the form adds the payments to that item. It does not make a second one.

The ended subscription shows "Replaced by a newer plan". It does not count as a saving.

### 7.5 Changes to a rule

A change has a scope:

- **From now on** changes only the payments that are not due yet.
- **Everything** changes the rule as if the user entered it correctly at the start.

The API can move or remove a payment that the application added.
It must not move or remove a payment that the user or a statement added.

### 7.6 Old payments that nothing confirms

Example: a user has the bank transactions of the last six months. The user adds an SIP that started last year.
The opening balance is the money in the bank before the first transaction. Thus the instalments of last year are not in it.
The API must not subtract them again.

For each past date of a rule, the API does these steps:

1. It looks for a transaction with the same amount, a maximum of three days from the date. If there is one, the API connects it to the rule.
2. If there is none, the API adds the payment. The payment counts as invested or spent.
3. The payment does not change the balance (`uncounted`) when one of these conditions is true:
   - The date is before the history of the account. The history starts on the date of the first transaction, or on the day that the user added the account, if that is earlier.
   - A statement of the account includes the date, but does not show the payment.
4. Other payments change the balance.

The rest of the rules:

- When the user imports a statement that shows the payment, the payment changes the balance. If the user undoes the import, it stops.
- The user can include a payment or leave it out: one payment in its dialog, or many with "Balance" on the Transactions screen.
- Each investment plan shows the number of its instalments without a transaction.
- Older versions subtracted these payments. The home and Accounts screens show the affected accounts, and the user can correct the balance. The application does not correct it without a question, because the user possibly changed the opening balance to repair it.

## 8. Statement import

1. The user selects an account and a file (CSV, Excel, text or PDF).
2. The API reads the file and finds the columns.
3. The API compares each row with the existing transactions, to find duplicates and transfers.
4. The user examines the rows and corrects the categories.
5. The user saves the import. The user can undo the full import later.

Do not write code for one bank or one sample file. Use rules that are correct for all statements.
The application uses a password for a PDF one time and does not store it.

## 9. Categories

New users get the list in `DEFAULT_EXPENSE` and `DEFAULT_INCOME` (`auth.rs`).
Existing users get new categories from a migration, for example `0016_more_categories.sql`.

To add a category, do these steps:

1. Add the name to the list in `auth.rs`.
2. Add a new migration. It must not repeat a name that the user has.
3. If banks use a clear word for it, add the word to `KEYWORDS` in `imports.rs`.

The migration must not bring back a main category that the user deleted.

### 9.1 Transactions without a category

Income and expenses can be without a category. Transfers, card bill payments and split transactions do not need one.
The rule is in `NO_CATEGORY` (`txns.rs`). It uses the same view as the home chart, so the numbers agree.

The user can find these transactions in these places:

- The "No category" filter on the Transactions screen, and the message with their number.
- The "Uncategorized" part of the home chart and of the month in review.
- The "Choose categories" button after an import.

In this list, the user can select many transactions and give them one category.
Income and expenses use different categories, so the user must do them separately.

### 9.2 The Transactions screen

`push_filter` (`txns.rs`) makes the filter for the list, the totals and the CSV export. Thus the three always show the same transactions.
If you add a filter, add it there.

- **Totals.** The totals include all transactions that match, not only the transactions on the screen. If the user selects an account, they are in the currency of that account. If not, they are in the base currency, as in the reports. The amount filter uses the same rule.
- **Split transactions.** With a category filter, only the parts in that category are in the total.
- **Sort.** By date or by amount. For amounts in different currencies, the application compares their value in the base currency.
- **Export.** The Export button writes the transactions that match the filter, with one row for each transfer. The export in Settings has two rows for each transfer, one for each account.
- **Group changes.** The user can select many transactions, then change the category, add or remove a tag, move them to a different account, or delete them. Each change applies to all of them or to none. The user can undo it.

A number on a different screen must open the transactions that make that number. Use `txnsHref` (`format.ts`) for the link.
These screens have such links: home, month in review, insights, accounts, budgets, envelopes, upcoming, subscriptions and investments.
Reports add the subcategories to the main category. The category filter does the same.

## 10. How to change the application safely

1. Find the cause of the problem. Do not correct only the symptom.
2. Find all places that use the same logic. Correct the shared part one time.
3. Add a test that fails without your change.
4. Run the checks in [AGENTS.md](../AGENTS.md).
5. If the change is on a screen, examine it at a width of 393 pixels.
6. Update this document when the behavior changes.

## 11. Writing rules

This repository uses ASD-STE100 Simplified Technical English. These are the primary rules:

- Write short sentences. Use a maximum of 20 words in an instruction, and 25 words in a description.
- Give one instruction in each sentence.
- Use the active voice.
- Use simple tenses.
- Use one word for one meaning. Use the terms in [Terms](#3-terms).
- Use a list for three or more items.
- Do not use idioms.
- Do not use more than three nouns together.
- Write a warning before the step that it applies to.

These rules also apply to messages that an agent sends to the user.
The text on screens must be short and clear, but it can use usual words of the user, for example "SIP".
