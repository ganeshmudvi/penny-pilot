//! INS-2 anomaly flags, INS-4 custom reports, INS-5 exports and scheduled report emails, INS-6 opt-in AI summaries.

use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use chrono::{Datelike, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    breaker,
    error::{AppError, AppResult},
    jobs::JobResult,
    AppState,
};

// ---------- Anomalies (INS-2) ----------

#[derive(Serialize)]
struct Anomaly {
    kind: &'static str,
    title: String,
    detail: String,
    date: Option<NaiveDate>,
    link: Option<String>,
}

fn fmt_amount(minor: i64, digits: i32, code: &str) -> String {
    let div = 10i64.pow(digits as u32);
    if digits == 0 {
        format!("{code} {minor}")
    } else {
        format!(
            "{code} {}.{:0w$}",
            minor / div,
            (minor % div).abs(),
            w = digits as usize
        )
    }
}

async fn anomalies(State(s): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Anomaly>>> {
    let mut out: Vec<Anomaly> = vec![];

    // Possible duplicates: same account, amount and payee within a day of each other.
    let dups: Vec<(String, i64, String, i32, NaiveDate, NaiveDate)> = sqlx::query_as(
        "SELECT COALESCE(NULLIF(btrim(a.payee), ''), 'a charge'), a.amount_minor, a.currency, c.minor_digits::int, a.occurred_on, b.occurred_on
         FROM transactions a JOIN transactions b ON b.account_id = a.account_id AND b.id > a.id
           AND b.amount_minor = a.amount_minor AND b.kind = a.kind
           AND lower(btrim(COALESCE(b.payee, ''))) = lower(btrim(COALESCE(a.payee, '')))
           AND abs(b.occurred_on - a.occurred_on) <= 1
         JOIN currencies c ON c.code = a.currency
         WHERE a.user_id = $1 AND a.kind = 'expense' AND a.deleted_at IS NULL AND b.deleted_at IS NULL
           AND a.recurring_rule_id IS NULL AND b.recurring_rule_id IS NULL
           AND a.transfer_pair_id IS NULL AND b.occurred_on >= CURRENT_DATE - 45
         ORDER BY b.occurred_on DESC LIMIT 10",
    )
    .bind(user.id)
    .fetch_all(&s.db)
    .await?;
    for (payee, amt, cur, digits, d1, d2) in dups {
        out.push(Anomaly {
            kind: "duplicate",
            title: format!("Possible duplicate: {payee}"),
            detail: format!(
                "{} was charged twice, on {d1} and {d2}. If that wasn't intended, delete one or ask for a refund.",
                fmt_amount(amt, digits, &cur)
            ),
            date: Some(d2),
            link: Some(format!("/transactions?q={}", payee.replace(' ', "+"))),
        });
    }

    // Unusually high: much more than the payee's usual charge.
    let high: Vec<(String, i64, String, i32, i64, NaiveDate)> = sqlx::query_as(
        "SELECT btrim(t.payee), t.amount_minor, t.currency, c.minor_digits::int, p.avg_minor::bigint, t.occurred_on
         FROM transactions t JOIN currencies c ON c.code = t.currency
         JOIN LATERAL (
            SELECT avg(x.amount_minor) AS avg_minor, count(*) AS n FROM transactions x
            WHERE x.user_id = t.user_id AND x.kind = 'expense' AND x.deleted_at IS NULL AND x.currency = t.currency
              AND lower(btrim(x.payee)) = lower(btrim(t.payee)) AND x.occurred_on < t.occurred_on
              AND x.occurred_on >= t.occurred_on - 365) p ON p.n >= 3
         WHERE t.user_id = $1 AND t.kind = 'expense' AND t.deleted_at IS NULL AND t.payee IS NOT NULL AND btrim(t.payee) <> ''
           AND t.occurred_on >= CURRENT_DATE - 30 AND t.amount_minor > p.avg_minor * 2.5
           AND t.amount_minor - p.avg_minor > 100 * power(10, c.minor_digits)
         ORDER BY t.occurred_on DESC LIMIT 10",
    )
    .bind(user.id)
    .fetch_all(&s.db)
    .await?;
    for (payee, amt, cur, digits, avg, d) in high {
        out.push(Anomaly {
            kind: "high_charge",
            title: format!("Bigger than usual: {payee}"),
            detail: format!(
                "{} on {d}, against a typical {}.",
                fmt_amount(amt, digits, &cur),
                fmt_amount(avg, digits, &cur)
            ),
            date: Some(d),
            link: Some(format!("/transactions?q={}", payee.replace(' ', "+"))),
        });
    }

    // Repeats like a subscription but isn't tracked as one.
    let sugg = crate::series::suggestions(&s, user.id, false).await?;
    for v in sugg
        .into_iter()
        .filter(|s| !s.lapsed && !s.is_income())
        .take(5)
    {
        out.push(Anomaly {
            kind: "untracked_recurring",
            title: format!("Repeating payment you aren't tracking: {}", v.payee()),
            detail: format!(
                "Paid {} times, {}. Add it to Upcoming so that it shows in your forecast, or ignore it there if it is a coincidence.",
                v.occurrences(),
                v.how_often()
            ),
            date: None,
            link: Some("/recurring".into()),
        });
    }
    Ok(Json(out))
}

// ---------- Custom reports (INS-4) ----------

#[derive(Deserialize, Serialize, Clone)]
struct Spec {
    /// category | account | tag | payee | month
    dimension: String,
    /// expense | income
    kind: String,
    /// 30d | 90d | this_month | last_month | ytd | 12m | custom
    range: String,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    account_id: Option<Uuid>,
    category_id: Option<Uuid>,
    tag_id: Option<Uuid>,
    payee: Option<String>,
    /// bar | pie | line (a hint for the screen; exports ignore it)
    chart: Option<String>,
}

#[derive(Serialize)]
struct Row {
    label: String,
    total_minor: i64,
    count: i64,
}

#[derive(Serialize)]
struct Report {
    currency: String,
    minor_digits: i32,
    from: NaiveDate,
    to: NaiveDate,
    total_minor: i64,
    rows: Vec<Row>,
}

fn resolve_range(spec: &Spec, today: NaiveDate) -> AppResult<(NaiveDate, NaiveDate)> {
    let first = today.with_day(1).unwrap_or(today);
    Ok(match spec.range.as_str() {
        "30d" => (today - Duration::days(29), today),
        "90d" => (today - Duration::days(89), today),
        "this_month" => (first, today),
        "last_month" => {
            let end = first - Duration::days(1);
            (end.with_day(1).unwrap_or(end), end)
        }
        "ytd" => (
            NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today),
            today,
        ),
        "12m" => (today - Duration::days(364), today),
        "custom" => match (spec.from, spec.to) {
            (Some(f), Some(t)) if f <= t && (t - f).num_days() <= 3660 => (f, t),
            _ => {
                return Err(AppError::BadRequest(
                    "A custom range needs a start and an end date, with the start first.".into(),
                ))
            }
        },
        _ => {
            return Err(AppError::BadRequest(
                "range must be 30d, 90d, this_month, last_month, ytd, 12m or custom".into(),
            ))
        }
    })
}

async fn run_spec(s: &AppState, uid: Uuid, spec: &Spec) -> AppResult<Report> {
    let (label_expr, joins) = match spec.dimension.as_str() {
        "category" => (
            "COALESCE(c.name, 'Uncategorized')",
            "LEFT JOIN categories c ON c.id = t.category_id",
        ),
        "account" => ("a.name", "JOIN accounts a ON a.id = t.account_id"),
        "tag" => (
            "COALESCE(g.name, 'Untagged')",
            "LEFT JOIN transaction_tags tt ON tt.transaction_id = t.id LEFT JOIN tags g ON g.id = tt.tag_id",
        ),
        "payee" => ("COALESCE(NULLIF(btrim(t.payee), ''), '(no payee)')", ""),
        "month" => ("to_char(t.occurred_on, 'YYYY-MM')", ""),
        _ => {
            return Err(AppError::BadRequest(
                "dimension must be category, account, tag, payee or month".into(),
            ))
        }
    };
    if !["expense", "income"].contains(&spec.kind.as_str()) {
        return Err(AppError::BadRequest(
            "kind must be expense or income".into(),
        ));
    }
    let (base, digits): (String, i32) = sqlx::query_as(
        "SELECT u.base_currency, c.minor_digits::int FROM users u JOIN currencies c ON c.code = u.base_currency WHERE u.id = $1",
    )
    .bind(uid)
    .fetch_one(&s.db)
    .await?;
    let (tz_today, _) = crate::insights::today_for(s, uid).await?;
    let (from, to) = resolve_range(spec, tz_today)?;
    let order = if spec.dimension == "month" {
        "label"
    } else {
        "total DESC, label"
    };
    let filters = "t.user_id = $1 AND t.kind = $3 AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $4 AND $5
           AND ($6::uuid IS NULL OR t.account_id = $6)
           AND ($7::uuid IS NULL OR t.category_id = $7 OR t.category_id IN (SELECT id FROM categories WHERE parent_id = $7))
           AND ($8::uuid IS NULL OR EXISTS (SELECT 1 FROM transaction_tags x WHERE x.transaction_id = t.id AND x.tag_id = $8))
           AND ($9::text IS NULL OR t.payee ILIKE '%' || $9 || '%')";
    let sql = format!(
        "SELECT {label_expr} AS label, COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)), 0)::bigint AS total, count(DISTINCT t.id)::bigint AS n
         FROM txn_cat t {joins}
         WHERE {filters}
         GROUP BY 1 ORDER BY {order} LIMIT 201"
    );
    // The headline total comes from its own plain query: no joins (a transaction with two tags would count twice)
    // and no row limit (the table below is capped).
    let total_sql = format!(
        "SELECT COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)), 0)::bigint, count(DISTINCT t.id)::bigint
         FROM txn_cat t WHERE {filters}"
    );
    let payee = spec
        .payee
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| p.replace(['%', '_', '\\'], ""));
    let mut rows: Vec<(String, i64, i64)> = sqlx::query_as(&sql)
        .bind(uid)
        .bind(&base)
        .bind(&spec.kind)
        .bind(from)
        .bind(to)
        .bind(spec.account_id)
        .bind(spec.category_id)
        .bind(spec.tag_id)
        .bind(&payee)
        .fetch_all(&s.db)
        .await?;
    let (total, all_count): (i64, i64) = sqlx::query_as(&total_sql)
        .bind(uid)
        .bind(&base)
        .bind(&spec.kind)
        .bind(from)
        .bind(to)
        .bind(spec.account_id)
        .bind(spec.category_id)
        .bind(spec.tag_id)
        .bind(&payee)
        .fetch_one(&s.db)
        .await?;
    if rows.len() > 200 {
        rows.truncate(200);
        let shown: i64 = rows.iter().map(|r| r.1).sum();
        let shown_n: i64 = rows.iter().map(|r| r.2).sum();
        rows.push((
            "Other".to_string(),
            total - shown,
            (all_count - shown_n).max(0),
        ));
    }
    Ok(Report {
        currency: base,
        minor_digits: digits,
        from,
        to,
        total_minor: total,
        rows: rows
            .into_iter()
            .map(|(label, total_minor, count)| Row {
                label,
                total_minor,
                count,
            })
            .collect(),
    })
}

#[derive(Deserialize)]
struct RunReq {
    spec: Spec,
}

async fn run(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<RunReq>,
) -> AppResult<Json<Report>> {
    Ok(Json(run_spec(&s, user.id, &b.spec).await?))
}

// ---------- Export (INS-5) ----------

fn plain(minor: i64, digits: i32) -> String {
    let div = 10i64.pow(digits as u32);
    if digits == 0 {
        minor.to_string()
    } else {
        format!(
            "{}{}.{:0w$}",
            if minor < 0 { "-" } else { "" },
            (minor / div).abs(),
            (minor % div).abs(),
            w = digits as usize
        )
    }
}

/// Stops spreadsheet apps treating text as a formula.
fn safe_cell(v: &str) -> String {
    if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{v}")
    } else {
        v.to_string()
    }
}

fn csv(r: &Report, title: &str) -> String {
    let q = |v: &str| format!("\"{}\"", safe_cell(v).replace('"', "\"\""));
    let mut out = format!("{}\n{} to {} ({})\n", q(title), r.from, r.to, r.currency);
    out.push_str("Group,Total,Transactions\n");
    for row in &r.rows {
        out.push_str(&format!(
            "{},{},{}\n",
            q(&row.label),
            plain(row.total_minor, r.minor_digits),
            row.count
        ));
    }
    out.push_str(&format!(
        "Total,{},\n",
        plain(r.total_minor, r.minor_digits)
    ));
    out
}

fn xlsx(r: &Report, title: &str) -> Result<Vec<u8>, String> {
    use rust_xlsxwriter::{Format, Workbook};
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    let bold = Format::new().set_bold();
    let num = Format::new().set_num_format("#,##0.00");
    ws.write_string_with_format(0, 0, title, &bold)
        .map_err(|e| e.to_string())?;
    ws.write_string(1, 0, format!("{} to {} ({})", r.from, r.to, r.currency))
        .map_err(|e| e.to_string())?;
    for (i, h) in ["Group", "Total", "Transactions"].iter().enumerate() {
        ws.write_string_with_format(3, i as u16, *h, &bold)
            .map_err(|e| e.to_string())?;
    }
    let div = 10f64.powi(r.minor_digits);
    for (i, row) in r.rows.iter().enumerate() {
        let n = 4 + i as u32;
        ws.write_string(n, 0, &row.label)
            .map_err(|e| e.to_string())?;
        ws.write_number_with_format(n, 1, row.total_minor as f64 / div, &num)
            .map_err(|e| e.to_string())?;
        ws.write_number(n, 2, row.count as f64)
            .map_err(|e| e.to_string())?;
    }
    let n = 4 + r.rows.len() as u32;
    ws.write_string_with_format(n, 0, "Total", &bold)
        .map_err(|e| e.to_string())?;
    ws.write_number_with_format(n, 1, r.total_minor as f64 / div, &num)
        .map_err(|e| e.to_string())?;
    ws.set_column_width(0, 36).map_err(|e| e.to_string())?;
    ws.set_column_width(1, 16).map_err(|e| e.to_string())?;
    ws.set_column_width(2, 14).map_err(|e| e.to_string())?;
    wb.save_to_buffer().map_err(|e| e.to_string())
}

/// A line of the PDF: text at the left, and columns that end at the same place on the right.
struct PdfLine {
    text: String,
    amount: String,
    count: String,
    big: bool,
}

/// How wide a figure is in Helvetica, in thousandths of its size.
fn figure_width(s: &str) -> usize {
    s.chars()
        .map(|c| match c {
            '.' | ',' | ' ' => 278,
            '-' => 333,
            _ => 556,
        })
        .sum()
}

/// A small dependency-free PDF: Helvetica on A4 pages. Characters that the font doesn't have print as "?".
fn pdf(lines: &[PdfLine]) -> Vec<u8> {
    const PER_PAGE: usize = 52;
    let esc = |l: &str| {
        l.chars()
            .map(|c| match c {
                '(' | ')' | '\\' => format!("\\{c}"),
                c if c.is_ascii() && !c.is_ascii_control() => c.to_string(),
                _ => "?".into(),
            })
            .collect::<String>()
    };
    let pages: Vec<&[PdfLine]> = if lines.is_empty() {
        vec![&[]]
    } else {
        lines.chunks(PER_PAGE).collect()
    };
    let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
    let mut offsets: Vec<usize> = vec![];
    let mut add = |out: &mut Vec<u8>, body: String| {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{}\nendobj\n", offsets.len(), body).bytes());
    };
    add(&mut out, "<< /Type /Catalog /Pages 2 0 R >>".into());
    let kids: String = (0..pages.len())
        .map(|i| format!("{} 0 R ", 4 + i * 2))
        .collect();
    add(
        &mut out,
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()),
    );
    add(
        &mut out,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    );
    for (i, page) in pages.iter().enumerate() {
        add(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", 5 + i * 2));
        let mut c = String::from("BT\n");
        let mut put = |x: f64, y: usize, size: usize, t: &str| {
            if !t.is_empty() {
                c.push_str(&format!(
                    "/F1 {size} Tf 1 0 0 1 {x:.1} {y} Tm ({}) Tj\n",
                    esc(t)
                ));
            }
        };
        for (n, l) in page.iter().enumerate() {
            let (y, size) = (790 - n * 14, if l.big { 15 } else { 11 });
            put(50.0, y, size, &l.text);
            for (end, t) in [(440.0, &l.amount), (545.0, &l.count)] {
                let wide = if t.chars().any(|c| c.is_alphabetic()) {
                    // Only the headings, which are short.
                    t.len() * 530
                } else {
                    figure_width(t)
                };
                put(end - wide as f64 * 11.0 / 1000.0, y, 11, t);
            }
        }
        c.push_str("ET");
        add(
            &mut out,
            format!("<< /Length {} >>\nstream\n{}\nendstream", c.len(), c),
        );
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).bytes());
    for o in &offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .bytes(),
    );
    out
}

fn text_lines(r: &Report, title: &str) -> Vec<PdfLine> {
    let line = |text: String, amount: String, count: String| PdfLine {
        text,
        amount,
        count,
        big: false,
    };
    let only = |t: String| line(t, String::new(), String::new());
    let day = |d: NaiveDate| d.format("%-d %b %Y").to_string();
    let mut v = vec![
        PdfLine {
            big: true,
            ..only(title.to_string())
        },
        only(String::new()),
        only(format!(
            "{} to {}, in {}",
            day(r.from),
            day(r.to),
            r.currency
        )),
        only(String::new()),
        line("Name".into(), "Amount".into(), "Transactions".into()),
    ];
    for row in &r.rows {
        v.push(line(
            row.label.chars().take(50).collect(),
            grouped(row.total_minor, r.minor_digits, &r.currency),
            row.count.to_string(),
        ));
    }
    v.push(only(String::new()));
    v.push(line(
        "Total".into(),
        grouped(r.total_minor, r.minor_digits, &r.currency),
        String::new(),
    ));
    v
}

/// The same for the text of an email.
fn plain_text(r: &Report, title: &str) -> String {
    let lines = text_lines(r, title);
    let row = |l: &PdfLine| {
        let end = format!("{}  {:>15}  {}", l.text, l.amount, l.count);
        end.trim_end().to_string()
    };
    lines.iter().map(row).collect::<Vec<_>>().join("\n")
}

/// "1,23,456.00" for rupees and "123,456.00" for others.
fn grouped(minor: i64, digits: i32, currency: &str) -> String {
    let p = plain(minor.abs(), digits);
    let (whole, cents) = p
        .split_once('.')
        .map_or((p.as_str(), None), |(w, c)| (w, Some(c)));
    let n = whole.len();
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        let left = n - i;
        let mark = if currency == "INR" {
            left == 3 || (left > 3 && left % 2 == 1)
        } else {
            left % 3 == 0
        };
        if i > 0 && mark {
            out.push(',');
        }
        out.push(c);
    }
    let sign = if minor < 0 { "-" } else { "" };
    match cents {
        Some(c) => format!("{sign}{out}.{c}"),
        None => format!("{sign}{out}"),
    }
}

#[derive(Deserialize)]
struct ExportReq {
    spec: Spec,
    format: String,
    title: Option<String>,
}

async fn export(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<ExportReq>,
) -> AppResult<Response> {
    let r = run_spec(&s, user.id, &b.spec).await?;
    let title = b
        .title
        .map(|t| t.trim().chars().take(80).collect::<String>())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            let what = if b.spec.kind == "income" {
                "Income"
            } else {
                "Spending"
            };
            format!("{what} by {}", b.spec.dimension)
        });
    let (ctype, ext, bytes): (&str, &str, Vec<u8>) = match b.format.as_str() {
        "csv" => (
            "text/csv; charset=utf-8",
            "csv",
            csv(&r, &title).into_bytes(),
        ),
        "xlsx" => (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "xlsx",
            xlsx(&r, &title).map_err(AppError::Internal)?,
        ),
        "pdf" => ("application/pdf", "pdf", pdf(&text_lines(&r, &title))),
        _ => {
            return Err(AppError::BadRequest(
                "format must be csv, xlsx or pdf".into(),
            ))
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, ctype.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"report.{ext}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

// ---------- Saved reports and schedules ----------

#[derive(Serialize, sqlx::FromRow)]
struct Saved {
    id: Uuid,
    name: String,
    spec: serde_json::Value,
    schedule: String,
    last_sent_on: Option<NaiveDate>,
}

#[derive(Deserialize)]
struct SaveReq {
    name: String,
    spec: Spec,
    schedule: Option<String>,
}

fn check_save(b: &SaveReq) -> AppResult<(String, String)> {
    let name = b.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(AppError::BadRequest(
            "Give the report a short name, up to 80 characters.".into(),
        ));
    }
    let schedule = b.schedule.clone().unwrap_or_else(|| "none".into());
    if !["none", "weekly", "monthly"].contains(&schedule.as_str()) {
        return Err(AppError::BadRequest(
            "schedule must be none, weekly or monthly".into(),
        ));
    }
    resolve_range(&b.spec, Utc::now().date_naive())?;
    Ok((name.to_string(), schedule))
}

async fn list_saved(State(s): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Saved>>> {
    Ok(Json(
        sqlx::query_as("SELECT id, name, spec, schedule, last_sent_on FROM saved_reports WHERE user_id = $1 ORDER BY created_at")
            .bind(user.id)
            .fetch_all(&s.db)
            .await?,
    ))
}

async fn create_saved(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<SaveReq>,
) -> AppResult<(StatusCode, Json<Saved>)> {
    let (name, schedule) = check_save(&b)?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM saved_reports WHERE user_id = $1")
        .bind(user.id)
        .fetch_one(&s.db)
        .await?;
    if n >= 50 {
        return Err(AppError::BadRequest(
            "You have 50 saved reports. Delete one to make room.".into(),
        ));
    }
    let row = sqlx::query_as(
        "INSERT INTO saved_reports (user_id, name, spec, schedule, last_sent_on) VALUES ($1,$2,$3,$4,CURRENT_DATE)
         RETURNING id, name, spec, schedule, last_sent_on",
    )
    .bind(user.id)
    .bind(name)
    .bind(serde_json::to_value(&b.spec).map_err(|e| AppError::Internal(e.to_string()))?)
    .bind(schedule)
    .fetch_one(&s.db)
    .await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_saved(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<SaveReq>,
) -> AppResult<Json<Saved>> {
    let (name, schedule) = check_save(&b)?;
    let row = sqlx::query_as(
        "UPDATE saved_reports SET name = $3, spec = $4, schedule = $5,
                last_sent_on = CASE WHEN schedule <> $5 THEN CURRENT_DATE ELSE last_sent_on END
         WHERE id = $1 AND user_id = $2 RETURNING id, name, spec, schedule, last_sent_on",
    )
    .bind(id)
    .bind(user.id)
    .bind(name)
    .bind(serde_json::to_value(&b.spec).map_err(|e| AppError::Internal(e.to_string()))?)
    .bind(schedule)
    .fetch_optional(&s.db)
    .await?;
    row.map(Json).ok_or(AppError::NotFound)
}

async fn delete_saved(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query("DELETE FROM saved_reports WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Reports whose email is due.
const DUE: &str = "FROM saved_reports r JOIN users u ON u.id = r.user_id
     WHERE r.schedule <> 'none' AND u.email_verified AND u.disabled_at IS NULL
       AND ((r.schedule = 'weekly' AND COALESCE(r.last_sent_on, '1970-01-01') <= CURRENT_DATE - 7)
         OR (r.schedule = 'monthly' AND COALESCE(r.last_sent_on, '1970-01-01') < date_trunc('month', CURRENT_DATE)::date))";

/// Adds a job for every saved report whose email is due.
pub async fn plan_reports(state: &AppState) -> AppResult<()> {
    if state.config.mail.is_none() {
        return Ok(());
    }
    sqlx::query(&format!(
        "INSERT INTO jobs (kind, user_id, payload, dedupe_key)
         SELECT 'report', r.user_id, jsonb_build_object('report', r.id), 'report:' || r.id {DUE}
         ON CONFLICT (dedupe_key) WHERE finished_at IS NULL DO NOTHING"
    ))
    .execute(&state.db)
    .await?;
    Ok(())
}

/// The job: mails one saved report, if it is still due.
pub async fn mail_report(state: &AppState, uid: Uuid, report: &str) -> JobResult {
    let (Some(mail), Ok(id)) = (state.config.mail.clone(), report.parse::<Uuid>()) else {
        return Ok(());
    };
    let due: Option<(String, serde_json::Value, String, String)> = sqlx::query_as(&format!(
        "SELECT r.name, r.spec, u.email, r.schedule {DUE} AND r.id = $1 AND r.user_id = $2"
    ))
    .bind(id)
    .bind(uid)
    .fetch_optional(&state.db)
    .await?;
    let Some((name, spec, email, schedule)) = due else {
        return Ok(());
    };
    // One that can't be read will never work: it counts as sent, so it isn't tried again until next time.
    if let Ok(mut spec) = serde_json::from_value::<Spec>(spec) {
        // A monthly email arrives in the first days of a month, when "this month" is nearly empty:
        // send the month that just finished instead.
        if schedule == "monthly" && spec.range == "this_month" {
            spec.range = "last_month".into();
        }
        match run_spec(state, uid, &spec).await {
            Ok(r) => {
                let body = format!("{}\n\nSent by Penny Pilot. Change or stop this email under Insights, Reports.\n", plain_text(&r, &name));
                mail.send_later(&email, &format!("Your report: {name}"), body)
                    .await?;
            }
            Err(e @ (AppError::Internal(_) | AppError::Busy)) => return Err(e.into()),
            Err(e) => tracing::error!("scheduled report failed: {e}"),
        }
    }
    sqlx::query("UPDATE saved_reports SET last_sent_on = CURRENT_DATE WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(())
}

// ---------- AI summaries (INS-6) ----------

struct AiConfig {
    base_url: String,
    api_key: Option<String>,
    model: String,
}

fn ai_config() -> Option<AiConfig> {
    let get = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    Some(AiConfig {
        base_url: get("AI_BASE_URL")?.trim_end_matches('/').to_string(),
        api_key: get("AI_API_KEY"),
        model: get("AI_MODEL")?,
    })
}

#[derive(Serialize)]
struct AiStatus {
    available: bool,
    enabled: bool,
    model: Option<String>,
    /// True when the endpoint is on this machine or a private network.
    local: bool,
    disclosure: &'static str,
}

const DISCLOSURE: &str = "When you ask for a summary, Penny Pilot sends totals for the last few months (income, spending, top categories, budget status) to the configured AI service. It never sends names, payees, notes, account numbers or individual transactions. Answers can be wrong, so check anything important.";

async fn ai_status(State(s): State<AppState>, user: AuthUser) -> AppResult<Json<AiStatus>> {
    let enabled: bool = sqlx::query_scalar("SELECT ai_enabled FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&s.db)
        .await?;
    let cfg = ai_config();
    Ok(Json(AiStatus {
        available: cfg.is_some(),
        enabled,
        local: cfg.as_ref().is_some_and(|c| {
            let h = c.base_url.split("//").nth(1).unwrap_or("");
            h.starts_with("localhost")
                || h.starts_with("127.")
                || h.starts_with("10.")
                || h.starts_with("192.168.")
                || h.starts_with("host.docker.internal")
        }),
        model: cfg.map(|c| c.model),
        disclosure: DISCLOSURE,
    }))
}

#[derive(Deserialize)]
struct AiConsent {
    enabled: bool,
}

async fn ai_consent(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<AiConsent>,
) -> AppResult<Json<serde_json::Value>> {
    if b.enabled && ai_config().is_none() {
        return Err(AppError::BadRequest(
            "AI summaries aren't set up on this server. The administrator needs to set AI_BASE_URL and AI_MODEL.".into(),
        ));
    }
    sqlx::query("UPDATE users SET ai_enabled = $2 WHERE id = $1")
        .bind(user.id)
        .bind(b.enabled)
        .execute(&s.db)
        .await?;
    Ok(Json(serde_json::json!({ "enabled": b.enabled })))
}

#[derive(Deserialize)]
struct AiAsk {
    question: Option<String>,
}

async fn ai_ask(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<AiAsk>,
) -> AppResult<Json<serde_json::Value>> {
    let cfg = ai_config()
        .ok_or_else(|| AppError::BadRequest("AI summaries aren't set up on this server.".into()))?;
    let enabled: bool = sqlx::query_scalar("SELECT ai_enabled FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&s.db)
        .await?;
    if !enabled {
        return Err(AppError::BadRequest(
            "Turn on AI summaries first. It's off until you opt in.".into(),
        ));
    }
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ai_usage WHERE user_id = $1 AND at > now() - interval '1 hour'",
    )
    .bind(user.id)
    .fetch_one(&s.db)
    .await?;
    if recent >= 20 {
        return Err(AppError::TooManyRequests);
    }
    let question = b
        .question
        .map(|q| q.trim().chars().take(500).collect::<String>())
        .filter(|q| !q.is_empty())
        .unwrap_or_else(|| "Summarise my last month in a few plain sentences and point out one thing worth acting on.".into());

    // Aggregates only: no payees, notes or individual transactions leave the server.
    let (today, _) = crate::insights::today_for(&s, user.id).await?;
    let first = today.with_day(1).unwrap_or(today);
    let mut months = vec![];
    for back in 0..3 {
        let mut m = first;
        for _ in 0..back {
            m = (m - Duration::days(1)).with_day(1).unwrap_or(m);
        }
        let sm = crate::summary::build(&s, user.id, m).await?;
        months.push(serde_json::json!({
            "month": sm.month, "currency": sm.base_currency,
            "income_minor": sm.income_minor, "expense_minor": sm.expense_minor,
            "savings_rate_pct": sm.savings_rate_pct,
            "top_categories": sm.top_categories.iter().map(|c| serde_json::json!({"name": c.name, "minor": c.total_minor})).collect::<Vec<_>>(),
            "budgets_total": sm.budgets_total, "budgets_over": sm.budgets_over,
        }));
    }
    let digits: i32 = sqlx::query_scalar(
        "SELECT c.minor_digits::int FROM users u JOIN currencies c ON c.code = u.base_currency WHERE u.id = $1",
    )
    .bind(user.id)
    .fetch_one(&s.db)
    .await?;
    let system = format!(
        "You are a careful personal-finance assistant inside a budgeting app. Answer only from the JSON the user provides. Amounts are in minor units (divide by 10^{digits}). Be concise, plain and kind; never invent numbers; say so if the data can't answer the question."
    );
    sqlx::query("INSERT INTO ai_usage (user_id) VALUES ($1)")
        .bind(user.id)
        .execute(&s.db)
        .await?;
    let mut req = s
        .http
        .post(format!("{}/chat/completions", cfg.base_url))
        .timeout(std::time::Duration::from_secs(60))
        .json(&serde_json::json!({
            "model": cfg.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": format!("My data (newest month first):\n{}\n\nQuestion: {question}", serde_json::Value::Array(months))}
            ],
            "temperature": 0.2,
        }));
    if let Some(k) = &cfg.api_key {
        req = req.bearer_auth(k);
    }
    let resp = breaker::send("the AI service", req).await.map_err(|e| {
        tracing::error!("AI request failed: {e}");
        AppError::BadRequest(
            "The AI service isn't answering right now. Try again in a minute.".into(),
        )
    })?;
    if !resp.status().is_success() {
        tracing::error!("AI service returned {}", resp.status());
        return Err(AppError::BadRequest(format!(
            "The AI service refused the request ({}). The administrator should check the model and key.",
            resp.status()
        )));
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|_| AppError::BadRequest("The AI service sent something unreadable.".into()))?;
    let answer = v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    if answer.is_empty() {
        return Err(AppError::BadRequest(
            "The AI service came back empty-handed. Try rephrasing.".into(),
        ));
    }
    Ok(Json(
        serde_json::json!({ "answer": answer, "model": cfg.model }),
    ))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/insights/anomalies", get(anomalies))
        .route("/reports/custom/run", post(run))
        .route("/reports/custom/export", post(export))
        .route("/reports/saved", get(list_saved).post(create_saved))
        .route(
            "/reports/saved/{id}",
            put(update_saved).delete(delete_saved),
        )
        .route("/ai/status", get(ai_status))
        .route("/ai/consent", post(ai_consent))
        .route("/ai/ask", post(ai_ask))
}
