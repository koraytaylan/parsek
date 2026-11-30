//! Currency markers: the only non-numeric text the lenient number parser
//! may strip from around an amount, and the evidence the grounding check
//! accepts for a currency code.
//!
//! The lists are deliberately closed. Stripping an arbitrary short word
//! would silently turn `1.5k`, `12 Mio` or `No. 5` into wrong amounts, so
//! anything not listed here makes a number invalid.

/// ISO 4217 alphabetic codes: the active codes plus recently withdrawn ones
/// that still appear on archived invoices (HRK, LTL, LVL, EEK, SKK, …).
/// Sorted, so membership is a binary search.
const ISO_CODES: &[&str] = &[
    "AED", "AFN", "ALL", "AMD", "ANG", "AOA", "ARS", "AUD", "AWG", "AZN", "BAM", "BBD", "BDT",
    "BGN", "BHD", "BIF", "BMD", "BND", "BOB", "BRL", "BSD", "BTN", "BWP", "BYN", "BYR", "BZD",
    "CAD", "CDF", "CHF", "CLP", "CNY", "COP", "CRC", "CUC", "CUP", "CVE", "CYP", "CZK", "DEM",
    "DJF", "DKK", "DOP", "DZD", "EEK", "EGP", "ERN", "ETB", "EUR", "FJD", "FKP", "GBP", "GEL",
    "GHS", "GIP", "GMD", "GNF", "GTQ", "GYD", "HKD", "HNL", "HRK", "HTG", "HUF", "IDR", "ILS",
    "INR", "IQD", "IRR", "ISK", "JMD", "JOD", "JPY", "KES", "KGS", "KHR", "KMF", "KPW", "KRW",
    "KWD", "KYD", "KZT", "LAK", "LBP", "LKR", "LRD", "LSL", "LTL", "LVL", "LYD", "MAD", "MDL",
    "MGA", "MKD", "MMK", "MNT", "MOP", "MRO", "MRU", "MTL", "MUR", "MVR", "MWK", "MXN", "MYR",
    "MZN", "NAD", "NGN", "NIO", "NOK", "NPR", "NZD", "OMR", "PAB", "PEN", "PGK", "PHP", "PKR",
    "PLN", "PYG", "QAR", "RON", "RSD", "RUB", "RWF", "SAR", "SBD", "SCR", "SDG", "SEK", "SGD",
    "SHP", "SIT", "SKK", "SLE", "SLL", "SOS", "SRD", "SSP", "STD", "STN", "SVC", "SYP", "SZL",
    "THB", "TJS", "TMT", "TND", "TOP", "TRY", "TTD", "TWD", "TZS", "UAH", "UGX", "USD", "UYU",
    "UZS", "VED", "VEF", "VES", "VND", "VUV", "WST", "XAF", "XCD", "XCG", "XOF", "XPF", "YER",
    "ZAR", "ZMW", "ZWG", "ZWL",
];

/// Conventional local currency abbreviations and names, lower-case, that
/// are commonly printed next to amounts instead of the ISO code. A trailing
/// `.` is accepted after any of them (`Fr.`, `Rs.`, `руб.`).
const LOCAL_WORDS: &[&str] = &[
    "tl",    // Turkish lira
    "kr",    // Nordic krona/krone
    "dkr",   // Danish krone
    "nkr",   // Norwegian krone
    "skr",   // Swedish krona
    "fr",    // Swiss franc
    "sfr",   // Swiss franc
    "zł",    // Polish złoty
    "kč",    // Czech koruna
    "ft",    // Hungarian forint
    "lei",   // Romanian leu
    "kn",    // Croatian kuna
    "din",   // Serbian dinar
    "лв",    // Bulgarian lev
    "руб",   // Russian rouble
    "р",     // Russian rouble
    "грн",   // Ukrainian hryvnia
    "rs",    // Indian/Pakistani rupee
    "rp",    // Indonesian rupiah
    "euro",  // euro
    "euros", // euro
];

/// Currency symbols, including dollar variants written with a prefix.
/// Longer marks come first so `US$` is matched before `$`.
const SYMBOLS: &[&str] = &[
    "US$", "CA$", "AU$", "NZ$", "HK$", "NT$", "MX$", "R$", "C$", "A$", "S$", "€", "$", "£", "¥",
    "₺", "₹", "₽", "₩", "₪", "₫", "₴", "₦", "₱", "฿", "¢", "₸", "₼", "₾", "₡", "₲", "₵", "₭", "₮",
];

/// The listed ISO 4217 code equal to `upper` (an upper-case word).
pub(crate) fn iso_code(upper: &str) -> Option<&'static str> {
    ISO_CODES.binary_search(&upper).ok().and_then(|i| ISO_CODES.get(i).copied())
}

/// `true` when `word` is an ISO 4217 code in upper or lower case (not
/// mixed: `Eur` is not a code).
pub(crate) fn is_iso_code(word: &str) -> bool {
    let upper = if word.bytes().all(|b| b.is_ascii_lowercase()) {
        word.to_ascii_uppercase()
    } else {
        word.to_owned()
    };
    upper.len() == 3 && ISO_CODES.binary_search(&upper.as_str()).is_ok()
}

/// `true` when `word` (letters only, without a trailing `.`) is an ISO code
/// or a listed local abbreviation (case-insensitive).
pub(crate) fn is_currency_word(word: &str) -> bool {
    is_iso_code(word) || LOCAL_WORDS.contains(&word.to_lowercase().as_str())
}

/// Length in bytes of a currency symbol at the start of `s`.
pub(crate) fn leading_symbol(s: &str) -> Option<usize> {
    SYMBOLS.iter().find(|m| s.starts_with(**m)).map(|m| m.len())
}

/// Length in bytes of a currency symbol at the end of `s`.
pub(crate) fn trailing_symbol(s: &str) -> Option<usize> {
    SYMBOLS.iter().find(|m| s.ends_with(**m)).map(|m| m.len())
}

/// The ISO code for a currency marker that denotes exactly one currency
/// (`TL`, `₺`, `€`, `£`, `zł`, …), case-insensitive. Ambiguous markers
/// (`$`, `kr`, `¥`, `Fr.`) have no code.
pub(crate) fn unambiguous_code(marker: &str) -> Option<&'static str> {
    const MARKERS: &[(&str, &str)] = &[
        ("tl", "TRY"),
        ("₺", "TRY"),
        ("€", "EUR"),
        ("euro", "EUR"),
        ("euros", "EUR"),
        ("£", "GBP"),
        ("zł", "PLN"),
        ("kč", "CZK"),
        ("ft", "HUF"),
        ("лв", "BGN"),
        ("лв.", "BGN"),
        ("руб", "RUB"),
        ("руб.", "RUB"),
        ("₽", "RUB"),
        ("₹", "INR"),
        ("₴", "UAH"),
        ("грн", "UAH"),
        ("₩", "KRW"),
        ("₪", "ILS"),
        ("₫", "VND"),
        ("₦", "NGN"),
        ("₱", "PHP"),
        ("฿", "THB"),
        ("us$", "USD"),
        ("r$", "BRL"),
        ("ca$", "CAD"),
        ("au$", "AUD"),
        ("nz$", "NZD"),
        ("hk$", "HKD"),
    ];
    let marker = marker.trim().to_lowercase();
    MARKERS.iter().find(|(m, _)| *m == marker).map(|&(_, code)| code)
}

/// Symbols and words (folded) that support a currency code in the
/// grounding check besides the code itself.
pub(crate) fn evidence_for(code: &str) -> (&'static [&'static str], &'static [&'static str]) {
    const TABLE: &[(&str, &[&str], &[&str])] = &[
        ("EUR", &["€"], &["euro", "euros"]),
        ("USD", &["$"], &["dollar", "dollars"]),
        ("GBP", &["£"], &["pound", "pounds"]),
        ("TRY", &["₺"], &["tl"]),
        ("CHF", &[], &["fr", "sfr"]),
        ("JPY", &["¥", "円"], &["yen"]),
        ("CNY", &["¥", "元"], &["rmb", "yuan"]),
        ("INR", &["₹"], &["rs"]),
        ("PLN", &[], &["zl"]),
        ("CZK", &[], &["kc"]),
        ("HUF", &[], &["ft"]),
        ("RON", &[], &["lei"]),
        ("SEK", &[], &["kr", "skr"]),
        ("NOK", &[], &["kr", "nkr"]),
        ("DKK", &[], &["kr", "dkr"]),
        ("CAD", &["$"], &[]),
        ("AUD", &["$"], &[]),
        ("RUB", &["₽"], &["руб"]),
        ("BRL", &["r$"], &[]),
        ("KRW", &["₩"], &[]),
        ("UAH", &["₴"], &["грн"]),
        ("KZT", &["₸"], &[]),
    ];
    TABLE.iter().find(|(c, _, _)| *c == code).map_or((&[], &[]), |(_, s, w)| (*s, *w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_list_is_sorted_and_well_formed() {
        assert!(ISO_CODES.windows(2).all(|w| w[0] < w[1]));
        assert!(
            ISO_CODES.iter().all(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))
        );
    }

    #[test]
    fn words() {
        for w in
            ["EUR", "eur", "TRY", "chf", "TL", "kr", "Fr", "zł", "Kč", "лв", "руб", "Rs", "Euro"]
        {
            assert!(is_currency_word(w), "{w}");
        }
        for w in ["Eur", "k", "Mio", "bn", "No", "x", "e", "ABC", "m", "km", "pcs"] {
            assert!(!is_currency_word(w), "{w}");
        }
    }

    #[test]
    fn unambiguous_markers() {
        assert_eq!(unambiguous_code("TL"), Some("TRY"));
        assert_eq!(unambiguous_code(" € "), Some("EUR"));
        assert_eq!(unambiguous_code("Zł"), Some("PLN"));
        assert_eq!(unambiguous_code("US$"), Some("USD"));
        for ambiguous in ["$", "kr", "¥", "Fr.", "EUR", "Lira"] {
            assert_eq!(unambiguous_code(ambiguous), None, "{ambiguous}");
        }
    }

    #[test]
    fn symbols() {
        assert_eq!(leading_symbol("US$5"), Some(3));
        assert_eq!(leading_symbol("$5"), Some(1));
        assert_eq!(trailing_symbol("5 €"), Some("€".len()));
        assert_eq!(leading_symbol("U5"), None);
    }
}
