use serde::{Deserialize, Serialize};
use std::fmt;

/// Zero-based cell coordinate inside a sheet (A1 => col: 0, row: 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CellAddr {
    pub col: u32,
    pub row: u32,
}

impl CellAddr {
    pub const fn new(col: u32, row: u32) -> Self {
        Self { col, row }
    }

    pub fn to_a1(&self) -> String {
        format!("{}{}", format_col(self.col), self.row + 1)
    }

    pub fn from_a1(s: &str) -> Option<Self> {
        parse_cell_ref(s).map(|r| r.addr)
    }
}

impl fmt::Display for CellAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_a1())
    }
}

/// Qualified cell address across a workbook.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SheetCellAddr {
    pub sheet: String,
    pub addr: CellAddr,
}

impl SheetCellAddr {
    pub fn new(sheet: impl Into<String>, col: u32, row: u32) -> Self {
        Self {
            sheet: sheet.into(),
            addr: CellAddr::new(col, row),
        }
    }

    pub fn format_ref(&self) -> String {
        if needs_quoting(&self.sheet) {
            format!("'{}'!{}", self.sheet.replace('\'', "''"), self.addr.to_a1())
        } else {
            format!("{}!{}", self.sheet, self.addr.to_a1())
        }
    }
}

impl fmt::Display for SheetCellAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_ref())
    }
}

/// Parsed cell reference from a formula (may include `$` anchors and optional sheet name).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CellRef {
    pub sheet: Option<String>,
    pub addr: CellAddr,
    pub abs_col: bool,
    pub abs_row: bool,
}

/// Parsed rectangular range reference (e.g. `A1:B10` or `'Q1 Revenue'!$A$1:C5`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RangeRef {
    pub sheet: Option<String>,
    pub start: CellAddr,
    pub end: CellAddr,
}

impl RangeRef {
    pub fn normalized(&self) -> (CellAddr, CellAddr) {
        let min_col = self.start.col.min(self.end.col);
        let max_col = self.start.col.max(self.end.col);
        let min_row = self.start.row.min(self.end.row);
        let max_row = self.start.row.max(self.end.row);
        (
            CellAddr::new(min_col, min_row),
            CellAddr::new(max_col, max_row),
        )
    }
}

/// Convert 0-based column index to Excel column letters (0 => "A", 25 => "Z", 26 => "AA").
pub fn format_col(mut col: u32) -> String {
    let mut chars = Vec::new();
    loop {
        let rem = (col % 26) as u8;
        chars.push((b'A' + rem) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

/// Parse Excel column letters (case-insensitive) to 0-based column index.
/// Max Excel column is XFD (16383).
pub fn parse_col(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 3 {
        return None;
    }
    let mut col: u32 = 0;
    for b in s.bytes() {
        let upper = b.to_ascii_uppercase();
        if !upper.is_ascii_uppercase() {
            return None;
        }
        col = col
            .checked_mul(26)?
            .checked_add((upper - b'A') as u32 + 1)?;
    }
    let zero_based = col.checked_sub(1)?;
    if zero_based <= 16_383 {
        Some(zero_based)
    } else {
        None
    }
}

/// Parse a local cell reference like `A1`, `$A$1`, `BC123`.
pub fn parse_cell_ref(s: &str) -> Option<CellRef> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let abs_col = if bytes.get(i) == Some(&b'$') {
        i += 1;
        true
    } else {
        false
    };
    let col_start = i;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    let col_str = &s[col_start..i];
    let col = parse_col(col_str)?;

    let abs_row = if bytes.get(i) == Some(&b'$') {
        i += 1;
        true
    } else {
        false
    };
    let row_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i != bytes.len() || row_start == i {
        return None;
    }
    let row_1based: u32 = s[row_start..i].parse().ok()?;
    if row_1based == 0 || row_1based > 1_048_576 {
        return None;
    }
    Some(CellRef {
        sheet: None,
        addr: CellAddr::new(col, row_1based - 1),
        abs_col,
        abs_row,
    })
}

/// Parse a qualified or unqualified cell reference like `Sheet1!A1` or `'Q1 Revenue'!$B$2`.
pub fn parse_qualified_cell_ref(s: &str) -> Option<(Option<String>, CellAddr)> {
    let trimmed = s.trim();
    if let Some(bang) = find_sheet_bang(trimmed) {
        let raw_sheet = &trimmed[..bang];
        let sheet = unquote_sheet_name(raw_sheet)?;
        let cell = parse_cell_ref(&trimmed[bang + 1..])?;
        Some((Some(sheet), cell.addr))
    } else {
        let cell = parse_cell_ref(trimmed)?;
        Some((None, cell.addr))
    }
}

fn find_sheet_bang(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() == Some(&b'\'') {
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                if bytes.get(i + 1) == Some(&b'!') {
                    return Some(i + 1);
                }
                return None;
            }
            i += 1;
        }
        None
    } else {
        s.find('!')
    }
}

fn unquote_sheet_name(raw: &str) -> Option<String> {
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        Some(raw[1..raw.len() - 1].replace("''", "'"))
    } else if !raw.is_empty() {
        Some(raw.to_string())
    } else {
        None
    }
}

fn needs_quoting(sheet: &str) -> bool {
    sheet.is_empty()
        || !sheet.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || sheet.chars().next().is_some_and(|c| c.is_ascii_digit())
}
