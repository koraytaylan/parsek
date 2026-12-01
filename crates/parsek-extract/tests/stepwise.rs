//! End-to-end tests of the stepwise answer through the public `extract`: the
//! real candidate finder and rules run, and a generator that follows an
//! intended answer stands in for the model. All companies are made up.

#![allow(clippy::unwrap_used, clippy::float_cmp, reason = "tests")]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use parsek_extract::{
    Document, Error, Extraction, Field, Free, GenerateRequest, Generated, Generator,
    GeneratorError, Granularity, Kind, Options, Picked, Record, Schema, Stepper, WarningKind,
    canonical, extract,
};

const INVOICE_EN: &str = "\
Brightwater Office Supplies Ltd
12 Harbour Road, Bristol BS1 4XY
VAT Reg. GB 123 4567 89

INVOICE
Invoice No: BW-2026-0117
Invoice date: 14 January 2026
Due date: 13 February 2026

Bill to:
Kestrel Analytics Ltd
4 Mill Lane, Leeds LS2 7AB

Description                 Qty   Unit price     Amount
A4 copier paper (box)        10       £24.50    £245.00
Toner cartridge TN-421        2       £89.90    £179.80
Desk organiser                3       £12.00     £36.00

Subtotal                                       £460.80
VAT 20%                                         £92.16
Total                                          £552.96

Paid by card on 14/01/2026 - thank you.
";

const INVOICE_DE: &str = "\
Nordwind Handelsgesellschaft mbH · Hafenstraße 7 · 20457 Hamburg
USt-IdNr.: DE 123456789

RECHNUNG
Rechnungsnummer: RE-2026-0042
Rechnungsdatum: 03.02.2026
Kundennummer: K-10023

An: Müller & Söhne GmbH, Lindenallee 3, 80331 München

Pos. Bezeichnung            Menge  Einzelpreis       Gesamt
1    Beratung (Std.)           12      95,00 €   1.140,00 €
2    Reisekosten pauschal       1     150,00 €     150,00 €

Nettobetrag                                     1.290,00 €
zzgl. 19 % USt.                                   245,10 €
Rechnungsbetrag                                 1.535,10 €

Zahlbar innerhalb von 14 Tagen ohne Abzug bis 17.02.2026.
";

const INVOICE_TR: &str = "\
Anadolu Yazılım A.Ş.
Vergi No: 1234567890

FATURA
Fatura No: ANY2026000000123
Fatura Tarihi: 21 Ocak 2026
Alıcı: Boğaziçi Lojistik Ltd. Şti.

Ürün/Hizmet            Miktar   Birim Fiyat          Tutar
Yazılım lisansı             5   1.200,00 TL    6.000,00 TL
Kurulum hizmeti             1     750,50 TL      750,50 TL

Ara Toplam                                     6.750,50 TL
KDV %20                                        1.350,10 TL
Genel Toplam                                   8.100,60 TL
";

/// A German credit note: the amounts are printed without minus signs.
const CREDIT_NOTE_DE: &str = "\
Nordwind Handelsgesellschaft mbH · Hafenstraße 7 · 20457 Hamburg
USt-IdNr.: DE 123456789

GUTSCHRIFT
Gutschriftsnummer: GS-2026-0007
Datum: 10.03.2026

Bezug: Rückgabe der Lieferung RE-2026-0042

Nettobetrag                                     250,00 €
zzgl. 19 % USt.                                  47,50 €
Gutschriftsbetrag                               297,50 €
";

/// A German invoice whose line items do not add up: 10 x 4.00 minus a
/// discount of 5.00 is 35.00, not 40.00.
const DISCOUNT_DE: &str = "\
Muster Druck GmbH · Druckerstraße 4 · 10115 Berlin

RECHNUNG
Rechnungsnummer: MD-7781
Rechnungsdatum: 05.03.2026

Pos. Bezeichnung        Menge  Einzelpreis   Rabatt     Gesamt
1    Flyer A5             100       0,50 €    0,00 €    50,00 €
2    Plakate A2            10       4,00 €    5,00 €    35,00 €

Nettobetrag                                              85,00 €
";

/// A German invoice with a withholding: the amount to pay is not net + tax.
const WITHHELD_DE: &str = "\
Küstenbau Planungs GmbH
RECHNUNG
Rechnungsnummer: KB-2026-0311
Rechnungsdatum: 12.03.2026

Leistung: Planungsleistungen Phase 3

Nettobetrag                     1.000,00 €
USt 21 %                          210,00 €
Rechnungsbetrag                 1.210,00 €
Einbehalt Sicherheitsleistung    -150,00 €
Zu zahlen                       1.060,00 €
";

const EN_STEPS: &str = r#"{"rows":[{"Date":"2026-01-14","Invoice No":"BW-2026-0117","Vendor":"Brightwater Office Supplies Ltd","Net":460.80,"VAT":92.16,"Total":552.96,"Currency":"GBP","Paid":true}]}"#;

const EN_STEPS_SPACED: &str = r#"{"rows":[{"Date": "2026-01-14", "Invoice No": "BW-2026-0117", "Vendor": "Brightwater Office Supplies Ltd", "Net": 460.80, "VAT": 92.16, "Total": 552.96, "Currency": "GBP", "Paid": true}]}"#;

const DE_STEPS: &str = r#"{"rows":[{"Rechnungsdatum":"2026-02-03","Rechnungsnummer":"RE-2026-0042","Lieferant":"Nordwind Handelsgesellschaft mbH","Nettobetrag":1290.00,"MwSt":245.10,"Bruttobetrag":1535.10,"Währung":"EUR","Fälligkeitsdatum":"2026-02-17"}]}"#;

const TR_STEPS: &str = r#"{"rows":[{"Fatura Tarihi":"2026-01-21","Fatura No":"ANY2026000000123","Satıcı":"Anadolu Yazılım A.Ş.","Matrah":6750.50,"KDV":1350.10,"Genel Toplam":8100.60,"Para Birimi":"TRY"}]}"#;

const DE_LINES_STEPS: &str = r#"{"rows":[{"Datum":"2026-02-03","Rechnungsnr.":"RE-2026-0042","Lieferant":"Nordwind Handelsgesellschaft mbH","Bezeichnung":"Beratung (Std.)","Menge":12,"Einzelpreis":95.00,"Gesamt":1140.00},{"Datum":"2026-02-03","Rechnungsnr.":"RE-2026-0042","Lieferant":"Nordwind Handelsgesellschaft mbH","Bezeichnung":"Reisekosten pauschal","Menge":1,"Einzelpreis":150.00,"Gesamt":150.00}]}"#;

const DISCOUNT_CLASSIC: &str = r#"{"rows":[{"Datum":"2026-03-05","Rechnungsnr.":"MD-7781","Lieferant":"Muster Druck GmbH","Bezeichnung":"Flyer A5","Menge":100,"Einzelpreis":0.5,"Rabatt":0,"Gesamt":50},{"Datum":"2026-03-05","Rechnungsnr.":"MD-7781","Lieferant":"Muster Druck GmbH","Bezeichnung":"Plakate A2","Menge":10,"Einzelpreis":4,"Rabatt":5,"Gesamt":35}]}"#;

const CREDIT_STEPS: &str = r#"{"rows":[{"Datum":"2026-03-10","Nettobetrag":-250.00,"MwSt":-47.50,"Bruttobetrag":-297.50}]}"#;

const WITHHELD_STEPS: &str =
    r#"{"rows":[{"Nettobetrag":1000.00,"USt":210.00,"Zu zahlen":1060.00}]}"#;

/// What the stepper saw of the intended answer, shared with the test.
#[derive(Default)]
struct Log {
    /// Number of choices that had more than one option.
    offers: usize,
    /// How far the intended answer was followed, in bytes.
    at: usize,
}

/// A generator that follows `answer` when asked for a stepwise answer and
/// returns `classic` when asked to generate.
struct Following {
    answer: String,
    classic: String,
    context: usize,
    steps_calls: usize,
    generate_calls: usize,
    log: Rc<RefCell<Log>>,
}

impl Following {
    fn new(answer: &str) -> Self {
        Self {
            answer: answer.to_owned(),
            classic: answer.to_owned(),
            context: 8192,
            steps_calls: 0,
            generate_calls: 0,
            log: Rc::default(),
        }
    }

    /// Whether the whole intended answer was written.
    fn consumed(&self) -> bool {
        self.log.borrow().at == self.answer.len()
    }

    /// Number of model choices between more than one option.
    fn offers(&self) -> usize {
        self.log.borrow().offers
    }
}

impl Generator for Following {
    fn context_tokens(&self) -> usize {
        self.context
    }

    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
        Ok((system.len() + user.len()).div_ceil(4) + 8)
    }

    fn generate(
        &mut self,
        _request: &GenerateRequest<'_>,
        _cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError> {
        self.generate_calls += 1;
        on_text(&self.classic);
        Ok(Generated { text: self.classic.clone(), truncated: false })
    }

    fn steps<'a>(
        &'a mut self,
        _system: &str,
        _user: &str,
    ) -> Result<Option<Box<dyn Stepper + 'a>>, GeneratorError> {
        self.steps_calls += 1;
        Ok(Some(Box::new(Stepping {
            answer: self.answer.clone(),
            at: 0,
            log: Rc::clone(&self.log),
        })))
    }
}

/// Follows the intended answer: the model always picks what the answer says
/// next, and writes the rest of a free value up to its closing quote.
struct Stepping {
    answer: String,
    at: usize,
    log: Rc<RefCell<Log>>,
}

impl Stepping {
    fn rest(&self) -> &str {
        &self.answer[self.at..]
    }

    fn advance(&mut self, len: usize) {
        self.at += len;
        self.log.borrow_mut().at = self.at;
    }
}

impl Stepper for Stepping {
    fn fixed(&mut self, text: &str) {
        assert!(self.rest().starts_with(text), "{text:?} is not at {:?}", self.rest());
        self.advance(text.len());
    }

    fn choose(
        &mut self,
        options: &[&str],
        min_listed: f32,
        _cancel: &AtomicBool,
    ) -> Result<Picked, GeneratorError> {
        if options.len() > 1 {
            self.log.borrow_mut().offers += 1;
        }
        if let Some(index) = options.iter().position(|option| self.rest().starts_with(option)) {
            self.advance(options[index].len());
            return Ok(Picked::Listed(index));
        }
        assert!(min_listed > 0.0, "{:?} is not among {options:?}", self.rest());
        let quoted =
            options.iter().all(|option| option.starts_with('"')) && self.rest().starts_with('"');
        let written = if quoted {
            self.advance(1);
            "\""
        } else {
            ""
        };
        Ok(Picked::Unlisted { written: written.to_owned() })
    }

    fn write(
        &mut self,
        free: Free,
        max_chars: usize,
        _cancel: &AtomicBool,
    ) -> Result<String, GeneratorError> {
        let rest = self.rest();
        let text: String = match free {
            Free::Text => {
                let end = rest.find('"').unwrap_or(rest.len());
                rest[..end].chars().take(max_chars).collect()
            }
            Free::Number => {
                rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect()
            }
        };
        self.advance(text.len());
        Ok(text)
    }
}

/// A stepper that is cancelled at its first question.
struct Cancelling;

impl Stepper for Cancelling {
    fn fixed(&mut self, _text: &str) {}

    fn choose(
        &mut self,
        _options: &[&str],
        _min_listed: f32,
        _cancel: &AtomicBool,
    ) -> Result<Picked, GeneratorError> {
        Err(GeneratorError::Cancelled)
    }

    fn write(
        &mut self,
        _free: Free,
        _max_chars: usize,
        _cancel: &AtomicBool,
    ) -> Result<String, GeneratorError> {
        Err(GeneratorError::Cancelled)
    }
}

/// A generator whose stepwise answer is cancelled.
struct CancelledSteps;

impl Generator for CancelledSteps {
    fn context_tokens(&self) -> usize {
        8192
    }

    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
        Ok((system.len() + user.len()).div_ceil(4) + 8)
    }

    fn generate(
        &mut self,
        _request: &GenerateRequest<'_>,
        _cancel: &AtomicBool,
        _on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError> {
        Err(GeneratorError::failed("generate must not be called"))
    }

    fn steps<'a>(
        &'a mut self,
        _system: &str,
        _user: &str,
    ) -> Result<Option<Box<dyn Stepper + 'a>>, GeneratorError> {
        Ok(Some(Box::new(Cancelling)))
    }
}

/// A generator with only the three required methods: no stepwise answer.
struct Plain {
    answer: String,
    calls: usize,
}

impl Generator for Plain {
    fn context_tokens(&self) -> usize {
        8192
    }

    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
        Ok((system.len() + user.len()).div_ceil(4) + 8)
    }

    fn generate(
        &mut self,
        _request: &GenerateRequest<'_>,
        _cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError> {
        self.calls += 1;
        on_text(&self.answer);
        Ok(Generated { text: self.answer.clone(), truncated: false })
    }
}

fn ledger_schema() -> Schema {
    Schema {
        fields: vec![
            Field::new("Date", Kind::Date),
            Field::new("Invoice No", Kind::Text),
            Field::new("Vendor", Kind::Text),
            Field::new("Net", Kind::Number),
            Field::new("VAT", Kind::Number),
            Field::new("Total", Kind::Number),
            Field::new("Currency", Kind::Text),
            Field::new("Paid", Kind::Boolean),
        ],
        granularity: Granularity::Auto,
    }
}

fn run(
    pages: &[&str],
    schema: &Schema,
    generator: &mut dyn Generator,
) -> (Result<Extraction, Error>, Vec<f32>) {
    let pages: Vec<String> = pages.iter().map(|p| (*p).to_owned()).collect();
    let document = Document { name: "invoice.pdf", pages: &pages };
    let mut progress = Vec::new();
    let result = extract(
        &document,
        schema,
        generator,
        &Options::default(),
        &AtomicBool::new(false),
        &mut |p| progress.push(p),
    );
    (result, progress)
}

fn texts(record: &Record) -> Vec<String> {
    record.values.iter().map(canonical).collect()
}

#[test]
fn english_invoice_is_answered_stepwise() {
    let mut generator = Following::new(EN_STEPS);
    let (result, _) = run(&[INVOICE_EN], &ledger_schema(), &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(generator.steps_calls, 1);
    assert_eq!(extraction.records.len(), 1);
    assert_eq!(
        texts(&extraction.records[0]),
        [
            "2026-01-14",
            "BW-2026-0117",
            "Brightwater Office Supplies Ltd",
            "460.8",
            "92.16",
            "552.96",
            "GBP",
            "true"
        ]
    );
    assert!(extraction.warnings.is_empty(), "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
    // VAT and Total follow from the triple of net, VAT and total, so they
    // are not asked; the remaining choices are a handful.
    assert!(generator.offers() <= 8, "{} choices with several options", generator.offers());
}

#[test]
fn english_invoice_spaced_style_is_answered_stepwise() {
    let mut generator = Following::new(EN_STEPS_SPACED);
    let (result, _) = run(&[INVOICE_EN], &ledger_schema(), &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(
        texts(&extraction.records[0]),
        [
            "2026-01-14",
            "BW-2026-0117",
            "Brightwater Office Supplies Ltd",
            "460.8",
            "92.16",
            "552.96",
            "GBP",
            "true"
        ]
    );
    assert!(extraction.warnings.is_empty(), "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
}

#[test]
fn german_invoice_is_answered_stepwise() {
    let schema = Schema {
        fields: vec![
            Field::new("Rechnungsdatum", Kind::Date),
            Field::new("Rechnungsnummer", Kind::Text),
            Field::new("Lieferant", Kind::Text),
            Field::new("Nettobetrag", Kind::Number),
            Field::new("MwSt", Kind::Number),
            Field::new("Bruttobetrag", Kind::Number),
            Field::new("Währung", Kind::Text),
            Field::new("Fälligkeitsdatum", Kind::Date),
        ],
        granularity: Granularity::Auto,
    };
    let mut generator = Following::new(DE_STEPS);
    let (result, _) = run(&[INVOICE_DE], &schema, &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(
        texts(&extraction.records[0]),
        [
            "2026-02-03",
            "RE-2026-0042",
            "Nordwind Handelsgesellschaft mbH",
            "1290",
            "245.1",
            "1535.1",
            "EUR",
            "2026-02-17"
        ]
    );
    assert!(extraction.warnings.is_empty(), "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
}

#[test]
fn turkish_invoice_is_answered_stepwise() {
    let schema = Schema {
        fields: vec![
            Field::new("Fatura Tarihi", Kind::Date),
            Field::new("Fatura No", Kind::Text),
            Field::new("Satıcı", Kind::Text),
            Field::new("Matrah", Kind::Number),
            Field::new("KDV", Kind::Number),
            Field::new("Genel Toplam", Kind::Number),
            Field::new("Para Birimi", Kind::Text),
        ],
        granularity: Granularity::Auto,
    };
    let mut generator = Following::new(TR_STEPS);
    let (result, _) = run(&[INVOICE_TR], &schema, &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(
        texts(&extraction.records[0]),
        [
            "2026-01-21",
            "ANY2026000000123",
            "Anadolu Yazılım A.Ş.",
            "6750.5",
            "1350.1",
            "8100.6",
            "TRY"
        ]
    );
    assert!(extraction.warnings.is_empty(), "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
}

#[test]
fn line_items_are_answered_stepwise() {
    let schema = Schema {
        fields: vec![
            Field::new("Datum", Kind::Date),
            Field::new("Rechnungsnr.", Kind::Text),
            Field::new("Lieferant", Kind::Text),
            Field::new("Bezeichnung", Kind::Text),
            Field::new("Menge", Kind::Number),
            Field::new("Einzelpreis", Kind::Number),
            Field::new("Gesamt", Kind::Number),
        ],
        granularity: Granularity::Auto,
    };
    let mut generator = Following::new(DE_LINES_STEPS);
    let (result, _) = run(&[INVOICE_DE], &schema, &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(extraction.granularity, Granularity::PerLineItem);
    assert_eq!(extraction.records.len(), 2);
    assert_eq!(
        texts(&extraction.records[1]),
        [
            "2026-02-03",
            "RE-2026-0042",
            "Nordwind Handelsgesellschaft mbH",
            "Reisekosten pauschal",
            "1",
            "150",
            "150"
        ]
    );
    assert!(extraction.warnings.is_empty(), "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
}

#[test]
fn line_items_that_do_not_add_up_are_answered_classically() {
    // Quantity times unit price is not the line total of the second line
    // (the discount is subtracted), so the items are not found and the
    // model writes the answer itself.
    let schema = Schema {
        fields: vec![
            Field::new("Datum", Kind::Date),
            Field::new("Rechnungsnr.", Kind::Text),
            Field::new("Lieferant", Kind::Text),
            Field::new("Bezeichnung", Kind::Text),
            Field::new("Menge", Kind::Number),
            Field::new("Einzelpreis", Kind::Number),
            Field::new("Rabatt", Kind::Number),
            Field::new("Gesamt", Kind::Number),
        ],
        granularity: Granularity::Auto,
    };
    let mut generator = Following::new(DISCOUNT_CLASSIC);
    let (result, _) = run(&[DISCOUNT_DE], &schema, &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.steps_calls, 0, "the stepwise answer does not apply");
    assert_eq!(generator.generate_calls, 1);
    assert_eq!(extraction.records.len(), 2);
    assert_eq!(texts(&extraction.records[1])[3], "Plakate A2");
    assert_eq!(texts(&extraction.records[1])[7], "35");
}

#[test]
fn value_not_offered_by_the_document_is_reported_as_unlisted() {
    let answer = EN_STEPS.replace("BW-2026-0117", "BW 2026 0117");
    let mut generator = Following::new(&answer);
    let (result, _) = run(&[INVOICE_EN], &ledger_schema(), &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(texts(&extraction.records[0])[1], "BW 2026 0117");
    let found = extraction
        .warnings
        .iter()
        .any(|w| w.kind == WarningKind::Unlisted && w.record == Some(0) && w.field == Some(1));
    assert!(found, "no Unlisted warning for record 0 field 1: {:?}", extraction.warnings);
}

#[test]
fn credit_note_without_minus_signs_is_answered_stepwise() {
    let schema = Schema {
        fields: vec![
            Field::new("Datum", Kind::Date),
            Field::new("Nettobetrag", Kind::Number),
            Field::new("MwSt", Kind::Number),
            Field::new("Bruttobetrag", Kind::Number),
        ],
        granularity: Granularity::Auto,
    };
    let mut generator = Following::new(CREDIT_STEPS);
    let (result, _) = run(&[CREDIT_NOTE_DE], &schema, &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(texts(&extraction.records[0])[1..], ["-250", "-47.5", "-297.5"]);
    let unlisted = extraction.warnings.iter().any(|w| w.kind == WarningKind::Unlisted);
    assert!(!unlisted, "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
}

#[test]
fn amount_to_pay_that_is_not_net_plus_tax_is_answered_stepwise() {
    let schema = Schema {
        fields: vec![
            Field::new("Nettobetrag", Kind::Number),
            Field::new("USt", Kind::Number),
            Field::new("Zu zahlen", Kind::Number),
        ],
        granularity: Granularity::Auto,
    };
    let mut generator = Following::new(WITHHELD_STEPS);
    let (result, _) = run(&[WITHHELD_DE], &schema, &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 0, "the stepwise path is taken");
    assert_eq!(texts(&extraction.records[0]), ["1000", "210", "1060"]);
    let unlisted = extraction.warnings.iter().any(|w| w.kind == WarningKind::Unlisted);
    assert!(!unlisted, "{:?}", extraction.warnings);
    assert!(generator.consumed(), "the intended answer was not followed to its end");
}

#[test]
fn generator_without_steps_answers_classically() {
    let mut generator = Plain { answer: EN_STEPS.to_owned(), calls: 0 };
    let (result, _) = run(&[INVOICE_EN], &ledger_schema(), &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.calls, 1);
    assert_eq!(
        texts(&extraction.records[0]),
        [
            "2026-01-14",
            "BW-2026-0117",
            "Brightwater Office Supplies Ltd",
            "460.8",
            "92.16",
            "552.96",
            "GBP",
            "true"
        ]
    );
    assert!(extraction.warnings.is_empty(), "{:?}", extraction.warnings);
}

#[test]
fn shortened_document_is_answered_classically() {
    let filler = "Delivery note line: assorted items\n".repeat(40);
    let mut pages = vec![INVOICE_EN.to_owned()];
    pages.extend((0..10).map(|_| filler.clone()));
    pages.push(
        "Total                                          £552.96\nEnd of invoice\n".to_owned(),
    );
    let page_refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    let mut generator = Following::new(EN_STEPS);
    generator.context = 3000;
    let (result, _) = run(&page_refs, &ledger_schema(), &mut generator);
    let extraction = result.unwrap();
    assert_eq!(generator.generate_calls, 1, "the classic answer is generated");
    assert_eq!(generator.steps_calls, 0, "the stepwise answer is not consulted");
    assert!(!generator.consumed());
    assert!(
        extraction.warnings.iter().any(|w| w.kind == WarningKind::DocumentTruncated),
        "{:?}",
        extraction.warnings
    );
}

#[test]
fn cancelled_stepwise_answer_is_reported_as_cancelled() {
    let mut generator = CancelledSteps;
    let (result, _) = run(&[INVOICE_EN], &ledger_schema(), &mut generator);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
}

#[test]
fn stepwise_progress_rises_from_zero_to_one() {
    let mut generator = Following::new(EN_STEPS);
    let (result, progress) = run(&[INVOICE_EN], &ledger_schema(), &mut generator);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(progress.first(), Some(&0.0), "{progress:?}");
    assert_eq!(progress.last(), Some(&1.0), "{progress:?}");
    assert!(progress.windows(2).all(|w| w[0] <= w[1]), "{progress:?}");
}

#[test]
fn stepwise_answer_is_deterministic() {
    let mut first_generator = Following::new(EN_STEPS);
    let (first, _) = run(&[INVOICE_EN], &ledger_schema(), &mut first_generator);
    let mut second_generator = Following::new(EN_STEPS);
    let (second, _) = run(&[INVOICE_EN], &ledger_schema(), &mut second_generator);
    assert_eq!(first.unwrap(), second.unwrap());
}
