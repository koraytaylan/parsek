//! Glyph widths of the standard 14 fonts.
//!
//! PDFs may use Helvetica, Times and Courier without embedding them and
//! without a `/Widths` array (older producers and many report generators do).
//! Widths only serve to measure the horizontal gaps between words and
//! columns, so the AFM advance widths of the printable ASCII range are
//! embedded for the regular and bold Helvetica and Times faces (italic faces
//! use the upright widths; Courier is monospaced). Other characters get the
//! width of `o` or `O`, which is close enough for gap estimation.

/// Default glyph width (in thousandths of an em) when nothing better is known.
pub(crate) const DEFAULT_WIDTH: f32 = 500.0;

/// Widths of `' '..='~'` for Helvetica.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278,
    278, // ' '..'/'
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584,
    556, // '0'..'?'
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722,
    778, // '@'..'O'
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469,
    556, // 'P'..'_'
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556,
    556, // '`'..'o'
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, // 'p'..'~'
];

/// Widths of `' '..='~'` for Helvetica-Bold.
const HELVETICA_BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, //
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, //
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, //
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556, //
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, //
    611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584, //
];

/// Widths of `' '..='~'` for Times-Roman.
const TIMES: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, //
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, //
    921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722, //
    556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500, //
    333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500, //
    500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541, //
];

/// Widths of `' '..='~'` for Times-Bold.
const TIMES_BOLD: [u16; 95] = [
    250, 333, 555, 500, 500, 1000, 833, 278, 333, 333, 500, 570, 250, 333, 250, 278, //
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, //
    930, 722, 667, 722, 722, 667, 611, 778, 778, 389, 500, 778, 667, 944, 722, 778, //
    611, 778, 722, 556, 667, 722, 722, 1000, 722, 722, 667, 333, 278, 333, 581, 500, //
    333, 500, 556, 444, 556, 444, 333, 500, 556, 278, 333, 556, 278, 833, 556, 500, //
    556, 556, 444, 389, 333, 556, 500, 722, 500, 500, 444, 394, 220, 394, 520, //
];

/// Metrics of a standard font family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StandardMetrics {
    /// Fixed-pitch (Courier and other monospaced fonts).
    Monospaced,
    /// Proportional, with a table of widths for printable ASCII.
    Proportional(&'static [u16; 95]),
}

impl StandardMetrics {
    /// Picks metrics for a font by its base name (without subset prefix).
    ///
    /// Arial and Liberation Sans share Helvetica's metrics, Times New Roman
    /// and Liberation Serif share Times'. Returns `None` for other fonts,
    /// including the symbolic standard fonts.
    pub(crate) fn for_font(base_name: &str) -> Option<Self> {
        let bold = base_name.contains("Bold") || base_name.contains("Black");
        let pick = |regular, heavy| Some(Self::Proportional(if bold { heavy } else { regular }));
        if base_name.starts_with("Courier") || base_name.contains("Mono") {
            Some(Self::Monospaced)
        } else if base_name.starts_with("Helvetica")
            || base_name.starts_with("Arial")
            || base_name.starts_with("LiberationSans")
        {
            pick(&HELVETICA, &HELVETICA_BOLD)
        } else if base_name.starts_with("Times") || base_name.starts_with("LiberationSerif") {
            pick(&TIMES, &TIMES_BOLD)
        } else {
            None
        }
    }

    /// Advance width of `c` in thousandths of an em.
    pub(crate) fn width(self, c: char) -> f32 {
        let table = match self {
            Self::Monospaced => return 600.0,
            Self::Proportional(table) => table,
        };
        let lookup = |c: char| {
            let index = u32::from(c).checked_sub(0x20)?;
            table.get(usize::try_from(index).ok()?).copied()
        };
        let fallback = if c.is_uppercase() { 'O' } else { 'o' };
        lookup(c).or_else(|| lookup(fallback)).map_or(DEFAULT_WIDTH, f32::from)
    }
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
    use super::*;

    #[test]
    fn picks_families() {
        let helvetica = StandardMetrics::for_font("Helvetica").unwrap();
        assert!((helvetica.width('W') - 944.0).abs() < f32::EPSILON);
        assert!((helvetica.width('i') - 222.0).abs() < f32::EPSILON);
        assert!((helvetica.width('~') - 584.0).abs() < f32::EPSILON);
        assert!((helvetica.width('\u{11F}') - 556.0).abs() < f32::EPSILON);
        let bold = StandardMetrics::for_font("Arial,Bold").unwrap();
        assert!((bold.width('b') - 611.0).abs() < f32::EPSILON);
        let times = StandardMetrics::for_font("Times-Italic").unwrap();
        assert!((times.width(' ') - 250.0).abs() < f32::EPSILON);
        assert_eq!(StandardMetrics::for_font("Courier-Bold"), Some(StandardMetrics::Monospaced));
        assert!((StandardMetrics::Monospaced.width('x') - 600.0).abs() < f32::EPSILON);
        assert_eq!(StandardMetrics::for_font("ZapfDingbats"), None);
        assert_eq!(StandardMetrics::for_font("Symbol"), None);
    }
}
