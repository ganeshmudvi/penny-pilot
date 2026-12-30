# Findings of the user tests

This document records what the test users found, and what changed because of it.
The test users were AI agents (Sonnet). Each one had a person to play, goals to reach and 12 months of invented
transactions. They did not get instructions about the screens.

All names and amounts are invented.

## 1. The test users

| Name | Knowledge | Screen |
|------|-----------|--------|
| Asha | Beginner. First use of a finance application | Phone |
| Vikram | Expert. Chartered accountant | Desktop |
| Meera | Mixed. Manages the money of a family | Phone |
| Ravi | Expert. Second round | Desktop |
| Nila | Mixed. Manages the money of a family. Second round | Phone |
| Kiran | Beginner. Second round | Phone |
| Dev | Mixed. Short test of the last corrections | Phone |

## 2. First round

### 2.1 Asha

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| A1 | Wrong number | A SIP was shown as ended, because cash withdrawals had the same amount | Corrected. Payments to one payee on a steady rhythm are a group of their own |
| A2 | Wrong number | Two payments to different payees became one "Repeated charge" | Corrected. Different payees need three payments. Cash withdrawals are not used |
| A3 | Wrong number | A fixed deposit counted as spending, and its return as income, until the user found Investments | Corrected. The app finds these deposits after an import and offers to add them |
| A4 | Not clear | "Safe to spend this week" showed almost the full balance | Corrected. The name is now "Left after this week's bills", with an explanation |
| A5 | Not clear | A loan needed an interest rate that the user did not know | Corrected. The user can enter the number of EMIs left. The app calculates the rate |
| A6 | Not clear | The import rules screen was empty after the user chose categories in an import | Corrected. The text tells when the app makes a rule |
| A7 | Not clear | The category "Maid" is below "Salaries", which looks like income | Not changed. The owner asked for this category |
| A8 | Not clear | Closed plans and paid loans stayed in the lists of accounts | Corrected. They are in "Archived and finished" and new entries cannot use them |
| A9 | Not clear | A closed deposit stayed in the list of recurring rules | Corrected |
| A10 | Not clear | A closed plan did not show what it earned | Corrected |
| A11 | Not clear | Rent was offered as a subscription | Corrected. It is offered as a regular payment |
| A12 | Appearance | Names were cut, for example "Indian" | Corrected. Names have up to four words |

### 2.2 Vikram

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| V1 | Wrong number | EMIs paid before the loan was added counted fully as spending | Corrected. A new loan can use them. Only their interest is then spending |
| V2 | Wrong number | A change of an old EMI to a transfer decreased the debt a second time | Corrected by V1. The form also shows a note about this |
| V3 | Wrong number | A SIP counted two times when its payments were already transfers to an investment account | Corrected. A plan can use that account and its transfers |
| V4 | Blocked | A plan with such transfers could not be deleted | Corrected. The account stays with its transfers |
| V5 | Wrong number | A deposit that came back with interest, marked as a transfer, left the account below zero | Corrected. The app offers to record the difference as income |
| V6 | Wrong number | A refund of income tax counts as income | Corrected. Money back in a bank account can have a spending category. It then decreases that spending and is not income |
| V7 | Wrong number | The credit card bill was not in Upcoming or in the forecast | Corrected. It is there when the card has a due day |
| V8 | Not clear | A deposit that matures was not in Upcoming | Corrected |
| V9 | Not clear | The extra payment form did not show what the payment saves | Corrected. It shows the EMIs and the interest saved |
| V10 | Not clear | Rows of one payee had to be marked as a transfer one at a time | Corrected. The app offers to mark the other rows |
| V11 | Not clear | A review that the user left could not be continued | Corrected. The import history has "Continue" |
| V12 | Not clear | Netflix was offered as a regular payment and was then not in Subscriptions | Corrected. A known service is offered as a subscription |
| V13 | Wrong text | Insights called a payment "monthly" when it was each 3 months | Corrected. Two payments with 3 months between them are also not sufficient now |
| V14 | Appearance | The chart had two items with the name "Other" | Corrected. The group is "All others" |
| V15 | Not clear | A deposit from a different bank must show one of the user's banks as its source | Not changed. See section 5 |
| V16 | Not clear | The import rules screen was empty | Corrected. Same as A6 |
| V17 | Appearance | An EMI and a SIP have no minus sign in Upcoming, but rent has one | Not changed. A transfer is not spending |
| V18 | Appearance | The net worth chart increases suddenly on the day that a flat is added | Not changed. The app does not know the value before that day. The screen explains this |

### 2.3 Meera

Meera started after the first corrections for Asha. The corrections for Vikram were not in her version.

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| M1 | Wrong number | The SIP counted two times | Corrected. Same as V3 |
| M2 | Wrong number | One tap on "Looks like a transfer" sent the SIP to the credit card, because the card was the only other account | Corrected. The app asks, unless the account is clear from the text. The user can make a new account there |
| M3 | Blocked | A budget for "Dining out" or "Groceries" was not possible, only for "Food" | Corrected |
| M4 | Wrong number | The card bill was not in the forecast | Corrected. Same as V7 |
| M5 | Wrong number | The interest of the deposit was not in the income | Corrected. Same as V5 |
| M6 | Not clear | The review was lost after the user left it | Corrected. Same as V11 |
| M7 | Not clear | Transfers had to be marked one at a time | Corrected. Same as V10 |
| M8 | Wrong number | A goal for 1 June showed 6 months of saving on 30 December. Only 5 salaries come before that day | Corrected. The app uses full months |
| M9 | Not clear | A refund and the share of a friend increased the income | Corrected. Same as V6 |
| M10 | Not clear | Insights told that Netflix "was added" and "was cancelled" when only the price changed | Corrected |
| M11 | Not clear | Reminders are only in the application | Not changed. See section 5 |
| M12 | Appearance | The PDF report had no columns and no headings | Corrected |
| M13 | Appearance | The rows of the import review are not aligned on a phone | Not changed. Each row has too many controls for one line on a phone |
| M14 | Appearance | An EMI and a SIP have no minus sign | Not changed. Same as V17 |
| M15 | Appearance | The calendar moves one month for each tap | Not changed. A tap on the name of the month shows all months and years |

## 3. Second round

The second round used the corrected version, new accounts and the same type of goals.

### 3.1 Ravi (expert, desktop)

The spending, the loan interest, the balances, the net worth and the extra payment calculation agreed with the
calculations of Ravi. The income was different by the tax refund (R2). The corrections for V1, V3, V5, V7, V9, V10, V11
and V14 were confirmed.

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| R1 | Wrong number | "Looks like a transfer" sent a fixed deposit to the only investment account, which was a SIP | Corrected. The app asks for each SIP and deposit. A marked row can also get a new account |
| R2 | Wrong number | A tax refund is income after an import. Ravi did not find how to change it | Corrected. The import review also has "Money back on spending in". The first category stays "Tax refund", which is income, because the app cannot know where the tax was recorded |
| R3 | Wrong number | A deposit that came back before its plan was added showed "₹0.00 put in" | Corrected. It is closed, and shows what it earned |
| R4 | Not clear | "Record what it earned" used the date of today | Corrected. It uses the day the money came back |
| R5 | Not clear | Upcoming showed one card bill. The forecast showed three | Corrected. Upcoming shows the later bills as estimates |
| R6 | Not clear | The app did not suggest the salary, so the forecast was too low | Corrected. Income that comes each month is suggested |
| R7 | Not clear | A deposit that matures is in Upcoming, but not in the forecast | Corrected. The forecast explains why |
| R8 | Not clear | A review that was continued lost the choice of the opening balance | Corrected on the same device |
| R9 | Not clear | The report has one side only, not income and spending together | Not changed. See section 5 |
| R10 | Not clear | After a plan was deleted, its account was not in the investment totals | Corrected. Accounts without a plan are listed |
| R11 | Appearance | A report line showed dates such as 2026-01-01 | Corrected |

### 3.2 Nila (family, phone)

Nila started after the corrections for Ravi. The totals for the year, the balances and the import agreed with the
calculations of Nila to the last paisa. The corrections for M1 to M10 and R6, R8 were confirmed.

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| N1 | Wrong number | In Upcoming, "balance after" did not include the card bill | Corrected. The bill is taken from the account that paid the last bill |
| N2 | Not clear | After a loan was added, the spending of the year decreased. Nila did not see the choice in the form | Corrected. The app also tells about it after it saves the loan |
| N3 | Not clear | The interest of a loan was below "Taxes & fees" | Corrected. The new category "Loan interest" is below "Loans" |
| N4 | Not clear | The next card bill looks low, because the purchases of the next weeks are not in it | Corrected. The text tells that new purchases can add to it |
| N5 | Appearance | An EMI has no minus sign in Upcoming | Not changed. Same as V17 |
| N6 | Not clear | Cash from a machine became spending, and the cash purchases then counted two times | Corrected. The import offers to mark it as a transfer to the cash account |
| N7 | Not clear | A deposit that came back shows a balance below zero until the interest is recorded | Not changed. The app offers to record it with one tap |
| N8 | Appearance | The rows of the import review are not aligned on a phone | Not changed. Same as M13 |
| N9 | Appearance | The recent categories stay on screen when a transaction is split | Corrected |
| N10 | Appearance | A main category is "Shopping (general)" in one form and "Shopping" in another | Not changed. "(general)" is necessary only where the subcategories are in the same list |
| N11 | Appearance | The payee of a card payment is only "Autopay" | Not changed. This is the text of the bank, and the user can change it |

### 3.3 Kiran (beginner, phone)

Kiran started after the corrections for Nila. All totals agreed with the calculations of Kiran. The corrections for A1
to A6, A10 to A12, N2, N3 and N6 were confirmed.

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| K1 | Not clear | A deleted side of a transfer could not come back when the other side was on a bank statement | Corrected. "Bring back" joins the two sides again, if the amounts are the same |
| K2 | Wrong number | A confirmed electricity bill was the second one on that day. The statement had a different amount | Not changed. The app joins payments with the same amount only. The user can skip the date |
| K3 | Not clear | The bell kept a reminder after the payment was confirmed | Corrected |
| K4 | Not clear | There was no way to enter the cash of today. "Opening balance" was not clear | Partly corrected. The form explains the opening balance. For the rest, see section 5 |
| K5 | Not clear | No warning when the cash goes below zero | Corrected. The form shows a warning. The user can still save |
| K6 | Not clear | The electricity bill was not suggested, because its amount changes | Not changed. See section 5 |
| K7 | Not clear | The second import did not know where the SIP goes | Corrected. The app uses the last transfer to the same payee |
| K8 | Not clear | Payments to the maid are below "Salaries" | Not changed. Same as A7 |
| K9 | Not clear | Insights called a premium that comes each 3 months "running high" | Corrected. Payments with a rule for more than one month are left out |
| K10 | Appearance | An EMI has no minus sign in Upcoming | Not changed. Same as V17 |
| K11 | Not clear | "Put in so far" was zero, although an account without a plan had money | Corrected. The total includes these accounts |
| K12 | Not clear | The words "Liabilities" and "Assets" | Corrected. The screen explains them |

### 3.4 Dev (mixed, phone): the last corrections

Dev did a short test after the corrections for Kiran. All seven goals were reached, and all figures agreed with the
calculations of Dev. The corrections for R1 to R4, R6, R8, N1, N6, K1, K3, K5, K7 and K11 were confirmed.

| No. | Type | Finding | Result |
|-----|------|---------|--------|
| D1 | Not clear | The import suggests the category "Tax refund" for a tax refund, which is income | Not changed. See R2 |
| D2 | Wrong number | "Put in so far" was too low while the interest of a deposit was missing | Corrected |
| D3 | Wrong number | A plan for a deposit that was already recorded, with the date of today, recorded the deposit again | Corrected. The app refuses it and tells the correct date |
| D4 | Not clear | A SIP that is already a transfer is not suggested as a repeating item | Not changed. Investments shows its account as one without a plan |
| D5 | Not clear | The bell did not show a new bill at once | Not changed. Reminders are made by a job that runs at intervals |
| D6 | Not clear | A card payment in a bank statement had no transfer hint | Corrected |
| D7 | Appearance | Cash withdrawals have the payee "Wdl Mg Road" | Not changed. This is the text of the bank |
| D8 | Appearance | A SIP has no minus sign in Upcoming | Not changed. Same as V17 |

Automatic tests examine D3 and D6. No test user has examined D2, D3 and D6.

## 4. Items that worked well

- The import found the columns, the opening balance, the card payments and the refunds without help.
- "Mark all" for the rows of one payee saved much work.
- The balances on all screens agreed with the statements.
- The loan calculations were correct.
- A deleted transaction came back with one tap.

## 5. Items that are not changed

These items need a decision from the owner, or are a larger piece of work.

| Item | Reason |
|------|--------|
| Reminders on the phone or by SMS | They need a push service and the permission of each user |
| Suggestions for bills with a different amount each month | The rule for suggestions is: same amount and same day |
| The name of the "Maid" category below "Salaries" | The owner asked for this category |
| A deposit from a bank that is not in the application | The user can add that bank as an account |
| A split of one bank row into the deposit and its interest | The application records the interest separately, with one tap |
| The cash of today for a wallet | The difference is spending of the past. The owner must decide in which month it counts |
| The money that is free until the next salary, in one place | New feature. The forecast has the data |
| Shared access for a family, and money that a friend owes | New features |
| A summary of the year on one page, or an income statement and a balance sheet as a file | New feature. The custom report gives a table for each month |
| A budget for more than one category | New feature. A budget for a main category includes its subcategories |
| A filter with more than one category | New feature |
| A repeating item that occurs one time only | The user can add a transaction with a later date. The forecast uses it |
