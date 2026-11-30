//! Layout reconstruction: positioned glyphs → plain text lines.
//!
//! The approach follows `pdftotext -layout`, tuned for invoices whose tables
//! must survive as one text line per row:
//!
//! 1. Glyphs are grouped by baseline direction (5° buckets). The largest
//!    group is the main flow; other groups — vertical sidebars, diagonal
//!    "PAID" watermarks — are laid out the same way in their own rotated
//!    frame and appended after the main flow, so they never break up its
//!    lines. Keeping them (rather than dropping them) preserves information
//!    such as company registration numbers printed along the margin.
//! 2. Within a group, glyphs are sorted by baseline and swept into lines: a
//!    glyph joins the current line while its baseline lies within half an em
//!    (of the smaller font) of the line's first baseline. Sorting makes this
//!    `O(n log n)`; drawing order in the content stream is irrelevant.
//! 3. Each line is put in reading order without ever reordering what one
//!    text-showing operation drew: the glyphs of one operation (a *run*)
//!    keep their content-stream order — under tight tracking (`Tc`, `Tz`,
//!    `TJ` kerning) glyphs overlap, and sorting them by position would
//!    scramble the digits of an amount. A run is cut only where it jumps by
//!    more than a column gap (a `TJ` array spanning several table columns).
//!    The runs and run pieces are then ordered left to right by their first
//!    glyph.
//! 4. A gap wider than 15 % of an em, or an explicit space glyph, separates
//!    words and becomes one space — unless the operation that drew the space
//!    glyph kerned its advance away again (the text does not move on). Gaps
//!    within one operation use the font's declared advances; gaps between
//!    operations use the glyph's estimated extent when the font declares no
//!    usable width for it, so a ligature with a zero or missing width does
//!    not open a word gap before the next operation's glyphs. A gap
//!    wider than 0.8 em separates columns: the text jumps to its column on a
//!    character grid whose cell width is the group's average glyph advance
//!    (with at least two spaces), so table columns stay aligned from row to
//!    row and wide gaps become proportionally wide runs of spaces. Word gaps
//!    deliberately ignore the grid: large headline fonts would otherwise
//!    gain spurious spaces between words.
//! 5. A vertical gap of more than two lines' height becomes one blank line.
//!
//! Fake bold — the same string drawn again by a *separate* operation, offset
//! by a small fraction of an em — is emitted once. Glyphs within one run are
//! never treated as duplicates, so repeated digits under condensing survive.

use crate::interpret::Glyph;

/// Width of an orientation bucket in degrees.
const BUCKET_DEGREES: f32 = 5.0;
/// Number of orientation buckets in a full turn.
const BUCKETS: usize = 72;
/// Baseline tolerance for joining a line, in ems.
const LINE_TOLERANCE: f32 = 0.5;
/// Horizontal gap that separates words, in ems.
const WORD_GAP: f32 = 0.15;
/// Largest net displacement, in ems, at which an explicit space glyph that
/// its own operation kerned back is treated as cancelled.
const SPACE_GLYPH_MIN_GAP: f32 = 0.05;
/// Horizontal gap that separates columns rather than words, in ems.
const COLUMN_GAP: f32 = 0.8;
/// Vertical gap (between baselines) that produces a blank line, in ems.
const BLANK_LINE_GAP: f32 = 2.0;
/// Fake-bold detection distance, in ems.
const DUPLICATE_DISTANCE: f32 = 0.1;
/// How many earlier run pieces of a line are compared for fake bold.
const DUPLICATE_LOOKBACK: usize = 8;

/// A glyph in the reading frame of its group.
#[derive(Clone, Copy, Debug)]
struct Item {
    x: f32,
    y: f32,
    advance: f32,
    /// Horizontal extent for gaps to other operations (see [`Glyph`]).
    extent: f32,
    size: f32,
    start: u32,
    end: u32,
    run: u32,
    /// Position in content-stream order.
    seq: u32,
}

impl Item {
    fn is_space(&self) -> bool {
        self.start == self.end
    }
}

/// Lays out a page's glyphs as text. The result still needs line-level
/// tidying ([`crate::text::tidy_lines`]).
pub(crate) fn layout(glyphs: &[Glyph], text: &str) -> String {
    let mut counts = [0usize; BUCKETS];
    let buckets: Vec<usize> = glyphs.iter().map(|g| bucket(g.angle)).collect();
    for &b in &buckets {
        counts[b] += 1;
    }
    let mut order: Vec<usize> = (0..BUCKETS).filter(|&b| counts[b] > 0).collect();
    order.sort_by_key(|&b| (std::cmp::Reverse(counts[b]), b));

    let mut out = String::new();
    let mut items = Vec::new();
    for b in order {
        #[expect(clippy::cast_precision_loss, reason = "bucket index is below 72")]
        let theta = (b as f32 * BUCKET_DEGREES).to_radians();
        let (sin, cos) = theta.sin_cos();
        items.clear();
        items.extend(glyphs.iter().zip(&buckets).zip(0u32..).filter(|((_, gb), _)| **gb == b).map(
            |((g, _), seq)| Item {
                x: g.x * cos + g.y * sin,
                y: -g.x * sin + g.y * cos,
                advance: g.advance,
                extent: g.extent,
                size: g.size,
                start: g.start,
                end: g.end,
                run: g.run,
                seq,
            },
        ));
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        layout_flow(&mut items, text, &mut out);
    }
    out
}

/// The orientation bucket of a baseline angle.
fn bucket(angle: f32) -> usize {
    let steps = (angle.to_degrees() / BUCKET_DEGREES).round();
    #[expect(clippy::cast_possible_truncation, reason = "angle comes from atan2, |steps| <= 36")]
    let steps = if steps.is_finite() { steps as i32 } else { 0 };
    usize::try_from(steps.rem_euclid(72)).unwrap_or(0)
}

/// Lays out one group of glyphs that share a reading direction.
fn layout_flow(items: &mut [Item], text: &str, out: &mut String) {
    if items.is_empty() {
        return;
    }
    items.sort_unstable_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));

    let left = items.iter().map(|i| i.x).fold(f32::INFINITY, f32::min);
    let (advance_sum, advance_count) = items
        .iter()
        .filter(|i| !i.is_space() && i.advance > 0.0)
        .fold((0.0f32, 0.0f32), |(sum, n), i| (sum + i.advance, n + 1.0));
    let cell = if advance_count > 0.0 { advance_sum / advance_count } else { 0.0 };
    let cell = if cell.is_finite() && cell > 0.01 { cell } else { 5.0 };

    let mut previous: Option<(f32, f32)> = None;
    let mut ordered = Vec::new();
    let mut start = 0;
    while start < items.len() {
        let first = items[start];
        let mut end = start + 1;
        while end < items.len() {
            let item = items[end];
            if item.y - first.y > LINE_TOLERANCE * item.size.min(first.size) {
                break;
            }
            end += 1;
        }
        let line = &mut items[start..end];
        order_line(line, text, &mut ordered);
        let size = line.iter().map(|i| i.size).fold(0.0, f32::max);
        if let Some((prev_y, prev_size)) = previous {
            out.push('\n');
            if first.y - prev_y > BLANK_LINE_GAP * prev_size.min(size) {
                out.push('\n');
            }
        }
        write_line(&ordered, text, left, cell, out);
        previous = Some((first.y, size));
        start = end;
    }
}

/// A piece of one run within a line.
#[derive(Clone, Copy)]
struct Piece {
    x: f32,
    y: f32,
    size: f32,
    run: u32,
    start: usize,
    end: usize,
}

/// Puts a line's glyphs in reading order (see the module documentation)
/// into `ordered`, leaving out fake-bold duplicates.
fn order_line(line: &mut [Item], text: &str, ordered: &mut Vec<Item>) {
    line.sort_unstable_by_key(|i| (i.run, i.seq));
    let mut pieces: Vec<Piece> = Vec::new();
    for (index, item) in line.iter().enumerate() {
        let continues = index.checked_sub(1).and_then(|i| line.get(i)).is_some_and(|prev| {
            let jump = COLUMN_GAP * item.size.min(prev.size);
            prev.run == item.run
                && item.x - (prev.x + prev.advance) <= jump
                && item.x >= prev.x - jump
        });
        match pieces.last_mut() {
            Some(piece) if continues => piece.end = index + 1,
            _ => pieces.push(Piece {
                x: item.x,
                y: item.y,
                size: item.size,
                run: item.run,
                start: index,
                end: index + 1,
            }),
        }
    }
    pieces.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.start.cmp(&b.start)));
    let mut kept = vec![true; pieces.len()];
    for (i, piece) in pieces.iter().enumerate() {
        let earlier = i.saturating_sub(DUPLICATE_LOOKBACK)..i;
        let duplicate = earlier.rev().any(|j| {
            let other = pieces[j];
            let near = DUPLICATE_DISTANCE * piece.size.min(other.size);
            kept[j]
                && other.run != piece.run
                && piece.x - other.x < near
                && (piece.y - other.y).abs() < near
                && same_text(&line[other.start..other.end], &line[piece.start..piece.end], text)
        });
        kept[i] = !duplicate;
    }
    ordered.clear();
    for (piece, keep) in pieces.iter().zip(kept) {
        if keep {
            ordered.extend_from_slice(&line[piece.start..piece.end]);
        }
    }
}

/// Whether two run pieces show the same text.
fn same_text(a: &[Item], b: &[Item], text: &str) -> bool {
    let slice = |i: &Item| text.get(i.start as usize..i.end as usize);
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| slice(x) == slice(y))
}

/// Writes one line, placing words on the character grid.
fn write_line(line: &[Item], text: &str, left: f32, cell: f32, out: &mut String) {
    let mut column = 0usize;
    let mut last: Option<Item> = None;
    // The run of an explicit space glyph since the last visible glyph.
    let mut space_pending: Option<u32> = None;
    for item in line {
        if item.is_space() {
            if last.is_some() {
                space_pending = Some(item.run);
            }
            continue;
        }
        let glyph_text = text.get(item.start as usize..item.end as usize).unwrap_or_default();
        let target = grid_column(item.x - left, cell);
        let spaces = match last {
            None => target,
            Some(prev) => {
                // Within one operation positions follow the font's own
                // widths, so the declared advance is exact. Across operations
                // a glyph without a usable declared width covers its
                // estimated extent: the next operation starts after the glyph
                // as drawn, not after its (zero or missing) declared width.
                let end = prev.x + if prev.run == item.run { prev.advance } else { prev.extent };
                let gap = item.x - end;
                let em = item.size.min(prev.size);
                if gap > COLUMN_GAP * em {
                    target.saturating_sub(column).max(2)
                } else {
                    // An explicit space glyph separates words unless the same
                    // operation that drew it kerns its advance away again
                    // (`[(identi\336) 356 ( ) -106 (ed)] TJ`, groff's
                    // `[(ev) 15 ( ) 250 (al)] TJ`): then the text does not
                    // move on and the space is an artefact.
                    let cancelled = |run: u32| {
                        run == item.run && run == prev.run && gap <= SPACE_GLYPH_MIN_GAP * em
                    };
                    let spaced = space_pending.is_some_and(|run| !cancelled(run));
                    usize::from(spaced || gap > WORD_GAP * em)
                }
            }
        };
        out.extend(std::iter::repeat_n(' ', spaces));
        column += spaces;
        out.push_str(glyph_text);
        column += glyph_text.chars().count();
        last = Some(*item);
        space_pending = None;
    }
}

/// The grid column of a horizontal offset.
fn grid_column(offset: f32, cell: f32) -> usize {
    let column = (offset / cell).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=10_000"
    )]
    let column = if column.is_finite() { column.clamp(0.0, 10_000.0) as usize } else { 0 };
    column
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "tests"
)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// Renders glyphs as `x,y:text` for assertion messages.
    fn describe(glyphs: &[Glyph], text: &str) -> String {
        let mut out = String::new();
        for g in glyphs {
            let _ = write!(out, "{},{}:{} ", g.x, g.y, &text[g.start as usize..g.end as usize]);
        }
        out
    }

    /// Builds glyphs for `words` given as `(x, y, text)`, each drawn by its
    /// own operation, with 10-unit em size and 5-unit advance per character.
    fn glyphs(words: &[(f32, f32, &str)], angle: f32) -> (Vec<Glyph>, String) {
        let mut text = String::new();
        let mut out = Vec::new();
        for (&(x, y, word), run) in words.iter().zip(1..) {
            let (sin, cos) = angle.sin_cos();
            for (i, c) in word.chars().enumerate() {
                let start = text.len() as u32;
                if c != ' ' {
                    text.push(c);
                }
                let offset = i as f32 * 5.0;
                out.push(Glyph {
                    x: x + offset * cos,
                    y: y + offset * sin,
                    advance: 5.0,
                    extent: 5.0,
                    size: 10.0,
                    angle,
                    start,
                    end: text.len() as u32,
                    run,
                });
            }
        }
        (out, text)
    }

    #[test]
    fn keeps_table_rows_on_one_line_in_column_order() {
        let (g, t) = glyphs(
            &[
                (200.0, 100.0, "Total"),
                (10.0, 100.0, "Item"),
                (100.0, 100.0, "Qty"),
                (10.0, 112.0, "Widget A"),
                (200.0, 112.5, "20.00"),
                (100.0, 111.6, "2"),
            ],
            0.0,
        );
        let out = layout(&g, &t);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}\n{}", describe(&g, &t));
        assert!(lines[0].starts_with("Item") && lines[0].trim_end().ends_with("Total"));
        assert!(lines[1].starts_with("Widget A"));
        // Columns stay aligned: `2` sits under `Qty`, `20.00` under `Total`.
        assert_eq!(lines[0].find("Qty"), lines[1].find('2'));
        assert_eq!(lines[0].find("Total"), lines[1].find("20.00"));
    }

    #[test]
    fn separates_words_and_glues_letters() {
        let (g, t) = glyphs(&[(0.0, 0.0, "Net"), (17.0, 0.0, "amount"), (49.0, 0.0, "due")], 0.0);
        assert_eq!(layout(&g, &t), "Net amount due");
        let (g, t) = glyphs(&[(0.0, 0.0, "Net amount")], 0.0);
        assert_eq!(layout(&g, &t), "Net amount");
    }

    #[test]
    fn inserts_one_blank_line_for_large_vertical_gaps() {
        let (g, t) = glyphs(&[(0.0, 0.0, "a"), (0.0, 12.0, "b"), (0.0, 80.0, "c")], 0.0);
        assert_eq!(layout(&g, &t), "a\nb\n\nc");
    }

    #[test]
    fn rotated_text_follows_the_main_flow() {
        let (mut g, mut t) = glyphs(&[(10.0, 10.0, "Main"), (10.0, 22.0, "flow")], 0.0);
        let (side, side_text) = glyphs(&[(5.0, 300.0, "Sidebar")], -std::f32::consts::FRAC_PI_2);
        let offset = t.len() as u32;
        t.push_str(&side_text);
        g.extend(side.into_iter().map(|mut s| {
            s.start += offset;
            s.end += offset;
            s
        }));
        assert_eq!(layout(&g, &t), "Main\nflow\n\nSidebar");
    }

    #[test]
    fn drops_fake_bold_duplicates() {
        let (mut g, t) = glyphs(&[(0.0, 0.0, "Due")], 0.0);
        let copies: Vec<Glyph> = g.iter().map(|c| Glyph { x: c.x + 0.4, run: 2, ..*c }).collect();
        g.extend(copies);
        assert_eq!(layout(&g, &t), "Due");
    }

    /// Glyphs of one run at the given offsets, all showing `text`'s chars.
    fn run_of(word: &str, xs: &[f32], run: u32, text: &mut String) -> Vec<Glyph> {
        word.chars()
            .zip(xs)
            .map(|(c, &x)| {
                let start = text.len() as u32;
                text.push(c);
                Glyph {
                    x,
                    y: 0.0,
                    advance: 5.56,
                    extent: 5.56,
                    size: 10.0,
                    angle: 0.0,
                    start,
                    end: text.len() as u32,
                    run,
                }
            })
            .collect()
    }

    #[test]
    fn overlapping_glyphs_of_one_run_keep_stream_order() {
        // `[(1) 300 (1) 300 (.) 300 (5) 300 (0)] TJ`: the period's narrow
        // advance puts the 5 to the left of the period.
        let mut text = String::new();
        let g = run_of("11.50", &[0.0, 2.56, 5.12, 4.90, 7.46], 1, &mut text);
        assert_eq!(layout(&g, &text), "11.50");
        // Strong negative tracking: repeated digits overlap, none is lost.
        let mut text = String::new();
        let g = run_of("1111", &[0.0, 0.5, 1.0, 1.5], 1, &mut text);
        assert_eq!(layout(&g, &text), "1111");
    }

    #[test]
    fn fake_bold_needs_a_separate_operation_and_identical_text() {
        let mut text = String::new();
        let mut g = run_of("22", &[0.0, 5.56], 1, &mut text);
        g.extend(run_of("22", &[0.3, 5.86], 2, &mut text));
        g.extend(run_of("23", &[20.3, 25.86], 3, &mut text));
        g.extend(run_of("24", &[20.0, 25.56], 4, &mut text));
        assert_eq!(layout(&g, &text), "22  2423");
    }

    #[test]
    fn runs_spanning_columns_are_split_and_ordered() {
        // One `TJ` draws "Qty" and, far to the right, "Price"; another
        // operation draws "Unit" between them.
        let mut text = String::new();
        let mut g = run_of("Qty", &[0.0, 5.56, 11.12], 1, &mut text);
        g.extend(run_of("Price", &[100.0, 105.56, 111.12, 116.68, 122.24], 1, &mut text));
        g.extend(run_of("Unit", &[50.0, 55.56, 61.12, 66.68], 2, &mut text));
        let line = layout(&g, &text);
        let words: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(words, ["Qty", "Unit", "Price"]);
    }

    /// One glyph of `run` at `x` showing `c` (a space glyph for `' '`).
    fn glyph(c: char, x: f32, advance: f32, extent: f32, run: u32, text: &mut String) -> Glyph {
        let start = text.len() as u32;
        if c != ' ' {
            text.push(c);
        }
        Glyph {
            x,
            y: 0.0,
            advance,
            extent,
            size: 10.0,
            angle: 0.0,
            start,
            end: text.len() as u32,
            run,
        }
    }

    #[test]
    fn space_glyphs_kerned_away_by_their_own_operation_are_dropped() {
        // `[(identi\336) 356 ( ) -106 (ed)] TJ`: the space sits inside the
        // ligature and the next glyph starts where the ligature ends.
        let mut t = String::new();
        let g = vec![
            glyph('\u{FB01}', 0.0, 7.12, 7.12, 1, &mut t),
            glyph(' ', 3.56, 2.5, 2.5, 1, &mut t),
            glyph('e', 7.12, 5.59, 5.59, 1, &mut t),
        ];
        assert_eq!(layout(&g, &t), "\u{FB01}e");
        // A space kept by the operation (or followed by another operation)
        // still separates words even when the widths make the gap small.
        let mut t = String::new();
        let g = vec![
            glyph('2', 0.0, 7.2, 7.2, 1, &mut t),
            glyph(' ', 7.2, 4.0, 4.0, 1, &mut t),
            glyph('x', 4.0, 12.0, 12.0, 2, &mut t),
        ];
        assert_eq!(layout(&g, &t), "2 x");
    }

    #[test]
    fn unknown_widths_only_matter_between_operations() {
        // A ligature drawn with no declared width (advance 0, extent 11):
        // the next operation starts after the drawn glyph — no gap.
        let mut t = String::new();
        let g = vec![
            glyph('o', 0.0, 5.56, 5.56, 1, &mut t),
            glyph('\u{FB03}', 5.56, 0.0, 11.0, 2, &mut t),
            glyph('c', 16.0, 5.0, 5.0, 3, &mut t),
            glyph('e', 21.0, 5.56, 5.56, 3, &mut t),
        ];
        assert_eq!(layout(&g, &t), "o\u{FB03}ce");
    }

    #[test]
    fn handles_degenerate_input() {
        assert_eq!(layout(&[], ""), "");
        let (mut g, t) = glyphs(&[(0.0, 0.0, "x")], f32::NAN);
        g[0].advance = 0.0;
        assert_eq!(layout(&g, &t), "x");
        assert_eq!(bucket(-std::f32::consts::FRAC_PI_2), 54);
        assert_eq!(grid_column(f32::NAN, 1.0), 0);
    }
}
