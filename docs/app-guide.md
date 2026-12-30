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
| What test users found, and what is not changed | [test-findings.md](test-findings.md) |

## 2. What the application does

Penny Pilot is a personal finance application. Many users can use one installation.
Each user sees only their own data.

A user can do these tasks:

- Record income, expenses and transfers.
- Import statements from a bank or a card issuer.
- Track subscriptions, bills and investments that repeat.
- Track loans: what they owe, the interest and the end date.
- Get a message before a bill is due, or when a balance is low.
- Set budgets, envelopes and savings goals.
- See forecasts, reports and net worth.

## 3. Terms

Use one term for one thing. Use these terms in code, on screens and in documents.

| Term | Meaning |
|------|---------|
| Account | A place that holds money or debt. The types are bank, savings, cash, wallet, credit card, investment and loan. |
| Transaction | One movement of money. The kinds are income, expense and transfer. |
| Transfer | A pair of transactions. One takes money out of an account. One puts it into a different account. |
| Rule | A repeating item in the table `recurring_rules`. It has an amount, an account and a rhythm. |
| Rhythm | How often a rule repeats, for example each month or each 3 months. |
| Occurrence | One date of a rule. It can have a transaction. |
| Subscription | A rule for a service, with a name, a trial date and a reminder. |
| Plan | An investment that has a rule and its own account, for example a SIP, an RD or an FD. |
| Loan | Money that the user owes to a lender. It has its own account and a rule for the EMI. |
| EMI | The payment of a loan each month. One part is interest. The rest decreases the debt. |
| Notification | A short message under the bell. It opens the related screen. |
| Import rule | A text and a category (table `category_rules`). An imported row that contains the text gets the category. |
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
| Loans | `loans.rs` |
| Reminders and low-balance messages | `reminders.rs` |
| Tags, import rules, deleted transactions | `manage.rs` |
| Statement import | `imports.rs`, `pdfstmt.rs`, `sheets.rs` |
| Statement balances and card bills | `balances.rs` |
| Old payments that no transaction confirms | `unconfirmed.rs` |
| Budgets, envelopes, goals, net worth | `budgets.rs`, `envelopes.rs`, `planning.rs` |
| Forecast, and the money left after the bills of the week | `insights.rs` |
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
| Loan forms and the list of EMIs | `components/loan-forms.tsx` |
| Changes of a transaction | `components/txn-history.tsx` |
| API types and requests | `lib/api.ts`, `lib/hooks.ts` |
| Money and dates as text | `lib/format.ts` |

## 6. Money rules

1. Store money as whole minor units. Do not use floating-point numbers for a stored amount.
2. Each account keeps its own currency. Totals use the base currency of the user.
3. The balance of an account is the opening balance plus all its transactions. Do not store a balance.
4. A transfer is not income and not an expense.
5. A refund on a credit card decreases the expenses. It is not income. Money back in a bank account is income, unless the user gives it a spending category. Then it also decreases the expenses.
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
| Loan | No. See the Loans screen. |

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

The amount and the day decide. The API uses the payee only when the result is not clear:

- Two payments to different payees are not sufficient. Three are necessary.
- When many payments have the same amount, payments to one payee on a steady rhythm are a group of their own.
- Cash withdrawals are never a suggestion.
- Income is a suggestion only when it comes each month, three times or more, to an account that is not a credit card.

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

### 7.7 Loans

A loan starts from the amount that the user owes today.
If the user does not know the rate, the user enters the number of EMIs left. The API calculates the rate from it.

EMIs before that day can be in the transactions as spending. The form offers to use them (`past_emis`):

- The API finds the EMIs before the next one that have no month missing.
- They become transfers to the loan. The API adds the interest of each month as an expense.
- The API calculates the debt before the first of these EMIs, so that the debt of today stays as the user entered it.

- The loan has its own account. Its balance is the debt, below zero.
- The EMI is a rule: a transfer from the bank to the loan account. The bank statement shows the same amount.
- For each EMI date, the API adds one expense on the loan account: the interest of the month. Thus only the interest is spending.
- Interest of the month = debt before the EMI date x yearly rate / 12.
- When the debt is less than one EMI, the API decreases the last EMI.
- When the debt is zero, the API closes the loan and ends the rule.
- The user can record an extra payment. If the payment closes the loan, the part above the debt is interest and charges.
- When the lender shows a different debt, the user corrects "You still owe". Interest that is already recorded does not change.

The API refuses an EMI that is not more than the interest. Such a loan has no end.

### 7.8 Plans, deposits and money that comes back

- When an import shows a fixed deposit as spending, the application offers to add it as a plan (`GET /investments/found`). It also finds the money that came back.
- A new plan can use an investment account that is already there. The API then uses the transfers to that account. When the user deletes the plan, the account and its transfers stay.
- When more money comes out of an investment account than went in, the application offers to record the difference as income.

The user records it with "Withdraw", or "Money is back" when the plan matured.

- The full amount is one transfer to the bank. If the bank statement already shows the money, the API uses that transaction.
- The part above the money that the user put in is income on the account of the plan. A closed plan with less money has a loss, which is an expense.
- To undo it, the user deletes the transfer and the income, then opens the plan again.
- A fixed deposit is also closed when all its money came back, although the user did not close it.

### 7.9 Forecast

The forecast starts from the money in bank, cash, wallet and savings accounts. It then uses these items:

- The rules, and transactions with a later date.
- The bill of each credit card that has a due day. The first bill is the debt of today. Later bills are an estimate from the spending of the last 90 days. If a rule already pays the card, the forecast uses only the rule.
- The usual daily spending from the bank.

A deposit that matures is in Upcoming, but not in the forecast, because the user can renew it.
The later bills of a card are also in Upcoming, as estimates. "Balance after" in Upcoming takes each bill from the account that paid the last one.

## 8. Statement import

1. The user selects an account and a file (CSV, Excel, text or PDF).
2. The API reads the file and finds the columns.
3. The API compares each row with the existing transactions, to find duplicates and transfers. Cash from a machine is offered as a transfer to the cash account.
4. The user examines the rows and corrects the categories.
5. The user saves the import. The user can undo the full import later.

If the user leaves the review, the application keeps it. The user selects "Continue" in the import history.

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
These screens have such links: home, month in review, insights, accounts, budgets, envelopes, upcoming, subscriptions, investments, loans and tags.
Reports add the subcategories to the main category. The category filter does the same.

### 9.3 Data that the user can manage

- **Import rules** (Settings). The import adds a rule when the user selects rows and chooses "Apply and remember". The user can change, add and delete rules. A change applies to later imports only.
- **Tags** (Settings). The user can rename, combine and delete a tag.
- **Deleted transactions.** The user can bring back each transaction that the user deleted. Transactions that an import or a rule removed do not show here.
- **Earlier changes.** The dialog of a transaction shows what changed and when.
- **Accounts.** The user can delete an account that has no transactions, repeating items or imported statements. The user archives other accounts.

### 9.4 Notifications

The code is in `reminders.rs`. The worker does it with the rules. `dedupe_key` makes sure that each message appears one time.

| Message | When |
|---------|------|
| Subscription renewal, end of a trial | The number of days that the user set |
| Bill, EMI or instalment | 3 days before, or the number that the user set. Only for monthly and yearly items. |
| Payment that waits for the user | On the due date |
| Credit card bill | 3 days before the due day, if the last bill is not paid |
| Plan that matures | 7 days before, and on the day |
| Low balance | When the balance is below the limit of the account, a maximum of one time each week |
| Forecast below zero | When the forecast for 14 days is below zero, a maximum of one time each week |

Give each new notification a `link`. If the user confirmed the email address and email is on, the daily email contains the same messages.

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
