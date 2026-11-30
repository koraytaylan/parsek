//! Classification of number formats.
//!
//! A numeric cell is a date exactly when its number format displays it as
//! one, so the column-kind inference and the reader both need to tell date
//! formats apart from plain numeric ones — and dates apart from times of
//! day and durations, which are numbers too but carry no calendar date.
//! Built-in formats are identified by id (ECMA-376 Part 1, §18.8.30, plus
//! the East Asian ids Excel uses); custom format codes are scanned for
//! date/time tokens after removing everything that cannot be one: quoted
//! literals (`"d"`), escaped characters (`\d`), padding (`_d`) and fill
//! (`*d`) directives, and bracket sections such as colours (`[Red]`),
//! conditions (`[>=100]`) and locale or currency tags (`[$€-407]`).
//! Elapsed-time brackets (`[h]`, `[mm]`, `[ss]`) are time tokens; the system
//! long-date tag `[$-F800]` is a date token and `[$-F400]` a time token.
//!
//! `m` is a month unless it follows an hour token or precedes a seconds
//! token, in which case it is minutes — the rule Excel itself applies.

/// What a number format does to a numeric value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FormatClass {
    /// `General`: no particular presentation.
    General,
    /// A number, currency, percentage, fraction or scientific format.
    Number,
    /// A calendar date, with or without a time of day.
    Date,
    /// A time of day or a duration, without a calendar date.
    Time,
    /// The text format `@`.
    Text,
}

/// Classifies a built-in number format id; `None` for ids without a fixed
/// meaning (which then need a custom `<numFmt>` definition).
pub(crate) fn builtin_class(id: u32) -> Option<FormatClass> {
    Some(match id {
        0 => FormatClass::General,
        1..=13 | 37..=44 | 48 => FormatClass::Number,
        14..=17 | 22 | 27..=31 | 34..=36 | 50..=58 => FormatClass::Date,
        18..=21 | 32 | 33 | 45..=47 => FormatClass::Time,
        49 => FormatClass::Text,
        _ => return None,
    })
}

/// A date/time token of a format code.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Year,
    Day,
    /// `m`/`mm`/…, month or minutes depending on its neighbours.
    M,
    Hour,
    Second,
    /// `AM/PM`, `A/P`, elapsed-time brackets, the system time tag.
    Time,
    /// The system long-date tag.
    Date,
}

/// Classifies a custom format code.
pub(crate) fn code_class(code: &str) -> FormatClass {
    // Only the first section (positive numbers) decides; the others normally
    // mirror it.
    let mut tokens: Vec<Token> = Vec::new();
    let mut has_digit = false;
    let mut has_text = false;
    let lower = code.to_ascii_lowercase().replace("general", "");
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        match c {
            b';' => break,
            b'"' => {
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                i += 1;
            }
            b'\\' | b'_' | b'*' => i += 1,
            b'[' => {
                let start = i;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                let inner = &lower[start..i.min(lower.len())];
                i += 1;
                let elapsed =
                    !inner.is_empty() && inner.bytes().all(|c| matches!(c, b'h' | b'm' | b's'));
                if elapsed {
                    // Elapsed hours, minutes, seconds; `[h]` lets a following
                    // `mm` read as minutes, as a plain `h` would.
                    tokens.push(match inner.as_bytes().first() {
                        Some(b'h') => Token::Hour,
                        Some(b's') => Token::Second,
                        _ => Token::Time,
                    });
                } else if matches!(inner, "$-f400" | "$-x-systime") {
                    tokens.push(Token::Time);
                } else if matches!(inner, "$-f800" | "$-x-sysdate") {
                    tokens.push(Token::Date);
                }
            }
            b'0' | b'#' | b'?' => has_digit = true,
            b'@' => has_text = true,
            b'a' if lower[i..].starts_with("m/pm") => {
                i += 4;
                tokens.push(Token::Time);
            }
            b'a' if lower[i..].starts_with("/p") => {
                i += 2;
                tokens.push(Token::Time);
            }
            b'y' | b'd' | b'm' | b'h' | b's' => {
                while bytes.get(i) == Some(&c) {
                    i += 1;
                }
                tokens.push(match c {
                    b'y' => Token::Year,
                    b'd' => Token::Day,
                    b'm' => Token::M,
                    b'h' => Token::Hour,
                    _ => Token::Second,
                });
            }
            _ => {}
        }
    }
    let mut date = false;
    let mut time = false;
    for (i, token) in tokens.iter().enumerate() {
        match token {
            Token::Year | Token::Day | Token::Date => date = true,
            Token::Hour | Token::Second | Token::Time => time = true,
            Token::M => {
                let after_hour = i.checked_sub(1).and_then(|j| tokens.get(j)) == Some(&Token::Hour);
                let before_second = tokens.get(i + 1) == Some(&Token::Second);
                if after_hour || before_second {
                    time = true;
                } else {
                    date = true;
                }
            }
        }
    }
    if date {
        FormatClass::Date
    } else if time {
        FormatClass::Time
    } else if has_text && !has_digit {
        FormatClass::Text
    } else if has_digit {
        FormatClass::Number
    } else {
        FormatClass::General
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins() {
        assert_eq!(builtin_class(0), Some(FormatClass::General));
        assert_eq!(builtin_class(4), Some(FormatClass::Number));
        assert_eq!(builtin_class(14), Some(FormatClass::Date));
        assert_eq!(builtin_class(20), Some(FormatClass::Time));
        assert_eq!(builtin_class(22), Some(FormatClass::Date));
        assert_eq!(builtin_class(23), None);
        assert_eq!(builtin_class(44), Some(FormatClass::Number));
        assert_eq!(builtin_class(47), Some(FormatClass::Time));
        assert_eq!(builtin_class(49), Some(FormatClass::Text));
        assert_eq!(builtin_class(57), Some(FormatClass::Date));
        assert_eq!(builtin_class(164), None);
    }

    #[test]
    fn custom_codes() {
        use FormatClass::{Date, General, Number, Text, Time};
        let cases = [
            ("yyyy-mm-dd", Date),
            ("dd/mm/yyyy;@", Date),
            ("[$-F800]dddd, mmmm dd, yyyy", Date),
            ("[$-409]d-mmm-yy;@", Date),
            ("[h]:mm:ss", Time),
            ("[ss]", Time),
            ("h:mm AM/PM", Time),
            ("hh:mm", Time),
            ("mm:ss.0", Time),
            ("[h]:mm", Time),
            ("h:mm:ss A/P", Time),
            ("[$-F400]h:mm:ss AM/PM", Time),
            ("yyyy-mm-dd hh:mm", Date),
            ("d/m/yy h:mm", Date),
            ("mmm-yy", Date),
            ("mm", Date),
            ("mmm\\ yyyy", Date),
            ("0.00 \"d\"", Number),
            ("0.00\\d", Number),
            ("#,##0.00_);[Red](#,##0.00)", Number),
            ("[Red][>=100]#,##0", Number),
            ("\"$\"#,##0.00", Number),
            ("#,##0.00 [$€-407]", Number),
            ("[$USD] #,##0.00", Number),
            ("0.00E+00", Number),
            ("0%", Number),
            ("# ?/?", Number),
            ("_(* #,##0_);_(* (#,##0);_(* \"-\"_);_(@_)", Number),
            ("@", Text),
            ("\"Ref: \"@", Text),
            ("General", General),
            (";;;", General),
            ("\"days\"", General),
        ];
        for (code, class) in cases {
            assert_eq!(code_class(code), class, "{code}");
        }
    }
}
