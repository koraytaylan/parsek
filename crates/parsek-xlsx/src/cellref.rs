//! A1-style cell and range references.

/// Number of columns in a worksheet (`A` through `XFD`).
pub(crate) const MAX_COLUMNS: u32 = 16_384;
/// Number of rows in a worksheet.
pub(crate) const MAX_ROWS: u32 = 1_048_576;

/// Column letters for a 0-based column index (`0` → `A`, `27` → `AB`).
pub(crate) fn column_letter(index: u32) -> String {
    let mut letters = Vec::with_capacity(3);
    let mut n = index + 1;
    while n > 0 {
        let rem = (n - 1) % 26;
        letters.push(b'A' + u8::try_from(rem).unwrap_or(0));
        n = (n - 1) / 26;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

/// Parses column letters (case-insensitive) into a 0-based index; `None`
/// when empty, not letters, or beyond `XFD`.
pub(crate) fn parse_column(letters: &[u8]) -> Option<u32> {
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let mut n: u32 = 0;
    for &b in letters {
        if !b.is_ascii_alphabetic() {
            return None;
        }
        n = n * 26 + u32::from(b.to_ascii_uppercase() - b'A') + 1;
    }
    (n <= MAX_COLUMNS).then(|| n - 1)
}

/// Parses a 1-based row number in `1..=1048576`.
pub(crate) fn parse_row(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() || digits.len() > 7 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let row = digits.iter().fold(0u32, |n, &b| n * 10 + u32::from(b - b'0'));
    (1..=MAX_ROWS).contains(&row).then_some(row)
}

/// A cell position: 0-based column, 1-based row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellRef {
    pub(crate) col: u32,
    pub(crate) row: u32,
}

impl CellRef {
    /// Parses a plain reference such as `B12` (no `$` markers, no sheet).
    pub(crate) fn parse(text: &[u8]) -> Option<CellRef> {
        let split = text.iter().position(|b| !b.is_ascii_alphabetic())?;
        Some(CellRef { col: parse_column(&text[..split])?, row: parse_row(&text[split..])? })
    }
}

impl std::fmt::Display for CellRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", column_letter(self.col), self.row)
    }
}

/// A rectangular range of cells, inclusive on both ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) first: CellRef,
    pub(crate) last: CellRef,
}

impl Range {
    /// Parses `A1:D20` or a single cell `A1`; `$` markers are ignored.
    pub(crate) fn parse(text: &str) -> Option<Range> {
        let clean: Vec<u8> = text.bytes().filter(|&b| b != b'$').collect();
        let (a, b) = match clean.iter().position(|&b| b == b':') {
            Some(i) => (&clean[..i], &clean[i + 1..]),
            None => (&clean[..], &clean[..]),
        };
        let (a, b) = (CellRef::parse(a)?, CellRef::parse(b)?);
        Some(Range {
            first: CellRef { col: a.col.min(b.col), row: a.row.min(b.row) },
            last: CellRef { col: a.col.max(b.col), row: a.row.max(b.row) },
        })
    }

    /// Whether the two ranges share at least one cell.
    pub(crate) fn intersects(&self, other: &Range) -> bool {
        self.first.col <= other.last.col
            && other.first.col <= self.last.col
            && self.first.row <= other.last.row
            && other.first.row <= self.last.row
    }
}

impl std::fmt::Display for Range {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.first == self.last {
            write!(f, "{}", self.first)
        } else {
            write!(f, "{}:{}", self.first, self.last)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn columns_round_trip() {
        for (index, letters) in
            [(0, "A"), (25, "Z"), (26, "AA"), (701, "ZZ"), (702, "AAA"), (16_383, "XFD")]
        {
            assert_eq!(column_letter(index), letters);
            assert_eq!(parse_column(letters.as_bytes()), Some(index));
            assert_eq!(parse_column(letters.to_lowercase().as_bytes()), Some(index));
        }
        for index in 0..MAX_COLUMNS {
            assert_eq!(parse_column(column_letter(index).as_bytes()), Some(index));
        }
        assert_eq!(parse_column(b"XFE"), None);
        assert_eq!(parse_column(b"AAAA"), None);
        assert_eq!(parse_column(b""), None);
        assert_eq!(parse_column(b"A1"), None);
    }

    #[test]
    fn rows_and_cells() {
        assert_eq!(parse_row(b"1"), Some(1));
        assert_eq!(parse_row(b"1048576"), Some(MAX_ROWS));
        assert_eq!(parse_row(b"1048577"), None);
        assert_eq!(parse_row(b"0"), None);
        assert_eq!(parse_row(b"99999999"), None);
        assert_eq!(CellRef::parse(b"AB12"), Some(CellRef { col: 27, row: 12 }));
        assert_eq!(CellRef::parse(b"AB"), None);
        assert_eq!(CellRef::parse(b"12"), None);
        assert_eq!(CellRef::parse(b"A1B"), None);
        assert_eq!(CellRef { col: 2, row: 7 }.to_string(), "C7");
    }

    #[test]
    fn ranges() {
        let r = Range::parse("$B$2:A10").unwrap();
        assert_eq!(r.to_string(), "A2:B10");
        assert_eq!(Range::parse("C3").unwrap().to_string(), "C3");
        assert!(Range::parse("A1:").is_none());
        assert!(Range::parse("A:A").is_none());
        assert!(r.intersects(&Range::parse("B10:C11").unwrap()));
        assert!(!r.intersects(&Range::parse("C1:C11").unwrap()));
    }
}
