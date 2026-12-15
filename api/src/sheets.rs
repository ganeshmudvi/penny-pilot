//! Other statement file shapes that become the same rows the CSV pipeline reads:
//! fixed-width text statements (HDFC's "TXT" download) and Excel workbooks (.xls and .xlsx).

use calamine::{open_workbook_auto_from_rs, Data, Reader};

/// Dash lines such as `--------  -------------  ------` mark the columns of a fixed-width statement.
fn dash_spans(line: &str) -> Vec<(usize, usize)> {
    let mut spans = vec![];
    let mut start = None;
    let chars: Vec<char> = line.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        match (c, start) {
            ('-', None) => start = Some(i),
            ('-', Some(_)) => {}
            (_, Some(s)) => {
                spans.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        spans.push((s, chars.len()));
    }
    spans
}

fn is_dash_row(line: &str) -> bool {
    let t = line.trim();
    t.len() > 20 && t.chars().all(|c| c == '-' || c == ' ') && dash_spans(line).len() >= 4
}

fn cell(chars: &[char], (a, b): (usize, usize)) -> String {
    if a >= chars.len() {
        return String::new();
    }
    chars[a..b.min(chars.len())]
        .iter()
        .collect::<String>()
        .trim()
        .to_string()
}

fn looks_like_date(s: &str) -> bool {
    let p: Vec<&str> = s.split(['/', '-', '.']).collect();
    p.len() == 3
        && p.iter()
            .all(|x| !x.is_empty() && x.len() <= 4 && x.chars().all(|c| c.is_ascii_digit()))
}

/// Reads a fixed-width statement whose columns are marked by dash lines. Returns None for anything else.
pub fn fixed_width_rows(text: &str) -> Option<Vec<Vec<String>>> {
    let lines: Vec<&str> = text.lines().collect();
    let first = lines.iter().position(|l| is_dash_row(l))?;
    let spans = dash_spans(lines[first]);
    // The header sits between two dash lines. Its words are split on runs of spaces or tabs.
    let header_line = lines.get(first + 1)?;
    let names: Vec<String> = header_line
        .replace('\t', "  ")
        .split("  ")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if names.len() != spans.len() {
        return None;
    }
    let mut out = vec![names];
    let mut in_table = false;
    for l in &lines[first + 1..] {
        if is_dash_row(l) {
            // A page break repeats the dash and header lines; the next dash line after a header opens the table.
            in_table = true;
            continue;
        }
        let chars: Vec<char> = l.chars().collect();
        if chars.iter().all(|c| c.is_whitespace()) || !in_table {
            continue;
        }
        let cells: Vec<String> = spans.iter().map(|s| cell(&chars, *s)).collect();
        if looks_like_date(&cells[0]) {
            out.push(cells);
        } else if cells[0].is_empty()
            && !cells[1].is_empty()
            && cells[2..].iter().all(|c| c.is_empty())
        {
            // Wrapped narration continues on the next line with every other column blank.
            if let Some(last) = out.last_mut() {
                if out_len_ok(last) {
                    last[1].push_str(&cells[1]);
                }
            }
        } else if !cells[0].is_empty() {
            // Headers, page footers and the closing summary: the table is over until the next dash line.
            in_table = false;
        }
    }
    (out.len() > 1).then_some(out)
}

fn out_len_ok(row: &[String]) -> bool {
    row.len() > 1
}

fn cell_text(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.trim().to_string(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{f:.0}")
            } else {
                format!("{f:.2}")
            }
        }
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => dt
            .as_datetime()
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        Data::Error(_) => String::new(),
    }
}

const MAX_UNCOMPRESSED: u64 = 200 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 5_000;

/// Looks at an .xlsx (zip) central directory without unpacking it and refuses archives that would expand absurdly.
/// Legacy .xls (OLE) files are not zips and pass straight through.
pub fn check_xlsx_size(bytes: &[u8]) -> Result<(), &'static str> {
    const TOO_BIG: &str = "That workbook expands to far more data than a bank statement should hold, so it was not opened. Download a shorter date range, or use CSV.";
    if !bytes.starts_with(b"PK\x03\x04") {
        return Ok(());
    }
    let u16_at = |i: usize| {
        bytes
            .get(i..i + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |i: usize| {
        bytes
            .get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    // End-of-central-directory record: last 22..65557 bytes.
    let lo = bytes.len().saturating_sub(22 + 65535);
    let eocd = (lo..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes[i..].starts_with(b"PK\x05\x06"))
        .ok_or("That Excel file looks damaged, so it was not opened.")?;
    let entries = u16_at(eocd + 10).ok_or(TOO_BIG)? as usize;
    let cd_size = u32_at(eocd + 12).ok_or(TOO_BIG)?;
    let cd_off = u32_at(eocd + 16).ok_or(TOO_BIG)?;
    if entries == 0xFFFF
        || cd_size == 0xFFFF_FFFF
        || cd_off == 0xFFFF_FFFF
        || entries > MAX_ZIP_ENTRIES
    {
        return Err(TOO_BIG);
    }
    let mut pos = cd_off as usize;
    let mut total: u64 = 0;
    for _ in 0..entries {
        if bytes.get(pos..pos + 4) != Some(b"PK\x01\x02") {
            return Err("That Excel file looks damaged, so it was not opened.");
        }
        let size = u32_at(pos + 24).ok_or(TOO_BIG)?;
        if size == 0xFFFF_FFFF {
            return Err(TOO_BIG);
        }
        total += size as u64;
        if total > MAX_UNCOMPRESSED {
            return Err(TOO_BIG);
        }
        let n = u16_at(pos + 28).ok_or(TOO_BIG)? as usize;
        let m = u16_at(pos + 30).ok_or(TOO_BIG)? as usize;
        let k = u16_at(pos + 32).ok_or(TOO_BIG)? as usize;
        pos += 46 + n + m + k;
    }
    Ok(())
}

/// First worksheet with data, as text rows. `None` when the bytes aren't a workbook we can open.
pub fn excel_rows(bytes: &[u8], max_rows: usize) -> Option<Vec<Vec<String>>> {
    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes.to_vec())).ok()?;
    let mut best: Vec<Vec<String>> = vec![];
    for name in wb.sheet_names() {
        let Ok(range) = wb.worksheet_range(&name) else {
            continue;
        };
        let rows: Vec<Vec<String>> = range
            .rows()
            .take(max_rows)
            .map(|r| r.iter().map(cell_text).collect::<Vec<_>>())
            .filter(|r| r.iter().any(|c| !c.is_empty()))
            .collect();
        if rows.len() > best.len() {
            best = rows;
        }
    }
    (!best.is_empty()).then_some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_width_statement_with_wrapped_narration_and_page_breaks() {
        let dash = "--------  ----------------------------------------  ----------------  --------  ------------------  ------------------  ------------------";
        let t = [
            "HDFC BANK Ltd.   Page No .:   1",
            dash,
            "Date      Narration\t\t\t    Chq./Ref.No.      Value Dt  Withdrawal Amt.        Deposit Amt.     Closing Balance",
            dash,
            "",
            "01/09/26  UPI-UBER INDIA SYSTEMS P-UBERINDIASYSTEM  0000624414815809  01/09/26             385.23                             231,167.55   ",
            "          187204.RZP@RXAIRTEL-AIRP0000011-62441481                                                                                          ",
            "10/09/26  UPI-APPLE MEDIA                           0000104026660349  10/09/26                                195.00          196,973.55   ",
            dash,
            "STATEMENT SUMMARY  :-",
        ]
        .join("\n");
        let t = t.as_str();
        let r = fixed_width_rows(t).expect("recognised");
        assert_eq!(r[0][1], "Narration");
        assert_eq!(r[0][5], "Deposit Amt.");
        assert_eq!(r.len(), 3);
        assert_eq!(r[1][0], "01/09/26");
        assert!(r[1][1].ends_with("187204.RZP@RXAIRTEL-AIRP0000011-62441481"));
        assert_eq!(r[1][4], "385.23");
        assert_eq!(r[2][5], "195.00");
    }

    fn fake_zip(entry_sizes: &[u32]) -> Vec<u8> {
        let mut cd = vec![];
        for sz in entry_sizes {
            let mut h = vec![0u8; 46];
            h[..4].copy_from_slice(b"PK\x01\x02");
            h[24..28].copy_from_slice(&sz.to_le_bytes());
            cd.extend(h);
        }
        let mut z = b"PK\x03\x04".to_vec();
        let off = z.len() as u32;
        z.extend(&cd);
        let mut e = vec![0u8; 22];
        e[..4].copy_from_slice(b"PK\x05\x06");
        e[10..12].copy_from_slice(&(entry_sizes.len() as u16).to_le_bytes());
        e[12..16].copy_from_slice(&(cd.len() as u32).to_le_bytes());
        e[16..20].copy_from_slice(&off.to_le_bytes());
        z.extend(e);
        z
    }

    #[test]
    fn zip_bombs_are_refused() {
        assert!(check_xlsx_size(&fake_zip(&[1000, 2000])).is_ok());
        assert!(check_xlsx_size(&fake_zip(&[150_000_000, 100_000_000])).is_err());
        assert!(check_xlsx_size(&fake_zip(&vec![10; 6000])).is_err());
        assert!(check_xlsx_size(&[0xD0, 0xCF, 0x11, 0xE0]).is_ok());
    }

    #[test]
    fn plain_csv_is_not_mistaken_for_fixed_width() {
        assert!(fixed_width_rows("Date,Description,Amount\n01/01/2026,Coffee,-4.50\n").is_none());
    }
}
