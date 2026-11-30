//! Recognition of common invoice column concepts from header text.
//!
//! A header such as `Net`, `Nettobetrag`, `Montant HT` or `Ara Toplam` means
//! the same thing in any ledger. Recognising it lets the crate
//!
//! * infer a column's [`Kind`] when the sheet gives no type evidence
//!   ([`infer_kind`]);
//! * add a few words of meaning to the column in the prompt, so small models
//!   stop confusing document-level amounts with line amounts;
//! * check related values against each other (net + tax = total).
//!
//! A wrong hint is worse than none, so recognition is precise rather than
//! eager. It works on the case- and diacritic-folded words of the header, in
//! English, German, French, Spanish, Italian, Dutch, Portuguese and Turkish:
//!
//! 1. **Alternatives.** The header is split into alternatives at `/` (unless
//!    both sides are single letters, as in `B/L`), `|` and the conjunctions
//!    `or`, `oder`, `ou`, `oppure`, `veya`.
//! 2. **Whole-segment match.** An alternative denotes a concept only when
//!    every word of it is accounted for: at least one of the concept's
//!    phrases occurs, and every remaining word is a modifier the concept
//!    allows — articles and prepositions, currency words and the concept's
//!    own modifiers (`no`/`number` for numbers, `name` for parties, `date`
//!    for dates, `amount`/`total` and tax qualifiers such as `excl. VAT` for
//!    amounts, document words such as `invoice` where the concept is about
//!    the document). A leftover content word disqualifies: `Invoice
//!    direction` is not the invoice number, `Phone no` is no number at all.
//!    Rules are tried from the most specific concept to the most general
//!    (`VAT rate` before `VAT`, `Total VAT` is a tax amount).
//! 3. **Combination.** If every alternative has the same concept, that is
//!    the concept. Vendor, customer and company alternatives together
//!    (`Partner / Vendor / Client`) mean [`Concept::Counterparty`],
//!    and an order or contract number next to another identifier means
//!    [`Concept::Reference`]. One recognised alternative among free-form
//!    ones (`Description / Internal remark`) gives the recognised concept, and the
//!    prompt hint mentions the others. A file alternative counts only when
//!    every alternative is about the file, so a description column is never
//!    reduced to the file name. Unrelated concepts together give no concept.

use crate::currency::is_currency_word;
use crate::schema::Granularity;
use crate::text::words;
use crate::value::Kind;

/// A well-known invoice column concept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Concept {
    /// The document's issue date.
    DocumentDate,
    /// The payment due date.
    DueDate,
    /// The document's own number (invoice number).
    DocumentNumber,
    /// The issuing company.
    Vendor,
    /// The recipient (bill-to).
    Customer,
    /// What was billed: a description, subject or item.
    Description,
    /// The document subtotal before tax.
    NetAmount,
    /// The total tax amount.
    TaxAmount,
    /// The tax rate in percent.
    TaxRate,
    /// The final amount including tax.
    TotalAmount,
    /// The currency.
    Currency,
    /// A line item's quantity.
    Quantity,
    /// A line item's unit price.
    UnitPrice,
    /// A line item's amount.
    LineAmount,
    /// Whether the document is paid.
    Paid,
    /// Another identifier: IBAN, tax id, customer or account number.
    Identifier,
    /// The source file name.
    SourceFile,
    /// The other party of the document: the party that is not the ledger's
    /// owner, by default the issuer.
    Counterparty,
    /// A short classification of what was billed (expense category).
    Category,
    /// The document's direction or type: incoming (purchase) or outgoing
    /// (sales), invoice or credit note.
    Direction,
    /// The payment status as text (`paid`, `open`, …).
    PaymentStatus,
    /// A reference number of another business document: order, contract,
    /// booking, position, agreement, bill of lading.
    Reference,
    /// The payment method (bank transfer, card, …).
    PaymentMethod,
}

impl Concept {
    /// The kind of value the concept holds. Identifiers, references and
    /// numbers of documents are text, never numbers, so separators and
    /// leading zeros survive.
    pub fn kind(self) -> Kind {
        match self {
            Self::DocumentDate | Self::DueDate => Kind::Date,
            Self::NetAmount
            | Self::TaxAmount
            | Self::TaxRate
            | Self::TotalAmount
            | Self::Quantity
            | Self::UnitPrice
            | Self::LineAmount => Kind::Number,
            Self::Paid => Kind::Boolean,
            Self::DocumentNumber
            | Self::Vendor
            | Self::Customer
            | Self::Description
            | Self::Currency
            | Self::Identifier
            | Self::SourceFile
            | Self::Counterparty
            | Self::Category
            | Self::Direction
            | Self::PaymentStatus
            | Self::Reference
            | Self::PaymentMethod => Kind::Text,
        }
    }

    /// `true` for concepts whose values are written rather than copied
    /// (summaries and classifications) or derived in code (counterparty,
    /// direction); the grounding check skips them.
    pub(crate) fn is_free_wording(self) -> bool {
        matches!(
            self,
            Self::Description
                | Self::Counterparty
                | Self::Category
                | Self::Direction
                | Self::PaymentStatus
                | Self::PaymentMethod
        )
    }

    /// A few words of meaning for the prompt, so small models do not
    /// confuse document-level values with line-item values. Counterparty and
    /// direction columns are derived in code and never shown to the model.
    pub(crate) fn hint(self, granularity: Granularity) -> &'static str {
        let line_items = granularity == Granularity::PerLineItem;
        match self {
            Self::DocumentDate => "issue date of the document",
            Self::DueDate => "payment due date",
            Self::DocumentNumber => {
                "the document's own number, copied exactly as printed with separators and \
                 leading zeros"
            }
            Self::Vendor | Self::Counterparty => {
                "name of the company that issued the document, without address"
            }
            Self::Customer => "name of the recipient, without address",
            Self::Description if line_items => "this item's description as printed",
            Self::Description => "a short summary of everything billed, not only the first item",
            Self::NetAmount => "document subtotal before tax, not a line amount",
            Self::TaxAmount => "total tax amount of the document, not the rate",
            Self::TaxRate => "tax rate in percent as printed",
            Self::TotalAmount => "final amount due including tax",
            Self::Currency => {
                "three-letter ISO 4217 code of the amount due (TL or ₺ → TRY, € → EUR, £ → GBP, \
                 $ → USD)"
            }
            Self::Quantity => "quantity of the item",
            Self::UnitPrice => "price per unit of the item",
            Self::LineAmount => "amount of the line item",
            Self::Paid => "true only if the document says it is paid",
            Self::Identifier => "copied exactly as printed",
            Self::SourceFile => "the file name",
            Self::Category => "a short classification of what was billed",
            Self::Direction => "incoming (purchase) or outgoing (sales)",
            Self::PaymentStatus => "payment status only if the document states it, else null",
            Self::Reference => {
                "a reference number of that kind as printed; null if the document has none"
            }
            Self::PaymentMethod => "payment method only if the document states it, else null",
        }
    }
}

/// Articles, prepositions and conjunctions: neutral in every concept.
const COMMON: &[&str] = &[
    "the", "a", "an", "of", "for", "per", "and", "at", "on", "in", "de", "der", "die", "das",
    "des", "dem", "den", "du", "d", "l", "la", "le", "les", "el", "los", "las", "il", "lo", "di",
    "del", "della", "dei", "van", "het", "een", "do", "da", "dos", "e", "y", "et", "und", "ve",
    "ile", "im", "en", "al", "au", "aux", "zum", "zur", "von", "vom", "pro", "o",
];
/// Words that turn a name into a number of it.
const NUMBER: &[&str] = &[
    "no", "nr", "n", "num", "number", "numbers", "nummer", "numero", "numara", "numarasi", "nro",
    "id",
];
/// Words that turn a party into its name.
const NAME: &[&str] =
    &["name", "names", "namen", "nom", "nombre", "nome", "naam", "adi", "unvan", "unvani", "isim"];
/// Date words.
const DATE: &[&str] = &["date", "datum", "fecha", "data", "tarih", "tarihi", "day", "dated"];
/// Amount words.
const AMOUNT: &[&str] = &[
    "amount", "total", "sum", "betrag", "summe", "gesamt", "montant", "importe", "importo",
    "bedrag", "valor", "tutar", "tutari", "toplam", "toplami", "value", "wert", "totale", "totaal",
];
/// Words naming the document itself.
const DOCUMENT: &[&str] = &[
    "invoice",
    "invoices",
    "document",
    "doc",
    "bill",
    "receipt",
    "rechnung",
    "rechnungs",
    "beleg",
    "facture",
    "factura",
    "fattura",
    "factuur",
    "fatura",
    "faturanin",
    "belge",
    "belgesi",
    "documento",
    "nota",
    "gutschrift",
    "avoir",
];
/// Words that name a tax.
const TAX: &[&str] = &[
    "vat",
    "tax",
    "taxes",
    "gst",
    "hst",
    "mwst",
    "ust",
    "umsatzsteuer",
    "mehrwertsteuer",
    "steuer",
    "tva",
    "taxe",
    "iva",
    "impuesto",
    "imposta",
    "btw",
    "imposto",
    "kdv",
    "vergi",
    "vergisi",
];
/// Words that say an amount includes tax.
const INCLUDING: &[&str] = &[
    "incl",
    "including",
    "inclusive",
    "with",
    "inkl",
    "inklusive",
    "ttc",
    "con",
    "incluido",
    "incluida",
    "compreso",
    "compresa",
    "inclusief",
    "incluso",
    "dahil",
];
/// Words that say an amount excludes tax.
const EXCLUDING: &[&str] = &[
    "excl",
    "excluding",
    "exclusive",
    "without",
    "before",
    "exkl",
    "ohne",
    "hors",
    "sin",
    "senza",
    "escluso",
    "exclusief",
    "zonder",
    "sem",
    "haric",
];
/// Net/gross qualifiers of prices.
const NET_GROSS: &[&str] = &["net", "gross", "netto", "brutto", "ht", "ttc", "neto", "liquido"];
/// Words naming payment.
const PAYMENT: &[&str] =
    &["payment", "zahlung", "zahlungs", "paiement", "pago", "pagamento", "betaling", "odeme"];
/// Words naming expenses.
const EXPENSE: &[&str] = &[
    "expense", "expenses", "cost", "costs", "spend", "kosten", "ausgaben", "aufwand", "depense",
    "depenses", "charge", "charges", "gasto", "gastos", "coste", "spesa", "spese", "costo",
    "costi", "uitgave", "uitgaven", "despesa", "despesas", "custo", "gider", "masraf", "harcama",
];

/// One recognition rule.
struct Rule {
    concept: Concept,
    /// Core phrases; at least one must occur.
    phrases: &'static [&'static str],
    /// Words that may accompany a phrase without changing its meaning.
    modifiers: &'static [&'static [&'static str]],
    /// When not empty, one of these words must occur.
    needs: &'static [&'static str],
}

const fn rule(
    concept: Concept,
    phrases: &'static [&'static str],
    modifiers: &'static [&'static [&'static str]],
) -> Rule {
    Rule { concept, phrases, modifiers, needs: &[] }
}

/// The rules, from the most specific concept to the most general.
const RULES: &[Rule] = &[
    rule(
        Concept::SourceFile,
        &[
            "file",
            "filename",
            "source",
            "datei",
            "dateiname",
            "quelle",
            "quelldatei",
            "fichier",
            "archivo",
            "fichero",
            "bestand",
            "bestandsnaam",
            "arquivo",
            "ficheiro",
            "dosya",
            "kaynak",
        ],
        &[
            NAME,
            &["pdf", "original", "path", "pfad", "chemin", "ruta", "percorso", "pad", "yolu"],
            DOCUMENT,
        ],
    ),
    rule(
        Concept::Identifier,
        &[
            "iban",
            "bic",
            "swift",
            "tax id",
            "tax number",
            "tax no",
            "vat id",
            "vat number",
            "vat no",
            "vat reg",
            "vat registration",
            "ust id",
            "ust idnr",
            "idnr",
            "steuernummer",
            "steuer nr",
            "steuer id",
            "siret",
            "siren",
            "nif",
            "cif",
            "partita iva",
            "codice fiscale",
            "kvk",
            "btw nummer",
            "cnpj",
            "cpf",
            "vkn",
            "tckn",
            "vergi no",
            "vergi numarasi",
            "vergi kimlik",
            "customer number",
            "customer no",
            "customer id",
            "account number",
            "kundennummer",
            "kunden nr",
            "numero client",
            "klantnummer",
            "musteri no",
            "musteri numarasi",
            "cari kod",
            "hesap no",
        ],
        &[NUMBER],
    ),
    rule(
        Concept::Reference,
        &[
            "reference",
            "ref",
            "order",
            "purchase order",
            "po",
            "contract",
            "booking",
            "position",
            "agreement",
            "bill of lading",
            "b l",
            "bl",
            "shipment",
            "consignment",
            "referenz",
            "bestellung",
            "bestellnummer",
            "auftrag",
            "auftragsnummer",
            "vertrag",
            "vertragsnummer",
            "buchung",
            "buchungsnummer",
            "konnossement",
            "commande",
            "bon de commande",
            "contrat",
            "reservation",
            "connaissement",
            "referencia",
            "pedido",
            "orden de compra",
            "contrato",
            "reserva",
            "conocimiento de embarque",
            "riferimento",
            "ordine",
            "contratto",
            "prenotazione",
            "polizza di carico",
            "referentie",
            "bestelling",
            "boeking",
            "cognossement",
            "encomenda",
            "conhecimento de embarque",
            "referans",
            "siparis",
            "sozlesme",
            "sozlesmesi",
            "rezervasyon",
            "konsimento",
            "pozisyon",
        ],
        &[NUMBER, &["purchase", "rate"]],
    ),
    rule(
        Concept::DueDate,
        &[
            "due",
            "due date",
            "pay by",
            "payable by",
            "fallig",
            "falligkeit",
            "falligkeitsdatum",
            "zahlbar bis",
            "zahlungsziel",
            "echeance",
            "date limite",
            "vencimiento",
            "scadenza",
            "vervaldatum",
            "vervaldag",
            "vencimento",
            "vade",
            "son odeme",
        ],
        &[DATE, PAYMENT, &["by", "bis", "until", "limite", "am"]],
    ),
    rule(
        Concept::PaymentMethod,
        &[
            "payment method",
            "payment type",
            "method of payment",
            "zahlungsart",
            "zahlungsweise",
            "zahlungsmethode",
            "mode de paiement",
            "moyen de paiement",
            "forma de pago",
            "metodo de pago",
            "modalita di pagamento",
            "metodo di pagamento",
            "betaalmethode",
            "betaalwijze",
            "forma de pagamento",
            "metodo de pagamento",
            "odeme sekli",
            "odeme yontemi",
            "odeme turu",
            "odeme tipi",
        ],
        &[],
    ),
    rule(
        Concept::PaymentStatus,
        &[
            "status",
            "zahlungsstatus",
            "statut",
            "estado",
            "stato",
            "betaalstatus",
            "situacao",
            "durum",
            "durumu",
        ],
        &[PAYMENT, DOCUMENT],
    ),
    rule(
        Concept::Paid,
        &[
            "paid",
            "settled",
            "bezahlt",
            "beglichen",
            "paye",
            "pagado",
            "pagada",
            "pagato",
            "saldato",
            "betaald",
            "odendi",
            "odenmis",
        ],
        &[&["is", "already", "bereits", "deja", "ya", "gia"]],
    ),
    Rule {
        concept: Concept::TaxRate,
        phrases: &[
            "rate",
            "percent",
            "percentage",
            "pct",
            "%",
            "satz",
            "steuersatz",
            "taux",
            "tasa",
            "porcentaje",
            "aliquota",
            "tarief",
            "percentual",
            "taxa",
            "oran",
            "orani",
        ],
        modifiers: &[TAX],
        needs: &[
            "vat",
            "tax",
            "taxes",
            "gst",
            "hst",
            "mwst",
            "ust",
            "umsatzsteuer",
            "mehrwertsteuer",
            "steuer",
            "tva",
            "taxe",
            "iva",
            "impuesto",
            "imposta",
            "btw",
            "imposto",
            "kdv",
            "vergi",
            "vergisi",
            "steuersatz",
        ],
    },
    Rule {
        concept: Concept::TotalAmount,
        phrases: INCLUDING,
        modifiers: &[TAX, AMOUNT, DOCUMENT],
        needs: TAX,
    },
    Rule {
        concept: Concept::NetAmount,
        phrases: EXCLUDING,
        modifiers: &[TAX, AMOUNT, DOCUMENT],
        needs: TAX,
    },
    rule(
        Concept::TaxAmount,
        &[
            "sales tax",
            "vat",
            "tax",
            "taxes",
            "gst",
            "hst",
            "mwst",
            "ust",
            "umsatzsteuer",
            "mehrwertsteuer",
            "steuer",
            "steuerbetrag",
            "tva",
            "taxe",
            "iva",
            "impuesto",
            "imposta",
            "btw",
            "imposto",
            "kdv",
            "vergi",
            "vergisi",
        ],
        &[AMOUNT, DOCUMENT],
    ),
    rule(
        Concept::LineAmount,
        &[
            "line total",
            "line amount",
            "item total",
            "item amount",
            "positionsbetrag",
            "zeilenbetrag",
            "gesamtpreis",
            "montant ligne",
            "total ligne",
            "importe linea",
            "total linea",
            "totale riga",
            "importo riga",
            "regelbedrag",
            "regeltotaal",
            "valor da linha",
            "total da linha",
            "satir tutari",
            "satir toplami",
        ],
        &[AMOUNT, TAX, EXCLUDING, NET_GROSS],
    ),
    rule(
        Concept::UnitPrice,
        &[
            "unit price",
            "unit cost",
            "price per unit",
            "price each",
            "unit rate",
            "einzelpreis",
            "stuckpreis",
            "preis je einheit",
            "prix unitaire",
            "pu",
            "precio unitario",
            "prezzo unitario",
            "eenheidsprijs",
            "stukprijs",
            "prijs per stuk",
            "preco unitario",
            "valor unitario",
            "birim fiyat",
            "birim fiyati",
        ],
        &[TAX, EXCLUDING, INCLUDING, NET_GROSS],
    ),
    rule(
        Concept::Quantity,
        &[
            "quantity",
            "qty",
            "qnty",
            "pcs",
            "pieces",
            "units",
            "menge",
            "anzahl",
            "stuck",
            "stk",
            "stuckzahl",
            "quantite",
            "qte",
            "cantidad",
            "cant",
            "uds",
            "unidades",
            "quantita",
            "qta",
            "q ta",
            "pezzi",
            "aantal",
            "hoeveelheid",
            "stuks",
            "quantidade",
            "qtd",
            "qtde",
            "miktar",
            "miktari",
            "adet",
        ],
        &[],
    ),
    rule(
        Concept::NetAmount,
        &[
            "net",
            "subtotal",
            "sub total",
            "netto",
            "nettobetrag",
            "nettosumme",
            "zwischensumme",
            "sous total",
            "ht",
            "montant ht",
            "neto",
            "base imponible",
            "imponibile",
            "subtotaal",
            "valor liquido",
            "liquido",
            "ara toplam",
            "matrah",
            "tax base",
            "taxable amount",
        ],
        &[AMOUNT, DOCUMENT, TAX, EXCLUDING],
    ),
    rule(
        Concept::TotalAmount,
        &[
            "total",
            "gross",
            "grand total",
            "amount due",
            "total due",
            "balance due",
            "amount payable",
            "payable",
            "brutto",
            "bruttobetrag",
            "gesamtbetrag",
            "rechnungsbetrag",
            "endbetrag",
            "summe",
            "zahlbetrag",
            "montant du",
            "montant ttc",
            "net a payer",
            "total a pagar",
            "totale",
            "totaal",
            "totaalbedrag",
            "te betalen",
            "valor total",
            "total geral",
            "toplam",
            "genel toplam",
            "odenecek tutar",
        ],
        &[AMOUNT, DOCUMENT, &["final", "grand", "overall", "due", "payable"]],
    ),
    rule(
        Concept::DocumentDate,
        &[
            "date",
            "datum",
            "fecha",
            "data",
            "tarih",
            "tarihi",
            "dated",
            "rechnungsdatum",
            "belegdatum",
            "ausstellungsdatum",
            "factuurdatum",
            "documentdatum",
        ],
        &[
            DOCUMENT,
            &[
                "issue",
                "issued",
                "issuing",
                "billing",
                "emission",
                "emision",
                "emissione",
                "emissao",
                "ausstellung",
                "duzenleme",
                "duzenlenme",
            ],
        ],
    ),
    rule(
        Concept::Direction,
        &[
            "direction",
            "document type",
            "invoice type",
            "type of document",
            "type of invoice",
            "belegart",
            "rechnungsart",
            "dokumentart",
            "type de document",
            "type de facture",
            "tipo de documento",
            "tipo de factura",
            "tipo documento",
            "tipo fattura",
            "tipo di documento",
            "direzione",
            "richting",
            "documenttype",
            "factuurtype",
            "sentido",
            "sens",
            "richtung",
            "yon",
            "yonu",
            "belge turu",
            "belge tipi",
            "fatura turu",
            "fatura tipi",
            "incoming outgoing",
            "eingang ausgang",
        ],
        &[DOCUMENT],
    ),
    rule(
        Concept::DocumentNumber,
        &[
            "invoice",
            "document",
            "doc",
            "bill",
            "receipt",
            "rechnung",
            "beleg",
            "facture",
            "factura",
            "fattura",
            "factuur",
            "fatura",
            "belge",
            "credit note",
            "gutschrift",
            "avoir",
            "rechnungsnummer",
            "rechnungsnr",
            "belegnummer",
            "belegnr",
            "factuurnummer",
            "factuurnr",
            "nota fiscal",
        ],
        &[NUMBER],
    ),
    rule(
        Concept::DocumentNumber,
        &["number", "no", "nr", "num", "nummer", "numero", "numara", "nro"],
        &[],
    ),
    rule(
        Concept::Category,
        &[
            "category",
            "categories",
            "kategorie",
            "categorie",
            "categoria",
            "kategori",
            "kategorisi",
            "classification",
            "expense type",
            "cost type",
            "cost category",
            "kostenart",
            "ausgabenart",
            "aufwandsart",
            "type de depense",
            "type de charge",
            "tipo de gasto",
            "tipo di spesa",
            "kostensoort",
            "tipo de despesa",
            "masraf turu",
            "gider turu",
            "harcama turu",
            "masraf tipi",
            "gider tipi",
        ],
        &[DOCUMENT, EXPENSE],
    ),
    rule(
        Concept::Currency,
        &[
            "currency",
            "curr",
            "ccy",
            "wahrung",
            "devise",
            "monnaie",
            "moneda",
            "divisa",
            "valuta",
            "munt",
            "moeda",
            "para birimi",
            "doviz",
        ],
        &[&["code", "iso", "kodu", "kod"]],
    ),
    rule(
        Concept::Counterparty,
        &[
            "counterparty",
            "counter party",
            "party",
            "business partner",
            "partner",
            "company",
            "firm",
            "firma",
            "sirket",
            "unternehmen",
            "societe",
            "empresa",
            "azienda",
            "bedrijf",
            "cari",
            "cari hesap",
            "geschaftspartner",
            "vertragspartner",
            "tiers",
            "contraparte",
            "controparte",
            "tegenpartij",
            "karsi taraf",
        ],
        &[NAME],
    ),
    rule(
        Concept::Customer,
        &[
            "customer",
            "client",
            "buyer",
            "bill to",
            "billed to",
            "recipient",
            "kunde",
            "empfanger",
            "rechnungsempfanger",
            "auftraggeber",
            "acheteur",
            "destinataire",
            "cliente",
            "comprador",
            "destinatario",
            "committente",
            "klant",
            "afnemer",
            "alici",
            "musteri",
        ],
        &[NAME],
    ),
    rule(
        Concept::Vendor,
        &[
            "vendor",
            "supplier",
            "seller",
            "issuer",
            "merchant",
            "payee",
            "biller",
            "lieferant",
            "verkaufer",
            "anbieter",
            "rechnungssteller",
            "fournisseur",
            "vendeur",
            "emetteur",
            "proveedor",
            "vendedor",
            "emisor",
            "fornitore",
            "venditore",
            "emittente",
            "leverancier",
            "verkoper",
            "fornecedor",
            "emitente",
            "satici",
            "tedarikci",
        ],
        &[NAME],
    ),
    rule(
        Concept::Description,
        &[
            "description",
            "subject",
            "details",
            "item",
            "items",
            "product",
            "service",
            "memo",
            "purpose",
            "beschreibung",
            "bezeichnung",
            "betreff",
            "artikel",
            "leistung",
            "verwendungszweck",
            "designation",
            "libelle",
            "objet",
            "produit",
            "descripcion",
            "concepto",
            "producto",
            "descrizione",
            "oggetto",
            "causale",
            "omschrijving",
            "onderwerp",
            "descricao",
            "assunto",
            "produto",
            "aciklama",
            "konu",
            "urun",
            "hizmet",
        ],
        &[DOCUMENT, &["short", "brief", "item", "line"]],
    ),
];

/// Header words that make a column a date (without a known concept).
const DATE_WORDS: &[&str] = &["date", "datum", "fecha", "data", "tarih", "tarihi"];

/// Header words that make a column a number (without a known concept).
const AMOUNT_WORDS: &[&str] = &[
    "amount", "sum", "betrag", "montant", "importe", "importo", "bedrag", "valor", "tutar",
    "tutari", "cost", "kosten", "cout", "coste", "costo", "custo", "maliyet", "price", "preis",
    "prix", "precio", "prezzo", "prijs", "preco", "fiyat", "fiyati",
];

/// Conjunctions that separate alternatives in a header.
const ALTERNATIVE_WORDS: &[&str] = &["or", "oder", "ou", "oppure", "veya"];

/// The folded words of one header alternative, without currency words; a
/// `%` sign counts as the word `%`.
fn segment_words(segment: &str) -> Vec<String> {
    let mut out: Vec<String> =
        words(segment).into_iter().filter(|w| !is_currency_word(w)).collect();
    if segment.contains('%') {
        out.push("%".to_owned());
    }
    out
}

/// Start and length of every occurrence of `phrase` in `words`.
fn phrase_positions(words: &[String], phrase: &str) -> Vec<(usize, usize)> {
    let parts: Vec<&str> = phrase.split(' ').collect();
    let len = parts.len();
    words
        .windows(len)
        .enumerate()
        .filter(|(_, window)| window.iter().zip(&parts).all(|(a, b)| a == b))
        .map(|(i, _)| (i, len))
        .collect()
}

impl Rule {
    /// `true` when the phrases and modifiers account for every word.
    fn matches(&self, words: &[String]) -> bool {
        if words.is_empty() {
            return false;
        }
        if !self.needs.is_empty() && !words.iter().any(|w| self.needs.contains(&w.as_str())) {
            return false;
        }
        let mut covered = vec![false; words.len()];
        let mut found = false;
        for phrase in self.phrases {
            for (start, len) in phrase_positions(words, phrase) {
                found = true;
                for slot in covered.iter_mut().skip(start).take(len) {
                    *slot = true;
                }
            }
        }
        found
            && words.iter().zip(&covered).all(|(word, &covered)| {
                covered
                    || COMMON.contains(&word.as_str())
                    || self.modifiers.iter().any(|group| group.contains(&word.as_str()))
            })
    }
}

/// The concept of one alternative.
fn segment_concept(segment: &str) -> Option<Concept> {
    let words = segment_words(segment);
    RULES.iter().find(|rule| rule.matches(&words)).map(|rule| rule.concept)
}

/// Splits a header into its alternatives (see the module documentation).
fn alternatives(header: &str) -> Vec<String> {
    let mut parts: Vec<String> = vec![String::new()];
    let chars: Vec<char> = header.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let split = match c {
            '|' => true,
            '/' => {
                // `B/L`, `A/S`: single letters on both sides are one word.
                let before = chars[..i].iter().rev().take_while(|c| c.is_alphanumeric()).count();
                let after = chars[i + 1..].iter().take_while(|c| c.is_alphanumeric()).count();
                !(before == 1 && after == 1)
            }
            _ => false,
        };
        if split {
            parts.push(String::new());
        } else if let Some(last) = parts.last_mut() {
            last.push(c);
        }
    }
    let mut out = Vec::new();
    for part in parts {
        let mut current = String::new();
        for word in part.split_whitespace() {
            if ALTERNATIVE_WORDS.contains(&crate::text::fold(word).as_str()) {
                out.push(std::mem::take(&mut current));
            } else {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(word);
            }
        }
        out.push(current);
    }
    out.retain(|p| !segment_words(p).is_empty());
    out
}

/// What recognition found for a header: the concept and the alternatives
/// of the header that do not denote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Analysis {
    pub(crate) concept: Concept,
    pub(crate) others: Vec<String>,
}

/// Recognises a header (see the module documentation).
pub(crate) fn analyse(header: &str) -> Option<Analysis> {
    let parts = alternatives(header);
    if parts.len() <= 1 {
        return segment_concept(header).map(|concept| Analysis { concept, others: Vec::new() });
    }
    let classified: Vec<(String, Option<Concept>)> = parts
        .into_iter()
        .map(|p| {
            let c = segment_concept(&p);
            (p, c)
        })
        .collect();
    let all_files = classified.iter().all(|(_, c)| *c == Some(Concept::SourceFile));
    if all_files {
        return Some(Analysis { concept: Concept::SourceFile, others: Vec::new() });
    }
    // A file alternative next to anything else is only a mention.
    let recognised: Vec<Concept> = {
        let mut distinct = Vec::new();
        for concept in classified.iter().filter_map(|(_, c)| *c) {
            if concept != Concept::SourceFile && !distinct.contains(&concept) {
                distinct.push(concept);
            }
        }
        distinct
    };
    let parties = [Concept::Vendor, Concept::Customer, Concept::Counterparty];
    let references = [Concept::Reference, Concept::Identifier];
    let concept = match recognised.as_slice() {
        [] => {
            return segment_concept(&header.replace(['/', '|'], " "))
                .map(|concept| Analysis { concept, others: Vec::new() });
        }
        [single] => *single,
        many if many.iter().all(|c| parties.contains(c)) => Concept::Counterparty,
        many if many.iter().all(|c| references.contains(c)) => Concept::Reference,
        _ => return None,
    };
    let related = |other: Concept| {
        other == concept
            || (parties.contains(&concept) && parties.contains(&other))
            || (references.contains(&concept) && references.contains(&other))
    };
    let others = classified
        .into_iter()
        .filter(|(_, c)| c.is_none_or(|c| !related(c)))
        .map(|(text, _)| text.trim().to_owned())
        .collect();
    Some(Analysis { concept, others })
}

/// The concept a column header denotes, or `None` when it is not
/// recognised with confidence.
///
/// Matching uses the case- and diacritic-folded words of the header against
/// multilingual phrase tables (English, German, French, Spanish, Italian,
/// Dutch, Portuguese, Turkish). A header with alternatives (`A / B`) is
/// classified per alternative and combined: the same concept everywhere
/// gives that concept; parties together (`Partner / Vendor / Client`)
/// give [`Concept::Counterparty`]; one recognised alternative among free
/// wording gives that concept; unrelated concepts give `None`. Within an
/// alternative every word must belong to the concept's phrase or to its
/// allowed modifiers, so `Invoice direction` is not the invoice number and
/// `Phone no` is not recognised; `Delivery date` is only known to be a date
/// ([`infer_kind`]).
pub fn concept(header: &str) -> Option<Concept> {
    analyse(header).map(|analysis| analysis.concept)
}

/// Infers a column's kind from its header alone: the kind of its
/// [`concept`] when recognised, `Date` for other date headers (`Delivery
/// date`), `Number` for other amount headers (`Amount`, `Betrag`), and
/// [`Kind::Any`] otherwise. Identifiers (invoice numbers, IBANs, …) are
/// always [`Kind::Text`].
pub fn infer_kind(header: &str) -> Kind {
    if let Some(concept) = concept(header) {
        return concept.kind();
    }
    let alternatives = alternatives(header);
    if alternatives.len() > 1 {
        return Kind::Any;
    }
    let header_words = segment_words(header);
    let has = |list: &[&str]| header_words.iter().any(|w| list.contains(&w.as_str()));
    if has(DATE_WORDS) {
        Kind::Date
    } else if has(AMOUNT_WORDS) {
        Kind::Number
    } else {
        Kind::Any
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::too_many_lines, reason = "tests: tables")]

    use super::*;
    use Concept as C;

    fn check(cases: &[(&str, Option<Concept>)]) {
        let failures: Vec<String> = cases
            .iter()
            .filter(|(header, expected)| concept(header) != *expected)
            .map(|(header, expected)| {
                format!("{header:?}: expected {expected:?}, got {:?}", concept(header))
            })
            .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn recognises_concepts_in_eight_languages() {
        check(&[
            ("Date", Some(C::DocumentDate)),
            ("Invoice Date", Some(C::DocumentDate)),
            ("Date of issue", Some(C::DocumentDate)),
            ("Rechnungsdatum", Some(C::DocumentDate)),
            ("Date de facture", Some(C::DocumentDate)),
            ("Fecha de emisión", Some(C::DocumentDate)),
            ("Data fattura", Some(C::DocumentDate)),
            ("Factuurdatum", Some(C::DocumentDate)),
            ("Data de emissão", Some(C::DocumentDate)),
            ("Fatura Tarihi", Some(C::DocumentDate)),
            ("Due Date", Some(C::DueDate)),
            ("Payment due date", Some(C::DueDate)),
            ("Fällig am", Some(C::DueDate)),
            ("Fälligkeitsdatum", Some(C::DueDate)),
            ("Date d'échéance", Some(C::DueDate)),
            ("Vencimiento", Some(C::DueDate)),
            ("Data di scadenza", Some(C::DueDate)),
            ("Vervaldatum", Some(C::DueDate)),
            ("Vade Tarihi", Some(C::DueDate)),
            ("Son Ödeme Tarihi", Some(C::DueDate)),
            ("Invoice No", Some(C::DocumentNumber)),
            ("Invoice #", Some(C::DocumentNumber)),
            ("Invoice number", Some(C::DocumentNumber)),
            ("Document No.", Some(C::DocumentNumber)),
            ("No.", Some(C::DocumentNumber)),
            ("Rechnungsnr.", Some(C::DocumentNumber)),
            ("N° facture", Some(C::DocumentNumber)),
            ("Número de factura", Some(C::DocumentNumber)),
            ("Numero fattura", Some(C::DocumentNumber)),
            ("Factuurnummer", Some(C::DocumentNumber)),
            ("Fatura No", Some(C::DocumentNumber)),
            ("Belge No", Some(C::DocumentNumber)),
            ("Vendor", Some(C::Vendor)),
            ("Supplier name", Some(C::Vendor)),
            ("Lieferant", Some(C::Vendor)),
            ("Fournisseur", Some(C::Vendor)),
            ("Proveedor", Some(C::Vendor)),
            ("Leverancier", Some(C::Vendor)),
            ("Satıcı", Some(C::Vendor)),
            ("Tedarikçi Adı", Some(C::Vendor)),
            ("Customer", Some(C::Customer)),
            ("Bill to", Some(C::Customer)),
            ("Kunde", Some(C::Customer)),
            ("Alıcı", Some(C::Customer)),
            ("Company", Some(C::Counterparty)),
            ("Firma", Some(C::Counterparty)),
            ("Business partner", Some(C::Counterparty)),
            ("Cari Hesap", Some(C::Counterparty)),
            ("Description", Some(C::Description)),
            ("Betreff", Some(C::Description)),
            ("Açıklama", Some(C::Description)),
            ("Net", Some(C::NetAmount)),
            ("Net (EUR)", Some(C::NetAmount)),
            ("Net Amount", Some(C::NetAmount)),
            ("Net (excl. VAT)", Some(C::NetAmount)),
            ("Subtotal", Some(C::NetAmount)),
            ("Nettobetrag", Some(C::NetAmount)),
            ("Montant HT", Some(C::NetAmount)),
            ("Amount excl. VAT", Some(C::NetAmount)),
            ("Ara Toplam", Some(C::NetAmount)),
            ("Matrah", Some(C::NetAmount)),
            ("VAT", Some(C::TaxAmount)),
            ("Tax amount", Some(C::TaxAmount)),
            ("VAT Amount", Some(C::TaxAmount)),
            ("MwSt.", Some(C::TaxAmount)),
            ("MwSt.-Betrag", Some(C::TaxAmount)),
            ("Total VAT", Some(C::TaxAmount)),
            ("TVA", Some(C::TaxAmount)),
            ("KDV", Some(C::TaxAmount)),
            ("KDV Tutarı", Some(C::TaxAmount)),
            ("VAT %", Some(C::TaxRate)),
            ("VAT rate", Some(C::TaxRate)),
            ("MwSt.-Satz", Some(C::TaxRate)),
            ("Steuersatz", Some(C::TaxRate)),
            ("Taux TVA", Some(C::TaxRate)),
            ("Tasa de IVA", Some(C::TaxRate)),
            ("Aliquota IVA", Some(C::TaxRate)),
            ("BTW tarief", Some(C::TaxRate)),
            ("KDV Oranı", Some(C::TaxRate)),
            ("Total", Some(C::TotalAmount)),
            ("Total incl. VAT", Some(C::TotalAmount)),
            ("Gross", Some(C::TotalAmount)),
            ("Grand Total", Some(C::TotalAmount)),
            ("Amount due", Some(C::TotalAmount)),
            ("Invoice total", Some(C::TotalAmount)),
            ("Rechnungsbetrag", Some(C::TotalAmount)),
            ("Bruttobetrag", Some(C::TotalAmount)),
            ("Montant TTC", Some(C::TotalAmount)),
            ("Totale", Some(C::TotalAmount)),
            ("Genel Toplam", Some(C::TotalAmount)),
            ("Currency", Some(C::Currency)),
            ("Currency code", Some(C::Currency)),
            ("Währung", Some(C::Currency)),
            ("Para Birimi", Some(C::Currency)),
            ("Qty", Some(C::Quantity)),
            ("Menge", Some(C::Quantity)),
            ("Unit price", Some(C::UnitPrice)),
            ("Unit price (net)", Some(C::UnitPrice)),
            ("Einzelpreis", Some(C::UnitPrice)),
            ("Birim Fiyat", Some(C::UnitPrice)),
            ("Line total", Some(C::LineAmount)),
            ("Gesamtpreis", Some(C::LineAmount)),
            ("Paid", Some(C::Paid)),
            ("Bezahlt", Some(C::Paid)),
            ("Payment status", Some(C::PaymentStatus)),
            ("Status", Some(C::PaymentStatus)),
            ("Zahlungsstatus", Some(C::PaymentStatus)),
            ("Ödeme Durumu", Some(C::PaymentStatus)),
            ("Payment method", Some(C::PaymentMethod)),
            ("Zahlungsart", Some(C::PaymentMethod)),
            ("Ödeme Şekli", Some(C::PaymentMethod)),
            ("IBAN", Some(C::Identifier)),
            ("VAT number", Some(C::Identifier)),
            ("USt-IdNr.", Some(C::Identifier)),
            ("Customer number", Some(C::Identifier)),
            ("Order No", Some(C::Reference)),
            ("PO Number", Some(C::Reference)),
            ("Purchase order", Some(C::Reference)),
            ("Bestellnummer", Some(C::Reference)),
            ("B/L Number", Some(C::Reference)),
            ("Contract No", Some(C::Reference)),
            ("Sipariş No", Some(C::Reference)),
            ("Sözleşme No", Some(C::Reference)),
            ("Rate agreement", Some(C::Reference)),
            ("Expense Category", Some(C::Category)),
            ("Category", Some(C::Category)),
            ("Kostenart", Some(C::Category)),
            ("Catégorie", Some(C::Category)),
            ("Masraf Türü", Some(C::Category)),
            ("Fatura Kategorisi", Some(C::Category)),
            ("Document type", Some(C::Direction)),
            ("Invoice type", Some(C::Direction)),
            ("Invoice direction", Some(C::Direction)),
            ("Belegart", Some(C::Direction)),
            ("Type de document", Some(C::Direction)),
            ("Fatura Yönü", Some(C::Direction)),
            ("Fatura Türü", Some(C::Direction)),
            ("Source File", Some(C::SourceFile)),
            ("PDF file", Some(C::SourceFile)),
            ("Dateiname", Some(C::SourceFile)),
        ]);
    }

    #[test]
    fn leftover_words_prevent_false_matches() {
        // Every header shares a word with some concept but means something
        // else: a wrong hint is worse than none.
        check(&[
            ("Phone no", None),
            ("Ship to", None),
            ("Telefonnummer", None),
            ("Numéro de téléphone", None),
            ("Telefon No", None),
            ("Delivery date", None),
            ("Lieferdatum", None),
            ("Date de livraison", None),
            ("Fecha de entrega", None),
            ("Data di consegna", None),
            ("Leverdatum", None),
            ("Data de entrega", None),
            ("Teslim Tarihi", None),
            ("Invoice address", None),
            ("Rechnungsadresse", None),
            ("Adresse de facturation", None),
            ("Fatura Adresi", None),
            ("Invoice language", None),
            ("Invoice note", None),
            ("Fatura Notu", None),
            ("File comment", None),
            ("Dateikommentar", None),
            ("Dosya Yorumu", None),
            ("Shipping cost", None),
            ("Versandkosten", None),
            ("Frais de port", None),
            ("Gastos de envío", None),
            ("Spese di spedizione", None),
            ("Verzendkosten", None),
            ("Custo de envio", None),
            ("Kargo Ücreti", None),
            ("Customer address", None),
            ("Supplier country", None),
            ("Lieferantenland", None),
            ("Müşteri Adresi", None),
            ("Tax office", None),
            ("Vergi Dairesi", None),
            ("Finanzamt", None),
            ("Project code", None),
            ("Proje Kodu / Maliyet Merkezi", None),
            ("Cost centre / Project", None),
            ("Auftrag / Projekt / Vertrag Nr.", Some(C::Reference)),
            ("Notes", None),
            ("Category / Due Date", None),
            ("Price", None),
            ("Amount", None),
            ("Qualification", None),
            ("Rate", None),
            ("%", None),
            ("Type", None),
            ("Line", None),
            ("", None),
            ("€", None),
        ]);
    }

    #[test]
    fn composite_headers() {
        check(&[
            ("Partner / Vendor / Client", Some(C::Counterparty)),
            ("Business partner | Supplier | Buyer name", Some(C::Counterparty)),
            ("Cari / Satıcı veya Alıcı", Some(C::Counterparty)),
            ("Lieferant / Kunde", Some(C::Counterparty)),
            ("Supplier or customer", Some(C::Counterparty)),
            ("Fournisseur ou client", Some(C::Counterparty)),
            ("Tedarikçi veya Müşteri", Some(C::Counterparty)),
            ("Supplier / Supplier name", Some(C::Vendor)),
            ("Description / Internal remark", Some(C::Description)),
            ("Beschreibung / Interner Vermerk", Some(C::Description)),
            ("Açıklama / Ek Bilgi", Some(C::Description)),
            ("Source file / PDF", Some(C::SourceFile)),
            ("File | Source", Some(C::SourceFile)),
            ("Order / Contract No", Some(C::Reference)),
            ("Bestellung / Buchung Nr.", Some(C::Reference)),
            ("Order no / Customer no", Some(C::Reference)),
            ("Ürün/Hizmet", Some(C::Description)),
            ("Net / Gross", None),
            ("Invoice No / Due Date", None),
            ("Vendor / Category", None),
        ]);
        let analysis = analyse("Description / Internal remark").unwrap();
        assert_eq!(analysis.others, ["Internal remark"]);
        assert_eq!(analyse("Auftrag / Projekt / Vertrag Nr.").unwrap().others, ["Projekt"]);
        assert!(analyse("Cari / Satıcı veya Alıcı").unwrap().others.is_empty());
    }

    #[test]
    fn splits_alternatives() {
        assert_eq!(alternatives("B/L Number"), ["B/L Number"]);
        assert_eq!(alternatives("Ürün/Hizmet"), ["Ürün", "Hizmet"]);
        assert_eq!(alternatives("A or B | C"), ["A", "B", "C"]);
        assert_eq!(alternatives("Supplier oder Kunde"), ["Supplier", "Kunde"]);
        assert_eq!(alternatives(" / Net / "), ["Net"]);
    }

    #[test]
    fn infers_kinds() {
        let cases: &[(&str, Kind)] = &[
            ("Date", Kind::Date),
            ("Delivery date", Kind::Date),
            ("Invoice No", Kind::Text),
            ("Fatura No", Kind::Text),
            ("IBAN", Kind::Text),
            ("Order No", Kind::Text),
            ("Total", Kind::Number),
            ("Amount", Kind::Number),
            ("Betrag (€)", Kind::Number),
            ("Price", Kind::Number),
            ("VAT %", Kind::Number),
            ("Paid", Kind::Boolean),
            ("Payment status", Kind::Text),
            ("Cari / Satıcı veya Alıcı", Kind::Text),
            ("Phone no", Kind::Any),
            ("Notes", Kind::Any),
            ("Proje Kodu / Maliyet Merkezi", Kind::Any),
            ("Category / Due Date", Kind::Any),
        ];
        for (header, expected) in cases {
            assert_eq!(infer_kind(header), *expected, "{header:?}");
        }
    }
}
