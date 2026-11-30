//! Counterparty and direction, decided in code from two plain facts.
//!
//! Asking a small model to apply "the party that is not the owner" is not
//! reliable: it confuses who is who. So whenever the schema has a
//! counterparty or direction column, the model only extracts the issuing
//! company's name and the recipient's (bill-to) name, under two dedicated
//! keys, and this module derives the columns:
//!
//! * without an owner, the counterparty is the issuer and the direction is
//!   left empty (documents are assumed received, and a guess is worse than
//!   nothing);
//! * with an owner that matches the issuer only, the document is outgoing
//!   and the counterparty is the recipient;
//! * with an owner that matches the recipient only, the document is
//!   incoming and the counterparty is the issuer;
//! * with an owner that matches neither or both, the counterparty is the
//!   issuer, the direction is empty, and a [`WarningKind::OwnerNotFound`]
//!   warning asks the user to check the owner setting.
//!
//! # Name matching
//!
//! Both names are case- and diacritic-folded and split into alphanumeric
//! words; legal-form words (`GmbH`, `Ltd`, `A.Ş.`, `Inc.`, `S.A.`, `B.V.`,
//! …) and single letters are dropped. The names match when the words of one
//! are all contained in the other **and** they share at least one
//! distinctive word — three or more characters and not a generic business
//! word such as `trading`, `logistics`, `services`, `holding`, `ticaret`.
//! So `Acme` matches `ACME Trading Ltd.`, while `Nordic Logistics` and
//! `Baltic Logistics` do not match, and `Logistics` matches nothing.
//!
//! # Direction words
//!
//! The direction value reuses the column's own wording: an example (an
//! existing row's value) that denotes the same direction — recognised by the
//! words below in the eight covered languages — is copied verbatim.
//! Otherwise the standard word of the ledger's language is written:
//!
//! | Language   | Incoming | Outgoing |
//! |------------|----------|----------|
//! | English    | Incoming | Outgoing |
//! | German     | Eingang  | Ausgang  |
//! | French     | Achat    | Vente    |
//! | Spanish    | Recibida | Emitida  |
//! | Italian    | Passiva  | Attiva   |
//! | Dutch      | Inkoop   | Verkoop  |
//! | Portuguese | Entrada  | Saída    |
//! | Turkish    | Gelen    | Giden    |
//!
//! English is used when the ledger's language is unknown.

use crate::concept::Concept;
use crate::error::{Warning, WarningKind};
use crate::language::{Language, ledger_language};
use crate::layout::layout;
use crate::schema::Schema;
use crate::text::words;
use crate::value::Value;
use crate::{Options, Record};

/// The two parties of one record's document, as the model read them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parties {
    /// The issuing company's name.
    pub issuer: Option<String>,
    /// The recipient's (bill-to) name.
    pub recipient: Option<String>,
}

/// Which way a document goes, seen from the ledger's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Incoming,
    Outgoing,
}

/// Legal-form words, folded (multi-letter only; single letters are dropped
/// anyway, which covers `A.Ş.`, `S.A.`, `B.V.`, `N.V.`, `S.L.`, …).
const LEGAL_FORMS: &[&str] = &[
    "gmbh",
    "mbh",
    "ag",
    "kg",
    "ohg",
    "ug",
    "gbr",
    "ek",
    "ev",
    "se",
    "ltd",
    "limited",
    "llc",
    "llp",
    "inc",
    "incorporated",
    "corp",
    "corporation",
    "co",
    "plc",
    "sa",
    "sas",
    "sarl",
    "sasu",
    "sl",
    "slu",
    "srl",
    "spa",
    "snc",
    "bv",
    "nv",
    "vof",
    "lda",
    "ltda",
    "me",
    "eireli",
    "as",
    "sti",
    "ab",
    "oy",
    "aps",
    "kft",
    "pty",
    "pte",
    "sp",
    "zoo",
];

/// Generic business words that never identify a company on their own.
const GENERIC: &[&str] = &[
    "trading",
    "trade",
    "traders",
    "handel",
    "handels",
    "holding",
    "holdings",
    "group",
    "gruppe",
    "groupe",
    "grupo",
    "gruppo",
    "groep",
    "grup",
    "international",
    "intl",
    "global",
    "services",
    "service",
    "solutions",
    "logistics",
    "logistik",
    "logistique",
    "logistica",
    "lojistik",
    "consulting",
    "beratung",
    "systems",
    "technologies",
    "technology",
    "tech",
    "industries",
    "industrie",
    "industria",
    "sanayi",
    "ticaret",
    "company",
    "compagnie",
    "compania",
    "companhia",
    "sirketi",
    "sirket",
    "gesellschaft",
    "handelsgesellschaft",
    "enterprises",
    "enterprise",
    "partners",
    "and",
    "und",
    "et",
    "ve",
    "the",
    "of",
    "de",
    "der",
    "die",
    "del",
    "van",
];

/// The significant folded words of a company name.
fn name_words(name: &str) -> Vec<String> {
    words(name)
        .into_iter()
        .filter(|w| w.chars().count() > 1 && !LEGAL_FORMS.contains(&w.as_str()))
        .collect()
}

/// `true` when two company names denote the same company (see the module
/// documentation).
pub(crate) fn same_company(a: &str, b: &str) -> bool {
    let (a, b) = (name_words(a), name_words(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let contained = |small: &[String], large: &[String]| small.iter().all(|w| large.contains(w));
    let distinctive =
        a.iter().any(|w| w.chars().count() >= 3 && !GENERIC.contains(&w.as_str()) && b.contains(w));
    distinctive && (contained(&a, &b) || contained(&b, &a))
}

/// Folded words that denote an incoming (purchase) document.
const INCOMING_WORDS: &[&str] = &[
    "incoming",
    "inbound",
    "purchase",
    "purchases",
    "received",
    "payable",
    "expense",
    "eingang",
    "eingangsrechnung",
    "eingehend",
    "einkauf",
    "kreditor",
    "achat",
    "achats",
    "recue",
    "entrante",
    "recibida",
    "compra",
    "compras",
    "passiva",
    "acquisto",
    "acquisti",
    "ricevuta",
    "inkoop",
    "inkomend",
    "ontvangen",
    "entrada",
    "recebida",
    "gelen",
    "alis",
    "gider",
];
/// Folded words that denote an outgoing (sales) document.
const OUTGOING_WORDS: &[&str] = &[
    "outgoing",
    "outbound",
    "sales",
    "sale",
    "issued",
    "receivable",
    "revenue",
    "income",
    "ausgang",
    "ausgangsrechnung",
    "ausgehend",
    "verkauf",
    "debitor",
    "vente",
    "ventes",
    "emise",
    "sortante",
    "emitida",
    "venta",
    "ventas",
    "attiva",
    "vendita",
    "vendite",
    "emessa",
    "verkoop",
    "uitgaand",
    "saida",
    "venda",
    "vendas",
    "giden",
    "satis",
    "gelir",
];

/// The direction an example value denotes, if any.
fn example_direction(example: &str) -> Option<Direction> {
    let example_words = words(example);
    let has = |list: &[&str]| example_words.iter().any(|w| list.contains(&w.as_str()));
    match (has(INCOMING_WORDS), has(OUTGOING_WORDS)) {
        (true, false) => Some(Direction::Incoming),
        (false, true) => Some(Direction::Outgoing),
        _ => None,
    }
}

/// The word for `direction`: a matching example verbatim, else the
/// standard word of `language` (English when unknown).
pub(crate) fn direction_word(
    direction: Direction,
    examples: &[String],
    language: Option<Language>,
) -> String {
    if let Some(example) = examples.iter().find(|e| example_direction(e) == Some(direction)) {
        return example.trim().to_owned();
    }
    let (incoming, outgoing) = match language.unwrap_or(Language::English) {
        Language::English => ("Incoming", "Outgoing"),
        Language::German => ("Eingang", "Ausgang"),
        Language::French => ("Achat", "Vente"),
        Language::Spanish => ("Recibida", "Emitida"),
        Language::Italian => ("Passiva", "Attiva"),
        Language::Dutch => ("Inkoop", "Verkoop"),
        Language::Portuguese => ("Entrada", "Saída"),
        Language::Turkish => ("Gelen", "Giden"),
    };
    match direction {
        Direction::Incoming => incoming,
        Direction::Outgoing => outgoing,
    }
    .to_owned()
}

/// Counterparty and direction of one document.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) counterparty: Option<String>,
    pub(crate) direction: Option<Direction>,
    /// Set when an owner was given but could not be placed.
    pub(crate) warning: Option<String>,
}

/// Decides counterparty and direction from the parties and the owner.
pub(crate) fn resolve(parties: &Parties, owner: Option<&str>) -> Resolved {
    let issuer = parties.issuer.clone();
    let Some(owner) = owner.map(str::trim).filter(|o| !o.is_empty()) else {
        return Resolved { counterparty: issuer, direction: None, warning: None };
    };
    let matches = |party: &Option<String>| party.as_deref().is_some_and(|p| same_company(owner, p));
    match (matches(&parties.issuer), matches(&parties.recipient)) {
        (true, false) => Resolved {
            counterparty: parties.recipient.clone(),
            direction: Some(Direction::Outgoing),
            warning: None,
        },
        (false, true) => {
            Resolved { counterparty: issuer, direction: Some(Direction::Incoming), warning: None }
        }
        (both, _) => {
            let shown = |p: &Option<String>| p.as_deref().unwrap_or("—").to_owned();
            let message = format!(
                "The owner “{owner}” matches {} of this document's parties (issuer “{}”, \
                 recipient “{}”), so the counterparty was set to the issuer and the direction \
                 left empty. Check the owner setting.",
                if both { "both" } else { "neither" },
                shown(&parties.issuer),
                shown(&parties.recipient),
            );
            Resolved { counterparty: issuer, direction: None, warning: Some(message) }
        }
    }
}

/// Fills the derived counterparty and direction columns of `records` from
/// their `parties` and the `owner`, and returns the owner warnings (each
/// distinct message once). `schema` must be the effective schema.
pub(crate) fn derive(
    records: &mut [Record],
    parties: &[Parties],
    schema: &Schema,
    owner: Option<&str>,
) -> Vec<Warning> {
    let layout = layout(schema, &Options::default());
    let derived: Vec<(usize, Concept)> = layout
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.derived)
        .filter_map(|(i, c)| c.concept().map(|concept| (i, concept)))
        .collect();
    if derived.is_empty() {
        return Vec::new();
    }
    let language = ledger_language(schema);
    let mut warnings: Vec<Warning> = Vec::new();
    for (index, (record, parties)) in records.iter_mut().zip(parties).enumerate() {
        let resolved = resolve(parties, owner);
        for &(field, concept) in &derived {
            let value = match concept {
                Concept::Counterparty => resolved.counterparty.clone(),
                _ => resolved.direction.map(|direction| {
                    let examples = schema.fields.get(field).map_or(&[][..], |f| &f.examples[..]);
                    direction_word(direction, examples, language)
                }),
            };
            if let Some(slot) = record.values.get_mut(field) {
                *slot = value.map_or(Value::Null, Value::Text);
            }
        }
        if let Some(message) = resolved.warning
            && !warnings.iter().any(|w| w.message == message)
        {
            warnings.push(Warning {
                kind: WarningKind::OwnerNotFound,
                record: Some(index),
                field: None,
                message,
            });
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn company_names() {
        let same: &[(&str, &str)] = &[
            ("Acme", "ACME Trading Ltd."),
            ("Demir Ticaret A.Ş.", "DEMİR TİCARET ANONİM ŞİRKETİ"),
            ("Müller & Söhne GmbH", "Muller & Sohne"),
            ("Kestrel Analytics", "Kestrel Analytics Ltd"),
            ("Brandt & Vogel GmbH", "Brandt und Vogel"),
            ("Örnek Yazılım Ltd. Şti.", "Ornek Yazilim Limited Sirketi"),
            ("Nordwind Handelsgesellschaft mbH", "Nordwind"),
        ];
        for (a, b) in same {
            assert!(same_company(a, b), "{a} ~ {b}");
            assert!(same_company(b, a), "{b} ~ {a}");
        }
        let different: &[(&str, &str)] = &[
            ("Nordic Logistics", "Baltic Logistics"),
            ("Logistics", "Baltic Logistics Ltd"),
            ("Acme Trading", "Apex Trading"),
            ("Global Services GmbH", "Global Services Group Ltd and Partners"),
            ("Acme", "Acmeco Ltd"),
            ("", "Acme"),
            ("GmbH", "Acme GmbH"),
            ("A.Ş.", "Demir A.Ş."),
        ];
        for (a, b) in different {
            assert!(!same_company(a, b), "{a} !~ {b}");
        }
    }

    fn parties(issuer: &str, recipient: &str) -> Parties {
        Parties { issuer: Some(issuer.into()), recipient: Some(recipient.into()) }
    }

    #[test]
    fn resolves_counterparty_and_direction() {
        let p = parties("Bluefin Shipping Ltd", "Demir Ticaret A.Ş.");
        assert_eq!(
            resolve(&p, None),
            Resolved {
                counterparty: Some("Bluefin Shipping Ltd".into()),
                direction: None,
                warning: None
            }
        );
        assert_eq!(
            resolve(&p, Some("Demir Ticaret")),
            Resolved {
                counterparty: Some("Bluefin Shipping Ltd".into()),
                direction: Some(Direction::Incoming),
                warning: None
            }
        );
        assert_eq!(
            resolve(&p, Some("BLUEFIN SHIPPING")),
            Resolved {
                counterparty: Some("Demir Ticaret A.Ş.".into()),
                direction: Some(Direction::Outgoing),
                warning: None
            }
        );
        let lost = resolve(&p, Some("Kaya Gıda"));
        assert_eq!(lost.counterparty.as_deref(), Some("Bluefin Shipping Ltd"));
        assert_eq!(lost.direction, None);
        assert!(lost.warning.unwrap().contains("matches neither"));
        let both = resolve(&parties("Acme Ltd", "Acme GmbH"), Some("Acme"));
        assert!(both.warning.unwrap().contains("matches both"));
        assert_eq!(resolve(&p, Some("  ")).warning, None, "a blank owner is no owner");
        let missing = resolve(&Parties::default(), Some("Acme"));
        assert_eq!(missing.counterparty, None);
        assert!(missing.warning.is_some());
    }

    #[test]
    fn direction_words() {
        let examples = vec!["Alış Faturası".to_owned(), "Satış Faturası".to_owned()];
        assert_eq!(direction_word(Direction::Incoming, &examples, None), "Alış Faturası");
        assert_eq!(direction_word(Direction::Outgoing, &examples, None), "Satış Faturası");
        assert_eq!(direction_word(Direction::Incoming, &[], Some(Language::Turkish)), "Gelen");
        assert_eq!(direction_word(Direction::Outgoing, &[], Some(Language::German)), "Ausgang");
        assert_eq!(direction_word(Direction::Outgoing, &[], None), "Outgoing");
        let unrelated = vec!["Sonstiges".to_owned()];
        assert_eq!(
            direction_word(Direction::Incoming, &unrelated, Some(Language::Italian)),
            "Passiva"
        );
        assert_eq!(example_direction("Eingangsrechnung"), Some(Direction::Incoming));
        assert_eq!(example_direction("Facture de vente"), Some(Direction::Outgoing));
        assert_eq!(example_direction("in/out"), None);
    }
}
