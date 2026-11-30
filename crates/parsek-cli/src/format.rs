//! Plain-text presentation helpers.

/// Longest cell shown in a table; longer text is cut with an ellipsis.
const MAX_CELL: usize = 48;

/// Renders `rows` under `headers` as left-aligned columns separated by two
/// spaces, without trailing whitespace.
pub(crate) fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let cut: Vec<Vec<String>> = std::iter::once(headers.iter().map(|h| shorten(h)).collect())
        .chain(rows.iter().map(|r| r.iter().map(|c| shorten(c)).collect()))
        .collect();
    let mut widths = vec![0usize; headers.len()];
    for row in &cut {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in &cut {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(&widths) {
            line.push_str(cell);
            line.extend(std::iter::repeat_n(' ', width - cell.chars().count() + 2));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// One line, at most [`MAX_CELL`] characters.
fn shorten(text: &str) -> String {
    let flat: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if flat.chars().count() <= MAX_CELL {
        flat
    } else {
        let mut short: String = flat.chars().take(MAX_CELL - 1).collect();
        short.push('\u{2026}');
        short
    }
}

/// A byte count in binary units, the rule the desktop application uses: one
/// decimal below 100 of a unit, whole units above, digits cut off rather than
/// rounded (`2.0 GiB` for 2.07 GiB, never `2.1 GiB` before it is complete).
pub(crate) fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut unit = 0;
    // Tenths of the current unit, in integers: exact truncation at every step.
    let mut tenths = u128::from(n) * 10;
    while tenths >= 10 * 1024 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    match unit {
        0 => format!("{n} B"),
        _ if tenths >= 1000 => format!("{} {}", tenths / 10, UNITS[unit]),
        _ => format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit]),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn tables_are_aligned() {
        let rows = vec![
            vec!["2026-01-31".to_owned(), "Acme".to_owned()],
            vec![String::new(), "B\nC".to_owned()],
        ];
        assert_eq!(
            table(&["Date", "Vendor"], &rows),
            "Date        Vendor\n2026-01-31  Acme\n            B C\n"
        );
        let long = "x".repeat(100);
        let out = table(&["H"], &[vec![long]]);
        assert_eq!(out.lines().nth(1).unwrap().chars().count(), MAX_CELL);
    }

    #[test]
    fn byte_units() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(639_446_688), "609 MiB");
        assert_eq!(bytes(5 << 30), "5.0 GiB");
        // The GUI's examples: truncation, and whole units from 100 on.
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(2_222_651_392), "2.0 GiB");
        assert_eq!(bytes(118 * 1024 * 1024 + 900_000), "118 MiB");
    }
}
