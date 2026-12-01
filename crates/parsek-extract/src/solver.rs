//! Rules that relate a document's values to each other, applied before the
//! model is asked: which dates can be issue and due date together, which
//! three amounts are net, tax and total, and which lines are items.
//!
//! Each rule answers "does not apply" unless the printed values clearly fit
//! it. The model is then only offered choices the document supports, and a
//! rule never guesses rows or totals that the text does not show.

use std::collections::{BTreeMap, HashSet};
use std::hash::Hash;

use crate::candidates::{Candidates, DateMention, NumberMention, Position};
use crate::value::Date;

/// Net, tax and total of a document, as number literals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Triple {
    pub(crate) net: String,
    pub(crate) tax: String,
    pub(crate) total: String,
}

/// One item line: two factors and their product, as number literals. Which
/// factor is the quantity and which the unit price is not decided here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemRow {
    pub(crate) first: String,
    pub(crate) second: String,
    pub(crate) amount: String,
}

/// What the rules found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Solved {
    /// Every allowed (issue date, due date) combination, `(None, None)`
    /// included.
    pub(crate) date_pairs: Vec<(Option<Date>, Option<Date>)>,
    /// The possible totals blocks; empty when the rule does not apply.
    pub(crate) triples: Vec<Triple>,
    /// The item lines in document order; `None` when the rule does not
    /// apply.
    pub(crate) items: Option<Vec<ItemRow>>,
}

/// Two amounts count as equal when they differ by less than this. Printed
/// amounts are rounded to the cent, so a difference of a cent is rounding.
const MONEY_TOLERANCE: f64 = 0.011;

/// Above this many amounts the document is too busy for the net + tax rule
/// to say anything reliable, so the rule does not apply.
const MAX_TRIPLE_AMOUNTS: usize = 600;

/// The tax rate allowed when the document prints no percentage at all.
const DEFAULT_MAX_RATE: f64 = 0.5;

/// A line with more numbers than this is prose or a table header, not an
/// item line.
const MAX_ITEM_LINE_NUMBERS: usize = 40;

/// Applies the rules to `candidates`.
pub(crate) fn solve(candidates: &Candidates) -> Solved {
    Solved {
        date_pairs: date_pairs(&candidates.dates),
        triples: triples(&candidates.numbers, candidates.credit_note),
        items: items(&candidates.numbers),
    }
}

/// Adds `item` to `out` unless it is already there.
fn push_new<T: Copy + Eq + Hash>(out: &mut Vec<T>, seen: &mut HashSet<T>, item: T) {
    if seen.insert(item) {
        out.push(item);
    }
}

/// Which (issue, due) pairs the dates allow. The day/month order of unknown
/// dates is one choice for the whole document, so each reading is listed
/// on its own.
fn date_pairs(dates: &[DateMention]) -> Vec<(Option<Date>, Option<Date>)> {
    let mut readings = vec![dates.iter().map(|m| m.date).collect::<Vec<Date>>()];
    if dates.iter().any(|m| m.swapped.is_some()) {
        readings.push(dates.iter().map(|m| m.swapped.unwrap_or(m.date)).collect());
    }

    let mut pairs = Vec::new();
    let mut seen = HashSet::new();
    for reading in &readings {
        for (i, &issue) in reading.iter().enumerate() {
            for (j, &due) in reading.iter().enumerate() {
                // A due date is never before the issue date.
                if i != j && due >= issue {
                    push_new(&mut pairs, &mut seen, (Some(issue), Some(due)));
                }
            }
            push_new(&mut pairs, &mut seen, (Some(issue), None));
        }
    }
    push_new(&mut pairs, &mut seen, (None, None));
    pairs
}

/// Whether a number is exactly zero. Literals have at most six decimals, so
/// any other printed value is far from zero.
fn is_zero(value: f64) -> bool {
    value == 0.0
}

/// Whether two mentions are on the same printed line of the same page.
fn same_line(a: Position, b: Position) -> bool {
    a.page == b.page && a.line == b.line
}

/// The literal of a credit note printed with a minus sign. Zero stays as it
/// is.
fn negated(mention: &NumberMention) -> String {
    if is_zero(mention.value) { mention.literal.clone() } else { format!("-{}", mention.literal) }
}

/// The net + tax = total blocks of the document, and for a credit note
/// their negatives.
fn triples(numbers: &[NumberMention], credit_note: bool) -> Vec<Triple> {
    let mut amounts: Vec<&NumberMention> = numbers.iter().filter(|m| !m.percent).collect();
    if amounts.iter().any(|m| m.literal.contains('.')) {
        amounts.retain(|m| m.literal.contains('.'));
    }
    if amounts.len() > MAX_TRIPLE_AMOUNTS {
        return Vec::new();
    }
    let Some(last) = amounts.last() else {
        return Vec::new();
    };
    // An invoice ends its totals with the amount to pay, so only mentions
    // equal to the last amount can be the total.
    let last_value = last.value;
    let totals: Vec<&NumberMention> = amounts
        .iter()
        .copied()
        .filter(|m| (m.value - last_value).abs() < MONEY_TOLERANCE)
        .collect();

    let rates = numbers.iter().filter(|m| m.percent).map(|m| m.value);
    let max_rate =
        rates.reduce(f64::max).map_or(DEFAULT_MAX_RATE, |largest| (largest + 0.5) / 100.0);

    let mut found: Vec<(&NumberMention, &NumberMention, &NumberMention)> = Vec::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    for &net in &amounts {
        if is_zero(net.value) {
            continue;
        }
        for &tax in &amounts {
            if tax.at == net.at {
                continue;
            }
            // Tax is zero, or has the sign of the net amount.
            let same_sign = is_zero(tax.value) || (tax.value > 0.0) == (net.value > 0.0);
            let tax_limit = net.value.abs() * max_rate + MONEY_TOLERANCE;
            if !same_sign || tax.value.abs() > tax_limit {
                continue;
            }
            let sum = net.value + tax.value;
            for &total in &totals {
                if total.at == net.at || total.at == tax.at {
                    continue;
                }
                // Net, tax and total on one line is a line item, not a total.
                if same_line(net.at, tax.at) && same_line(net.at, total.at) {
                    continue;
                }
                if (sum - total.value).abs() >= MONEY_TOLERANCE {
                    continue;
                }
                let key = (net.literal.clone(), tax.literal.clone(), total.literal.clone());
                if seen.insert(key) {
                    found.push((net, tax, total));
                }
            }
        }
    }

    let mut triples: Vec<Triple> = found
        .iter()
        .map(|&(net, tax, total)| Triple {
            net: net.literal.clone(),
            tax: tax.literal.clone(),
            total: total.literal.clone(),
        })
        .collect();

    // A credit note is often printed without minus signs, so the negative of
    // each block is offered too, after all the found ones. Only for a
    // document that calls itself one: offered on every invoice, a model that
    // tends to write a minus picked it, and the three amounts, wrong
    // together, passed every check. A credit note already printed with minus
    // signs has a negative net and gets none.
    for &(net, tax, total) in &found {
        if credit_note && net.value > 0.0 {
            let key = (negated(net), negated(tax), negated(total));
            if seen.insert(key.clone()) {
                triples.push(Triple { net: key.0, tax: key.1, total: key.2 });
            }
        }
    }
    triples
}

/// The two factors whose product is `product`, searching the later factor
/// first and the later partner first.
fn find_factors<'a>(
    factors: &[&'a NumberMention],
    product: f64,
) -> Option<(&'a NumberMention, &'a NumberMention)> {
    for j in (1..factors.len()).rev() {
        for i in (0..j).rev() {
            let (first, second) = (factors[i], factors[j]);
            if (first.value * second.value - product).abs() < MONEY_TOLERANCE {
                return Some((first, second));
            }
        }
    }
    None
}

/// The item lines, when they add up to a printed number after them.
fn items(numbers: &[NumberMention]) -> Option<Vec<ItemRow>> {
    let mut lines: BTreeMap<(usize, usize), Vec<&NumberMention>> = BTreeMap::new();
    for mention in numbers.iter().filter(|m| !m.percent) {
        lines.entry((mention.at.page, mention.at.line)).or_default().push(mention);
    }

    // Each row keeps its line and its amount, for the checks below.
    let mut rows: Vec<((usize, usize), ItemRow, f64)> = Vec::new();
    for (&line_key, line) in &lines {
        if line.len() < 3 || line.len() > MAX_ITEM_LINE_NUMBERS {
            continue;
        }
        let Some((amount, factors)) = line.split_last() else {
            continue;
        };
        if let Some((first, second)) = find_factors(factors, amount.value) {
            rows.push((
                line_key,
                ItemRow {
                    first: first.literal.clone(),
                    second: second.literal.clone(),
                    amount: amount.literal.clone(),
                },
                amount.value,
            ));
        }
    }

    // The rows must add up to a printed number after the last row, which
    // shows that no line was left out (a discount or a delivery charge the
    // multiplication does not explain would break the sum).
    let (last_line, _, _) = rows.last()?;
    let last_line = *last_line;
    let sum: f64 = rows.iter().map(|(_, _, amount)| amount).sum();
    let printed_after = numbers.iter().any(|m| {
        !m.percent && (m.at.page, m.at.line) > last_line && (m.value - sum).abs() < MONEY_TOLERANCE
    });
    printed_after.then(|| rows.into_iter().map(|(_, row, _)| row).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    /// Builds the candidates of a credit note (so that the negatives of its
    /// totals are offered): one string per line, numbers separated by
    /// spaces, a literal ending in `%` is a percentage.
    fn doc<S: AsRef<str>>(lines: &[S]) -> Candidates {
        let mut numbers = Vec::new();
        for (line, text) in lines.iter().enumerate() {
            let mut start = 0;
            for token in text.as_ref().split(' ') {
                if !token.is_empty() {
                    let (literal, percent) = match token.strip_suffix('%') {
                        Some(rest) => (rest, true),
                        None => (token, false),
                    };
                    numbers.push(NumberMention {
                        at: Position { page: 0, line, start },
                        literal: literal.to_string(),
                        value: literal.parse::<f64>().unwrap(),
                        percent,
                    });
                }
                start += token.len() + 1;
            }
        }
        Candidates { numbers, credit_note: true, ..Candidates::default() }
    }

    /// Builds the candidates of a document with the given dates, one per
    /// line, each with an optional swapped reading.
    fn dated(mentions: &[(Date, Option<Date>)]) -> Candidates {
        let dates = mentions
            .iter()
            .enumerate()
            .map(|(line, &(date, swapped))| DateMention {
                at: Position { page: 0, line, start: 0 },
                date,
                swapped,
            })
            .collect();
        Candidates { dates, ..Candidates::default() }
    }

    fn d(year: u16, month: u8, day: u8) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn triple(net: &str, tax: &str, total: &str) -> Triple {
        Triple { net: net.to_string(), tax: tax.to_string(), total: total.to_string() }
    }

    fn row(first: &str, second: &str, amount: &str) -> ItemRow {
        ItemRow { first: first.to_string(), second: second.to_string(), amount: amount.to_string() }
    }

    #[test]
    fn negatives_are_offered_only_for_a_credit_note() {
        let lines = ["12 18.50 222.00", "4 54.25 217.00", "439.00", "20% 87.80", "526.80"];
        let invoice = Candidates { credit_note: false, ..doc(&lines) };
        assert_eq!(solve(&invoice).triples, vec![triple("439.00", "87.80", "526.80")]);
        assert_eq!(solve(&doc(&lines)).triples.len(), 2);
    }

    #[test]
    fn case_1_items_and_triple_with_negative() {
        let solved =
            solve(&doc(&["12 18.50 222.00", "4 54.25 217.00", "439.00", "20% 87.80", "526.80"]));
        assert_eq!(
            solved.triples,
            vec![triple("439.00", "87.80", "526.80"), triple("-439.00", "-87.80", "-526.80"),]
        );
        assert_eq!(
            solved.items,
            Some(vec![row("12", "18.50", "222.00"), row("4", "54.25", "217.00"),])
        );
    }

    #[test]
    fn case_2_two_tax_rates() {
        let solved = solve(&doc(&[
            "7% 25 32.00 800.00",
            "19% 1 1450.00 1450.00",
            "2250.00",
            "7% 800.00 56.00",
            "19% 1450.00 275.50",
            "331.50",
            "2581.50",
        ]));
        assert_eq!(
            solved.triples,
            vec![triple("2250.00", "331.50", "2581.50"), triple("-2250.00", "-331.50", "-2581.50"),]
        );
        assert_eq!(
            solved.items,
            Some(vec![row("25", "32.00", "800.00"), row("1", "1450.00", "1450.00"),])
        );
    }

    #[test]
    fn case_3_withholding_after_the_total() {
        let solved =
            solve(&doc(&["1000.00", "1000.00", "21% 210.00", "1210.00", "15% -150.00", "1060.00"]));
        assert!(solved.triples.is_empty());
        assert_eq!(solved.items, None);
    }

    #[test]
    fn case_4_discount_before_tax() {
        let solved = solve(&doc(&[
            "2000 14.00 28000.00",
            "300 42.00 12600.00",
            "40600.00",
            "10% 4060.00",
            "36540.00",
            "20% 7308.00",
            "43848.00",
        ]));
        assert_eq!(
            solved.triples,
            vec![
                triple("36540.00", "7308.00", "43848.00"),
                triple("-36540.00", "-7308.00", "-43848.00"),
            ]
        );
        assert_eq!(
            solved.items,
            Some(vec![row("2000", "14.00", "28000.00"), row("300", "42.00", "12600.00"),])
        );
    }

    #[test]
    fn case_5_zero_tax_total_printed_three_times() {
        let solved = solve(&doc(&[
            "5 24.00 120.00",
            "1 35.00 35.00",
            "155.00",
            "0% 0.00",
            "155.00",
            "155.00",
        ]));
        assert_eq!(
            solved.triples,
            vec![triple("155.00", "0.00", "155.00"), triple("-155.00", "0.00", "-155.00"),]
        );
        assert_eq!(
            solved.items,
            Some(vec![row("5", "24.00", "120.00"), row("1", "35.00", "35.00"),])
        );
    }

    #[test]
    fn case_6_credit_note_with_minus_signs() {
        let solved = solve(&doc(&["-148.00", "20% -29.60", "-177.60"]));
        assert_eq!(solved.triples, vec![triple("-148.00", "-29.60", "-177.60")]);
        assert_eq!(solved.items, None);
    }

    #[test]
    fn case_7_discount_column() {
        let solved = solve(&doc(&[
            "2 129.00 10% 232.20",
            "19 5 24.00 0% 120.00",
            "10 6.50 20% 52.00",
            "404.20",
            "20% 80.84",
            "485.04",
        ]));
        assert_eq!(solved.items, None);
        assert_eq!(
            solved.triples,
            vec![triple("404.20", "80.84", "485.04"), triple("-404.20", "-80.84", "-485.04"),]
        );
    }

    #[test]
    fn case_8_numbers_in_a_description() {
        let solved = solve(&doc(&["24 1.5 1 865.00 865.00", "865.00", "20% 173.00", "1038.00"]));
        assert_eq!(solved.items, Some(vec![row("1", "865.00", "865.00")]));
    }

    #[test]
    fn case_9_no_net_printed() {
        let solved = solve(&doc(&["6.99", "4.50", "2.75", "14.24", "20% 2.37"]));
        assert!(solved.triples.is_empty());
        assert_eq!(solved.items, None);
    }

    #[test]
    fn case_10_document_without_decimals() {
        let solved = solve(&doc(&["3 400 1200", "1200", "10% 120", "1320"]));
        assert_eq!(
            solved.triples,
            vec![triple("1200", "120", "1320"), triple("-1200", "-120", "-1320"),]
        );
        assert_eq!(solved.items, Some(vec![row("3", "400", "1200")]));
    }

    #[test]
    fn case_11_nothing_at_all() {
        let solved = solve(&Candidates::default());
        assert_eq!(solved.date_pairs, vec![(None, None)]);
        assert!(solved.triples.is_empty());
        assert_eq!(solved.items, None);
    }

    #[test]
    fn case_12_two_thousand_amounts_finish_quickly() {
        let lines: Vec<String> = (0..2000).map(|i| format!("{i}.01")).collect();
        let solved = solve(&doc(&lines));
        assert!(solved.triples.is_empty());
        assert_eq!(solved.items, None);
    }

    #[test]
    fn case_13_two_triples_end_in_the_last_amount() {
        let solved = solve(&doc(&["100.00", "20.00", "110.00", "10.00", "120.00"]));
        assert_eq!(
            solved.triples,
            vec![
                triple("100.00", "20.00", "120.00"),
                triple("110.00", "10.00", "120.00"),
                triple("-100.00", "-20.00", "-120.00"),
                triple("-110.00", "-10.00", "-120.00"),
            ]
        );
    }

    #[test]
    fn date_a_two_dates_in_order() {
        let solved = solve(&dated(&[(d(2026, 3, 3), None), (d(2026, 4, 2), None)]));
        assert_eq!(
            solved.date_pairs,
            vec![
                (Some(d(2026, 3, 3)), Some(d(2026, 4, 2))),
                (Some(d(2026, 3, 3)), None),
                (Some(d(2026, 4, 2)), None),
                (None, None),
            ]
        );
    }

    #[test]
    fn date_b_one_date() {
        let solved = solve(&dated(&[(d(2026, 3, 3), None)]));
        assert_eq!(solved.date_pairs, vec![(Some(d(2026, 3, 3)), None), (None, None)]);
    }

    #[test]
    fn date_c_same_date_twice() {
        let solved = solve(&dated(&[(d(2026, 3, 3), None), (d(2026, 3, 3), None)]));
        assert_eq!(
            solved.date_pairs,
            vec![
                (Some(d(2026, 3, 3)), Some(d(2026, 3, 3))),
                (Some(d(2026, 3, 3)), None),
                (None, None),
            ]
        );
    }

    #[test]
    fn date_d_later_date_printed_first() {
        let solved = solve(&dated(&[(d(2026, 8, 2), None), (d(2026, 6, 30), None)]));
        assert_eq!(
            solved.date_pairs,
            vec![
                (Some(d(2026, 8, 2)), None),
                (Some(d(2026, 6, 30)), Some(d(2026, 8, 2))),
                (Some(d(2026, 6, 30)), None),
                (None, None),
            ]
        );
    }

    #[test]
    fn date_e_two_unknown_order_mentions() {
        let solved = solve(&dated(&[
            (d(2026, 4, 3), Some(d(2026, 3, 4))),
            (d(2026, 3, 4), Some(d(2026, 4, 3))),
        ]));
        assert_eq!(
            solved.date_pairs,
            vec![
                (Some(d(2026, 4, 3)), None),
                (Some(d(2026, 3, 4)), Some(d(2026, 4, 3))),
                (Some(d(2026, 3, 4)), None),
                (None, None),
            ]
        );
    }
}
