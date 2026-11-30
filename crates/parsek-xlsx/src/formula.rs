//! Formula text analysis: shifting relative A1 references.
//!
//! When a computed column is extended to a new row, its formula must behave
//! as if Excel had filled it down: every *relative* row (and, for shared
//! formula followers, column) reference moves by the offset between the
//! source and the destination cell, while `$`-anchored parts stay put.
//!
//! The scanner below is a small tokenizer for the formula grammar as stored
//! in `SpreadsheetML` (A1 style, no leading `=`). It recognises exactly what can
//! carry a reference and copies everything else verbatim:
//!
//! * string literals (`"a""b"`) are opaque;
//! * quoted sheet names (`'My Sheet'!A1`) and unquoted ones (`Data!A1`) are
//!   copied, the reference after `!` is shifted like any other;
//! * bracketed text — structured references (`Table1[[#This Row],[Net]]`)
//!   and external-workbook indices (`[1]Sheet1!A1`) — is opaque, with `'`
//!   escapes inside structured references honoured;
//! * identifiers followed by `(` are function names, others that do not look
//!   like references are defined names;
//! * cell references (`B7`, `$B$7`), whole-column ranges (`C:C`) and
//!   whole-row ranges (`3:5`) are shifted;
//! * error literals (`#REF!`, `#N/A`) are copied.
//!
//! A reference shifted outside the sheet becomes `#REF!`, as in Excel.

use crate::cellref::{MAX_COLUMNS, MAX_ROWS, column_letter, parse_column, parse_row};

/// The offset by which relative references move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shift {
    pub(crate) rows: i64,
    pub(crate) cols: i64,
}

const ERROR_LITERALS: [&str; 17] = [
    "#NULL!",
    "#DIV/0!",
    "#VALUE!",
    "#REF!",
    "#NAME?",
    "#NUM!",
    "#N/A",
    "#GETTING_DATA",
    "#SPILL!",
    "#CALC!",
    "#FIELD!",
    "#BLOCKED!",
    "#UNKNOWN!",
    "#CONNECT!",
    "#BUSY!",
    "#EXTERNAL!",
    "#PYTHON!",
];

/// One reference found in a formula, as reported by [`references`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reference {
    /// Whether the reference names a row (`A1`, `3:5`), as opposed to a
    /// whole column (`C:C`).
    pub(crate) has_row: bool,
    /// Whether the row part is relative (no `$`).
    pub(crate) relative_row: bool,
    /// Whether the reference is qualified with a sheet name.
    pub(crate) qualified: bool,
}

/// Returns `formula` with relative references moved by `shift`.
pub(crate) fn shift(formula: &str, shift: Shift) -> String {
    let mut out = String::with_capacity(formula.len() + 8);
    scan(formula, |piece| match piece {
        Piece::Verbatim(text) => out.push_str(text),
        Piece::Cell(cell) => cell.shifted(shift, &mut out),
        Piece::Columns(a, b) => match (a.shift_col(shift), b.shift_col(shift)) {
            (Some(a), Some(b)) => {
                out.push_str(&a);
                out.push(':');
                out.push_str(&b);
            }
            _ => out.push_str("#REF!"),
        },
        Piece::Rows(a, b) => match (a.shift_row(shift), b.shift_row(shift)) {
            (Some(a), Some(b)) => {
                out.push_str(&a);
                out.push(':');
                out.push_str(&b);
            }
            _ => out.push_str("#REF!"),
        },
        Piece::Name => {}
    });
    out
}

/// Lists the references in `formula`.
pub(crate) fn references(formula: &str) -> Vec<Reference> {
    let mut refs = Vec::new();
    let mut qualified = false;
    scan(formula, |piece| match piece {
        Piece::Verbatim(text) => qualified = text.ends_with('!'),
        Piece::Cell(cell) => {
            refs.push(Reference { has_row: true, relative_row: !cell.row.absolute, qualified });
            qualified = false;
        }
        Piece::Columns(..) => {
            refs.push(Reference { has_row: false, relative_row: false, qualified });
            qualified = false;
        }
        Piece::Rows(a, b) => {
            let relative_row = !a.absolute || !b.absolute;
            refs.push(Reference { has_row: true, relative_row, qualified });
            qualified = false;
        }
        Piece::Name => {}
    });
    refs
}

/// Whether a formula refers to anything at all — a cell, range, defined
/// name or table. Formulas that do not (`=100+20`, `=12.5*3`) are constant
/// expressions: users type amounts like that, and their cell holds a value
/// rather than a computation to replicate.
pub(crate) fn has_references(formula: &str) -> bool {
    let mut found = false;
    scan(formula, |piece| found |= !matches!(piece, Piece::Verbatim(_)));
    found
}

/// Which sheet a reference is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Qualifier {
    /// No sheet name: the sheet the formula lives on.
    Local,
    /// One named sheet of this workbook.
    Sheet(String),
    /// A 3-D reference over several sheets (`Jan:Dec!A1`).
    Several,
    /// A sheet of another workbook (`[1]Sheet1!A1`).
    External,
}

/// The extent of one reference: rows and columns covered (`None` meaning
/// all of them, as in `C:C` or `3:5`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Extent {
    pub(crate) sheet: Qualifier,
    pub(crate) rows: Option<(u32, u32)>,
    pub(crate) cols: Option<(u32, u32)>,
}

/// Lists the A1 references of a formula with their sheet and extent;
/// `A1:B5` is one extent.
pub(crate) fn extents(formula: &str) -> Vec<Extent> {
    let mut out: Vec<Extent> = Vec::new();
    let mut sheet = Qualifier::Local;
    // Whether the last piece was a cell followed by exactly `:`.
    let mut open_range = false;
    let mut last_was_cell = false;
    scan(formula, |piece| match piece {
        Piece::Verbatim(text) => {
            open_range = last_was_cell && text == ":";
            last_was_cell = false;
            sheet = qualifier(text);
        }
        Piece::Cell(cell) => {
            let (row, col) = (cell.row.value, cell.col.value);
            match out.last_mut().filter(|_| open_range) {
                Some(range) => {
                    if let (Some(rows), Some(cols)) = (range.rows.as_mut(), range.cols.as_mut()) {
                        *rows = (rows.0.min(row), rows.1.max(row));
                        *cols = (cols.0.min(col), cols.1.max(col));
                    }
                }
                None => out.push(Extent {
                    sheet: std::mem::replace(&mut sheet, Qualifier::Local),
                    rows: Some((row, row)),
                    cols: Some((col, col)),
                }),
            }
            open_range = false;
            last_was_cell = true;
        }
        Piece::Columns(a, b) => {
            let cols = (a.value.min(b.value), a.value.max(b.value));
            let sheet = std::mem::replace(&mut sheet, Qualifier::Local);
            out.push(Extent { sheet, rows: None, cols: Some(cols) });
            last_was_cell = false;
        }
        Piece::Rows(a, b) => {
            let rows = (a.value.min(b.value), a.value.max(b.value));
            let sheet = std::mem::replace(&mut sheet, Qualifier::Local);
            out.push(Extent { sheet, rows: Some(rows), cols: None });
            last_was_cell = false;
        }
        Piece::Name => last_was_cell = false,
    });
    out
}

/// The sheet qualifier at the end of verbatim text (`… 'My Sheet'!`,
/// `… Data!`, `… Jan:Dec!`, `… [1]Data!`), or `Local`.
fn qualifier(text: &str) -> Qualifier {
    let Some(head) = text.strip_suffix('!') else { return Qualifier::Local };
    let (prefix, name) = if head.ends_with('\'') {
        // Find where the final quoted token starts.
        let bytes = head.as_bytes();
        let (mut i, mut start) = (0, 0);
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    start = i;
                    i = skip_quoted(bytes, i, b'\'');
                }
                b'"' => i = skip_quoted(bytes, i, b'"'),
                _ => i += 1,
            }
        }
        let inner = head.get(start + 1..head.len() - 1).unwrap_or_default();
        (&head[..start], inner.replace("''", "'"))
    } else {
        let start = head
            .char_indices()
            .rev()
            .find(|&(_, c)| !(is_word_char(c) || c == ':'))
            .map_or(0, |(i, c)| i + c.len_utf8());
        (&head[..start], head[start..].to_owned())
    };
    if prefix.ends_with(']') || name.starts_with('[') {
        Qualifier::External
    } else if name.contains(':') {
        Qualifier::Several
    } else {
        Qualifier::Sheet(name)
    }
}

/// Whether `formula` aggregates a block of rows strictly above `row` on the
/// same sheet (`SUM(C2:C9)` in row 10, `SUM(2:9)`), the signature of a
/// totals row. Single-cell and other-sheet references do not count.
pub(crate) fn aggregates_above(formula: &str, row: u32) -> bool {
    extents(formula).iter().any(|e| {
        e.sheet == Qualifier::Local && e.rows.is_some_and(|(low, high)| low < high && high < row)
    })
}

/// An anchored or relative coordinate (a column index or a row number).
#[derive(Clone, Copy, Debug)]
struct Coord {
    absolute: bool,
    value: u32,
}

impl Coord {
    fn moved(self, by: i64, max: u32, min: u32) -> Option<u32> {
        if self.absolute {
            return Some(self.value);
        }
        let moved = i64::from(self.value) + by;
        u32::try_from(moved).ok().filter(|v| (min..=max).contains(v))
    }

    fn shift_col(self, shift: Shift) -> Option<String> {
        let col = self.moved(shift.cols, MAX_COLUMNS - 1, 0)?;
        Some(format!("{}{}", if self.absolute { "$" } else { "" }, column_letter(col)))
    }

    fn shift_row(self, shift: Shift) -> Option<String> {
        let row = self.moved(shift.rows, MAX_ROWS, 1)?;
        Some(format!("{}{row}", if self.absolute { "$" } else { "" }))
    }
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    col: Coord,
    row: Coord,
}

impl Cell {
    fn shifted(self, shift: Shift, out: &mut String) {
        match (self.col.shift_col(shift), self.row.shift_row(shift)) {
            (Some(col), Some(row)) => {
                out.push_str(&col);
                out.push_str(&row);
            }
            _ => out.push_str("#REF!"),
        }
    }
}

enum Piece<'a> {
    Verbatim(&'a str),
    Cell(Cell),
    Columns(Coord, Coord),
    Rows(Coord, Coord),
    /// A zero-width marker before a defined name or a bracketed
    /// (structured or external) reference; its text follows as verbatim.
    Name,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | '\\' | '?')
}

/// Splits `word` (`$AB$12`, `ab`, `$3`) into its `$` marker and body.
fn anchor(word: &str) -> (bool, &str) {
    match word.strip_prefix('$') {
        Some(rest) => (true, rest),
        None => (false, word),
    }
}

fn as_column(word: &str) -> Option<Coord> {
    let (absolute, body) = anchor(word);
    Some(Coord { absolute, value: parse_column(body.as_bytes())? })
}

fn as_row(word: &str) -> Option<Coord> {
    let (absolute, body) = anchor(word);
    Some(Coord { absolute, value: parse_row(body.as_bytes())? })
}

fn as_cell(word: &str) -> Option<Cell> {
    let (col_abs, body) = anchor(word);
    let split = body.find(|c: char| c == '$' || c.is_ascii_digit())?;
    let (letters, rest) = body.split_at(split);
    let col = Coord { absolute: col_abs, value: parse_column(letters.as_bytes())? };
    Some(Cell { col, row: as_row(rest)? })
}

/// Tokenizes `formula`, reporting each piece in order; the concatenation of
/// all verbatim pieces and (unshifted) references is the original text.
fn scan<'a>(formula: &'a str, mut emit: impl FnMut(Piece<'a>)) {
    let bytes = formula.as_bytes();
    let mut i = 0;
    let mut verbatim_from = 0;
    macro_rules! flush {
        ($to:expr) => {
            if verbatim_from < $to {
                emit(Piece::Verbatim(&formula[verbatim_from..$to]));
            }
        };
    }
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_quoted(bytes, i, b'"'),
            b'\'' => i = skip_quoted(bytes, i, b'\''),
            b'[' => {
                flush!(i);
                verbatim_from = i;
                emit(Piece::Name);
                i = skip_bracket(bytes, i);
            }
            b'#' => {
                let rest = &formula[i..];
                let literal = ERROR_LITERALS
                    .iter()
                    .find(|e| rest.get(..e.len()).is_some_and(|head| head.eq_ignore_ascii_case(e)));
                i += literal.map_or(1, |e| e.len());
            }
            _ => {
                let Some(c) = formula[i..].chars().next() else { break };
                if !is_word_char(c) {
                    i += c.len_utf8();
                    continue;
                }
                let start = i;
                let end = formula[start..]
                    .find(|c| !is_word_char(c))
                    .map_or(formula.len(), |n| start + n);
                let word = &formula[start..end];
                let next = bytes.get(end).copied();
                let preceded_by_name = start > 0 && is_word_char_before(formula, start);
                i = end;
                if preceded_by_name || next == Some(b'(') || next == Some(b'!') {
                    continue;
                }
                if next == Some(b':')
                    && let Some((range_end, piece)) = whole_range(formula, word, end)
                {
                    flush!(start);
                    emit(piece);
                    verbatim_from = range_end;
                    i = range_end;
                    continue;
                }
                if let Some(cell) = as_cell(word) {
                    flush!(start);
                    emit(Piece::Cell(cell));
                    verbatim_from = end;
                } else if is_name(word) {
                    flush!(start);
                    verbatim_from = start;
                    emit(Piece::Name);
                }
            }
        }
    }
    flush!(bytes.len());
}

/// Whether a word that is neither a reference nor a function call names
/// something (a defined name, a table): not a number, not a boolean.
fn is_name(word: &str) -> bool {
    let first = word.chars().next();
    !first.is_some_and(|c| c.is_ascii_digit() || c == '.')
        && !word.eq_ignore_ascii_case("TRUE")
        && !word.eq_ignore_ascii_case("FALSE")
}

/// Whether the character before byte `at` continues a word (so the word
/// starting at `at` is not a token start, e.g. after a `.` in a name).
fn is_word_char_before(formula: &str, at: usize) -> bool {
    formula[..at].chars().next_back().is_some_and(is_word_char)
}

/// Recognises `C:E` and `3:5` starting with `first` (ending at `colon`).
fn whole_range<'a>(formula: &'a str, first: &str, colon: usize) -> Option<(usize, Piece<'a>)> {
    let start = colon + 1;
    let end = formula[start..].find(|c| !is_word_char(c)).map_or(formula.len(), |n| start + n);
    let second = &formula[start..end];
    if formula.as_bytes().get(end) == Some(&b'!') || formula.as_bytes().get(end) == Some(&b'(') {
        return None;
    }
    if let (Some(a), Some(b)) = (as_column(first), as_column(second)) {
        return Some((end, Piece::Columns(a, b)));
    }
    if let (Some(a), Some(b)) = (as_row(first), as_row(second)) {
        return Some((end, Piece::Rows(a, b)));
    }
    None
}

/// Skips a `quote`-delimited run starting at `start` (doubled quotes escape);
/// returns the index after the closing quote, or the end of input.
fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// Skips a (possibly nested) bracketed run; `'` escapes the next character.
fn skip_bracket(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWN_3: Shift = Shift { rows: 3, cols: 0 };

    #[test]
    fn shifts_like_fill_down() {
        let cases = [
            ("B2*C2", "B5*C5"),
            ("$B$2*C2", "$B$2*C5"),
            ("B$2+$B2", "B$2+$B5"),
            ("SUM(A1:B2)", "SUM(A4:B5)"),
            ("SUM($A$1:A2)", "SUM($A$1:A5)"),
            ("SUM(C:C)", "SUM(C:C)"),
            ("SUM($C:D)", "SUM($C:D)"),
            ("SUM(2:2)", "SUM(5:5)"),
            ("SUM($2:3)", "SUM($2:6)"),
            ("Data!A1+'My Sheet'!B$2", "Data!A4+'My Sheet'!B$2"),
            ("'It''s'!A1", "'It''s'!A4"),
            ("[1]Sheet1!A1", "[1]Sheet1!A4"),
            ("\"A1\"&A1", "\"A1\"&A4"),
            ("\"say \"\"B2\"\"\"&B2", "\"say \"\"B2\"\"\"&B5"),
            ("Table1[[#This Row],[Net]]*1.2", "Table1[[#This Row],[Net]]*1.2"),
            ("Table1[[#This Row],['[Odd']]]+A1", "Table1[[#This Row],['[Odd']]]+A4"),
            ("LOG10(A1)", "LOG10(A4)"),
            ("_xlfn.XLOOKUP(A2,B:B,C:C)", "_xlfn.XLOOKUP(A5,B:B,C:C)"),
            ("IF(ISERROR(A1),#N/A,A1)", "IF(ISERROR(A4),#N/A,A4)"),
            ("#REF!+A1", "#REF!+A4"),
            ("TaxRate*A1", "TaxRate*A4"),
            ("my.name1+A1", "my.name1+A4"),
            ("TRUE", "TRUE"),
            ("1E+5+A1", "1E+5+A4"),
            ("{1,2;3,4}", "{1,2;3,4}"),
            ("A1#", "A4#"),
            ("Données!A1", "Données!A4"),
            ("XFE1+A1", "XFE1+A4"),
            ("A1048575", "#REF!"),
            ("A1048573", "A1048576"),
            ("", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(shift(input, DOWN_3), expected, "{input}");
        }
    }

    #[test]
    fn shifts_columns_for_shared_followers() {
        let right_down = Shift { rows: 1, cols: 2 };
        assert_eq!(shift("A1+$A1+A$1+C:C", right_down), "C2+$A2+C$1+E:E");
        assert_eq!(shift("XFD1", right_down), "#REF!");
    }

    #[test]
    fn identity_and_unterminated_input() {
        for input in ["\"open", "'open", "[open", "Table1[[#All],[A]", "#", "SUM(", "A1:", ":"] {
            assert_eq!(shift(input, Shift { rows: 0, cols: 0 }), input);
        }
    }

    #[test]
    fn recognises_aggregates_above() {
        assert!(aggregates_above("SUM(C2:C9)", 10));
        assert!(aggregates_above("SUBTOTAL(9,$C$2:$C$9)/2", 12));
        assert!(aggregates_above("SUM(2:9)", 10));
        assert!(!aggregates_above("SUM(C2:C10)", 10));
        assert!(!aggregates_above("SUM($C$2:C10)", 10));
        assert!(!aggregates_above("B10*C10", 10));
        assert!(!aggregates_above("C9", 10));
        assert!(!aggregates_above("SUM(Other!C2:C9)", 10));
        assert!(!aggregates_above("SUM(C2:D2)", 10));
        assert!(!aggregates_above("SUBTOTAL(109,Table1[Amount])", 10));
    }

    #[test]
    fn constant_formulas_have_no_references() {
        for constant in ["100+20", "12.5*3", "TRUE", "\"A1\"&\"x\"", "ROUND(2/3,2)", "1E+5", "-(4)"]
        {
            assert!(!has_references(constant), "{constant}");
        }
        for computed in
            ["A1*2", "SUM(C:C)", "TaxRate*2", "Table1[@Net]", "[1]Sheet1!A1", "2:2", "Data!A1"]
        {
            assert!(has_references(computed), "{computed}");
        }
    }

    #[test]
    fn extents_with_sheets() {
        let e = extents("SUM(A1:B5)+'It''s'!$C$4+Data!D2:D9+Jan:Dec!A1+[1]X!A1+E:F+3:4");
        assert_eq!(e.len(), 7);
        assert_eq!(
            e[0],
            Extent { sheet: Qualifier::Local, rows: Some((1, 5)), cols: Some((0, 1)) }
        );
        assert_eq!(
            e[1],
            Extent {
                sheet: Qualifier::Sheet("It's".into()),
                rows: Some((4, 4)),
                cols: Some((2, 2))
            }
        );
        assert_eq!(e[2].sheet, Qualifier::Sheet("Data".into()));
        assert_eq!(e[2].rows, Some((2, 9)));
        assert_eq!(e[3].sheet, Qualifier::Several);
        assert_eq!(e[4].sheet, Qualifier::External);
        assert_eq!(e[5], Extent { sheet: Qualifier::Local, rows: None, cols: Some((4, 5)) });
        assert_eq!(e[6], Extent { sheet: Qualifier::Local, rows: Some((3, 4)), cols: None });
        assert_eq!(extents("'[Book.xlsx]S'!A1")[0].sheet, Qualifier::External);
    }

    #[test]
    fn lists_references() {
        let refs = references("SUBTOTAL(109,Table1[Amount])");
        assert!(refs.is_empty());
        let refs = references("SUM(C2:C9)+$D$1+Other!A1+E:E");
        assert_eq!(refs.len(), 5);
        assert!(refs[0].relative_row && !refs[0].qualified);
        assert!(!refs[2].relative_row);
        assert!(refs[3].qualified);
        assert!(!refs[4].has_row);
    }
}
