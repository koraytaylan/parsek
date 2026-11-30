//! The extraction schema (a spreadsheet's columns) and the header heuristic
//! that decides how many rows a document produces.
//!
//! The heuristic matches column headers against a compact multilingual
//! keyword table. Matching works on whole words of the case- and
//! diacritic-folded header, so `Quantity` and `Qty.` match while
//! `Qualification` does not, and a lone `Description` column (common in
//! one-row-per-invoice ledgers) is not enough to switch to line items.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::concept::infer_kind;
use crate::layout::{ISSUER_KEY, RECIPIENT_KEY};
use crate::text::{sanitize_label, words};
use crate::value::Kind;

/// The columns to extract and how many rows a document produces.
#[derive(Clone, Debug, PartialEq)]
pub struct Schema {
    /// The columns, in sheet order. Every extracted [`Record`](crate::Record)
    /// has one value per field, in this order.
    pub fields: Vec<Field>,
    /// Row granularity policy; [`Granularity::Auto`] is resolved by
    /// [`resolve_granularity`].
    pub granularity: Granularity,
}

/// One column of the target spreadsheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The column header, shown to the model verbatim (after removing
    /// control characters). Headers are untrusted user data.
    pub name: String,
    /// The kind of data the column holds.
    pub kind: Kind,
    /// Recent values of this column in canonical text form, most recent
    /// first. The prompt shows up to three of them as formatting examples.
    pub examples: Vec<String>,
}

impl Field {
    /// A field without examples.
    pub fn new(name: impl Into<String>, kind: Kind) -> Self {
        Self { name: name.into(), kind, examples: Vec::new() }
    }
}

/// How many records one document produces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Granularity {
    /// Decide from the column headers with [`resolve_granularity`].
    #[default]
    Auto,
    /// Exactly one record per document.
    PerDocument,
    /// One record per line item, repeating document-level fields.
    PerLineItem,
}

/// Header phrases (folded, whole words) that denote a quantity.
const QUANTITY: &[&str] = &[
    // English
    "quantity",
    "qty",
    "qnty",
    "pcs",
    "pieces",
    "units",
    "no of units",
    "number of units",
    // German
    "menge",
    "anzahl",
    "stuck",
    "stk",
    "stuckzahl",
    // French
    "quantite",
    "qte",
    // Spanish
    "cantidad",
    "cant",
    "uds",
    "unidades",
    // Italian
    "quantita",
    "qta",
    "q ta",
    "pezzi",
    // Dutch
    "aantal",
    "hoeveelheid",
    "stuks",
    // Portuguese
    "quantidade",
    "qtd",
    "qtde",
    // Turkish
    "miktar",
    "miktari",
    "adet",
];

/// Header phrases that denote a per-unit price.
const UNIT_PRICE: &[&str] = &[
    // English
    "unit price",
    "unit cost",
    "price per unit",
    "price each",
    "unit rate",
    "rate",
    "price",
    // German
    "einzelpreis",
    "stuckpreis",
    "preis",
    "ep",
    "preis je einheit",
    // French
    "prix unitaire",
    "pu",
    "prix",
    // Spanish
    "precio unitario",
    "precio",
    // Italian
    "prezzo unitario",
    "prezzo",
    // Dutch
    "eenheidsprijs",
    "stukprijs",
    "prijs per stuk",
    "prijs",
    // Portuguese
    "preco unitario",
    "valor unitario",
    "preco",
    // Turkish
    "birim fiyat",
    "birim fiyati",
    "fiyat",
    "fiyati",
];

/// Header phrases that denote a line item's identity or description.
const ITEM: &[&str] = &[
    // English
    "item",
    "items",
    "line item",
    "description",
    "product",
    "article",
    "service",
    "sku",
    "part number",
    // German
    "artikel",
    "beschreibung",
    "bezeichnung",
    "position",
    "leistung",
    "produkt",
    "artikelbezeichnung",
    // French
    "designation",
    "produit",
    "libelle",
    // Spanish
    "articulo",
    "descripcion",
    "concepto",
    "producto",
    // Italian
    "articolo",
    "descrizione",
    "prodotto",
    // Dutch
    "omschrijving",
    "beschrijving",
    // Portuguese
    "artigo",
    "descricao",
    "produto",
    // Turkish
    "urun",
    "aciklama",
    "kalem",
    "hizmet",
    "urun adi",
];

/// `true` when some phrase of `table` occurs as a run of whole words in
/// `header_words`.
fn mentions(header_words: &[String], table: &[&str]) -> bool {
    table.iter().any(|phrase| {
        let phrase: Vec<&str> = phrase.split(' ').collect();
        header_words
            .windows(phrase.len())
            .any(|window| window.iter().zip(&phrase).all(|(a, b)| a == b))
    })
}

/// Resolves the schema's granularity: an explicit choice is returned as is;
/// [`Granularity::Auto`] becomes [`Granularity::PerLineItem`] when the
/// headers contain line-item signals — a quantity-like header **and** a
/// unit-price-like or item/description-like header — and
/// [`Granularity::PerDocument`] otherwise. Never returns `Auto`.
///
/// Keywords cover English, German, French, Spanish, Italian, Dutch,
/// Portuguese and Turkish and match whole words of the case- and
/// diacritic-folded header (`"Qté"`, `"Unit price (€)"`, `"Birim Fiyatı"`).
pub fn resolve_granularity(schema: &Schema) -> Granularity {
    if schema.granularity != Granularity::Auto {
        return schema.granularity;
    }
    let headers: Vec<Vec<String>> = schema.fields.iter().map(|f| words(&f.name)).collect();
    let any = |table: &[&str]| headers.iter().any(|h| mentions(h, table));
    if any(QUANTITY) && (any(UNIT_PRICE) || any(ITEM)) {
        Granularity::PerLineItem
    } else {
        Granularity::PerDocument
    }
}

/// The schema as extraction uses it: every [`Kind::Any`] field whose header
/// is recognised ([`infer_kind`](crate::infer_kind)) gets the inferred kind,
/// so an untyped `Invoice No` column is text and an untyped `Total` column a
/// number. Borrowed unchanged when nothing is inferred.
pub(crate) fn effective_schema(schema: &Schema) -> Cow<'_, Schema> {
    let inferred = |field: &Field| (field.kind == Kind::Any).then(|| infer_kind(&field.name));
    if schema.fields.iter().all(|f| inferred(f).is_none_or(|k| k == Kind::Any)) {
        return Cow::Borrowed(schema);
    }
    let mut owned = schema.clone();
    for field in &mut owned.fields {
        if let Some(kind) = inferred(field) {
            field.kind = kind;
        }
    }
    Cow::Owned(owned)
}

/// Longest column key, in characters.
const MAX_KEY_CHARS: usize = 100;

/// The JSON keys the model uses for the columns, in schema order: each
/// header sanitised (control characters removed, whitespace collapsed,
/// capped at 100 characters), empty headers named `Column N` (1-based
/// position), and duplicates disambiguated as `Name (2)`, `Name (3)`, … in
/// order of appearance; `_issuer` and `_recipient` are reserved for the
/// party facts and get a suffix too. Keys are unique; values map back by
/// position.
pub(crate) fn column_keys(schema: &Schema) -> Vec<String> {
    let mut keys: Vec<String> = Vec::with_capacity(schema.fields.len());
    // The party keys are reserved: a header with that name gets a suffix.
    let mut taken: HashSet<String> =
        [ISSUER_KEY, RECIPIENT_KEY].into_iter().map(str::to_owned).collect();
    // Next suffix to try per base name, so many identical headers stay linear.
    let mut next_suffix: HashMap<String, usize> = HashMap::new();
    for (index, field) in schema.fields.iter().enumerate() {
        let mut base = sanitize_label(&field.name, MAX_KEY_CHARS);
        if base.is_empty() {
            base = format!("Column {}", index + 1);
        }
        let mut key = base.clone();
        if taken.contains(&key) {
            let mut n = next_suffix.get(&base).copied().unwrap_or(2);
            loop {
                key = format!("{base} ({n})");
                n += 1;
                if !taken.contains(&key) {
                    break;
                }
            }
            next_suffix.insert(base, n);
        }
        taken.insert(key.clone());
        keys.push(key);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(headers: &[&str]) -> Schema {
        Schema {
            fields: headers.iter().map(|h| Field::new(*h, Kind::Any)).collect(),
            granularity: Granularity::Auto,
        }
    }

    #[test]
    fn granularity_heuristic() {
        use Granularity::{PerDocument as Doc, PerLineItem as Line};
        let cases: &[(&[&str], Granularity)] = &[
            (&["Date", "Invoice No", "Vendor", "Total"], Doc),
            (&["Date", "Description", "Amount"], Doc),
            (&["Date", "Description", "Qualification", "Amount"], Doc),
            (&["Quantity", "Total"], Doc),
            (&["Item", "Unit price", "Total"], Doc),
            (&["Date", "Item", "Quantity", "Amount"], Line),
            (&["Description", "Qty.", "Unit Price (€)", "Total"], Line),
            (&["Datum", "Artikel", "Menge", "Einzelpreis"], Line),
            (&["Bezeichnung", "Stück", "Preis"], Line),
            (&["Désignation", "Qté", "Prix unitaire HT"], Line),
            (&["Descripción", "Cantidad", "Precio unitario"], Line),
            (&["Descrizione", "Q.tà", "Prezzo"], Line),
            (&["Omschrijving", "Aantal", "Prijs"], Line),
            (&["Descrição", "Quantidade", "Preço unitário"], Line),
            (&["Ürün", "Miktar", "Birim Fiyatı"], Line),
            (&["Açıklama", "Adet", "Tutar"], Line),
            (&["Quantities", "Pricey"], Doc),
            (&["Unitprice", "Qtyx"], Doc),
        ];
        for (headers, expected) in cases {
            assert_eq!(resolve_granularity(&schema(headers)), *expected, "{headers:?}");
        }
    }

    #[test]
    fn explicit_granularity_wins() {
        let mut s = schema(&["Item", "Quantity", "Price"]);
        s.granularity = Granularity::PerDocument;
        assert_eq!(resolve_granularity(&s), Granularity::PerDocument);
        let mut s = schema(&["Total"]);
        s.granularity = Granularity::PerLineItem;
        assert_eq!(resolve_granularity(&s), Granularity::PerLineItem);
    }

    #[test]
    fn keys_are_sanitised_and_unique() {
        let s = schema(&[
            "Amount",
            "Amount",
            " ",
            "Amount (2)",
            "Amount",
            "Net\n\tAmount",
            "Tutar ₺",
            "",
        ]);
        assert_eq!(
            column_keys(&s),
            [
                "Amount",
                "Amount (2)",
                "Column 3",
                "Amount (2) (2)",
                "Amount (3)",
                "Net Amount",
                "Tutar ₺",
                "Column 8"
            ]
        );
        let long = "x".repeat(500);
        assert_eq!(column_keys(&schema(&[&long]))[0].len(), MAX_KEY_CHARS);
    }
}
