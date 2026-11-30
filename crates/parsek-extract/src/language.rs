//! The ledger's language, read from its column headers.
//!
//! Written values — summaries, classifications, the direction word — belong
//! in the language of the ledger, not of the document. Models do not follow
//! "the language of the column names" reliably, so the language is decided
//! here and named explicitly. Each language has a list of folded header words
//! that are characteristic of it (words shared by several of the covered
//! languages, such as `data`, `datum`, `fatura` or `cliente`, are left out);
//! the language with the most matching header words wins if it has at least
//! two and strictly more than any other. Otherwise the language is unknown
//! and nothing is said.

use crate::schema::Schema;
use crate::text::words;

/// A covered ledger language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    English,
    German,
    French,
    Spanish,
    Italian,
    Dutch,
    Portuguese,
    Turkish,
}

impl Language {
    /// The language's English name, as used in the prompt.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::German => "German",
            Self::French => "French",
            Self::Spanish => "Spanish",
            Self::Italian => "Italian",
            Self::Dutch => "Dutch",
            Self::Portuguese => "Portuguese",
            Self::Turkish => "Turkish",
        }
    }
}

/// Characteristic folded header words per language.
const VOCABULARY: &[(Language, &[&str])] = &[
    (
        Language::English,
        &[
            "date",
            "invoice",
            "number",
            "vendor",
            "supplier",
            "customer",
            "description",
            "net",
            "amount",
            "total",
            "currency",
            "due",
            "paid",
            "payment",
            "status",
            "category",
            "expense",
            "type",
            "reference",
            "order",
            "quantity",
            "unit",
            "price",
            "tax",
            "vat",
            "file",
            "source",
            "company",
            "name",
            "notes",
            "direction",
            "gross",
            "rate",
            "subtotal",
        ],
    ),
    (
        Language::German,
        &[
            "rechnung",
            "rechnungsdatum",
            "rechnungsnummer",
            "rechnungsnr",
            "lieferant",
            "kunde",
            "beschreibung",
            "bezeichnung",
            "betrag",
            "nettobetrag",
            "bruttobetrag",
            "netto",
            "brutto",
            "gesamt",
            "summe",
            "wahrung",
            "fallig",
            "falligkeitsdatum",
            "bezahlt",
            "zahlung",
            "zahlungsstatus",
            "zahlungsart",
            "kostenart",
            "belegart",
            "beleg",
            "bestellung",
            "bestellnummer",
            "menge",
            "einzelpreis",
            "mwst",
            "ust",
            "steuer",
            "steuersatz",
            "satz",
            "datei",
            "dateiname",
            "betreff",
            "buchung",
            "nr",
        ],
    ),
    (
        Language::French,
        &[
            "facture",
            "fournisseur",
            "montant",
            "ht",
            "ttc",
            "tva",
            "devise",
            "echeance",
            "paye",
            "statut",
            "categorie",
            "quantite",
            "prix",
            "unitaire",
            "objet",
            "libelle",
            "designation",
            "fichier",
            "taux",
            "commande",
            "client",
        ],
    ),
    (
        Language::Spanish,
        &[
            "fecha",
            "factura",
            "proveedor",
            "importe",
            "neto",
            "moneda",
            "vencimiento",
            "pagado",
            "estado",
            "cantidad",
            "precio",
            "descripcion",
            "concepto",
            "archivo",
            "tasa",
            "pedido",
            "emision",
        ],
    ),
    (
        Language::Italian,
        &[
            "fattura",
            "fornitore",
            "importo",
            "imponibile",
            "totale",
            "scadenza",
            "pagato",
            "stato",
            "quantita",
            "prezzo",
            "descrizione",
            "oggetto",
            "aliquota",
            "causale",
            "ordine",
        ],
    ),
    (
        Language::Dutch,
        &[
            "factuur",
            "factuurdatum",
            "factuurnummer",
            "leverancier",
            "klant",
            "bedrag",
            "btw",
            "totaal",
            "munt",
            "vervaldatum",
            "betaald",
            "omschrijving",
            "aantal",
            "prijs",
            "bestand",
            "tarief",
            "bestelling",
        ],
    ),
    (
        Language::Portuguese,
        &[
            "fornecedor",
            "valor",
            "liquido",
            "moeda",
            "vencimento",
            "descricao",
            "quantidade",
            "preco",
            "arquivo",
            "emissao",
            "imposto",
            "encomenda",
        ],
    ),
    (
        Language::Turkish,
        &[
            "tarih",
            "tarihi",
            "tutar",
            "tutari",
            "toplam",
            "toplami",
            "kdv",
            "para",
            "birimi",
            "aciklama",
            "satici",
            "alici",
            "musteri",
            "tedarikci",
            "vade",
            "odeme",
            "durumu",
            "durum",
            "matrah",
            "oran",
            "orani",
            "belge",
            "adet",
            "miktar",
            "birim",
            "fiyat",
            "fiyati",
            "cari",
            "kategori",
            "kategorisi",
            "yonu",
            "turu",
            "masraf",
            "gider",
            "kodu",
            "genel",
            "ara",
            "notu",
            "bilgi",
            "dosya",
            "siparis",
            "sozlesme",
            "faturasi",
        ],
    ),
];

/// The ledger language of `schema`, when its headers say so clearly.
pub(crate) fn ledger_language(schema: &Schema) -> Option<Language> {
    let header_words: Vec<String> = schema.fields.iter().flat_map(|f| words(&f.name)).collect();
    let mut counts: Vec<(Language, usize)> = VOCABULARY
        .iter()
        .map(|(language, vocabulary)| {
            (*language, header_words.iter().filter(|w| vocabulary.contains(&w.as_str())).count())
        })
        .collect();
    counts.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    match counts.as_slice() {
        [(language, best), (_, second), ..] if *best >= 2 && best > second => Some(*language),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Field, Granularity};
    use crate::value::Kind;

    fn schema(headers: &[&str]) -> Schema {
        Schema {
            fields: headers.iter().map(|h| Field::new(*h, Kind::Any)).collect(),
            granularity: Granularity::Auto,
        }
    }

    #[test]
    fn detects_the_ledger_language() {
        let cases: &[(&[&str], Option<Language>)] = &[
            (&["Date", "Invoice No", "Vendor", "Net", "VAT", "Total"], Some(Language::English)),
            (&["Rechnungsdatum", "Lieferant", "Nettobetrag", "MwSt.-Satz"], Some(Language::German)),
            (&["Date de facture", "Fournisseur", "Montant HT", "TVA"], Some(Language::French)),
            (&["Fecha", "Proveedor", "Importe neto", "Moneda"], Some(Language::Spanish)),
            (&["Data fattura", "Fornitore", "Imponibile", "Totale"], Some(Language::Italian)),
            (&["Factuurdatum", "Leverancier", "Bedrag", "BTW"], Some(Language::Dutch)),
            (
                &["Data de emissão", "Fornecedor", "Valor líquido", "Moeda"],
                Some(Language::Portuguese),
            ),
            (
                &["Fatura Tarihi", "Belge No", "Matrah", "KDV Oranı", "Para Birimi"],
                Some(Language::Turkish),
            ),
            (&["Datum", "Fatura", "Data"], None),
            (&["Notes"], None),
            (&[], None),
        ];
        for (headers, expected) in cases {
            assert_eq!(ledger_language(&schema(headers)), *expected, "{headers:?}");
        }
    }
}
