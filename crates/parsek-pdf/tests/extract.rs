//! Integration tests of the public API on generated and real-world PDFs.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::format_collect,
    reason = "tests"
)]

mod common;

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::{PdfBuilder, Rng, TempDir, fixture, helvetica, text_ops};
use parsek_pdf::{Document, Error, Options, extract, extract_bytes};

fn run(pdf: &[u8]) -> Result<Document, Error> {
    extract_bytes(pdf, &Options::default(), &AtomicBool::new(false))
}

fn page_text(pdf: &[u8]) -> String {
    let document = run(pdf).unwrap();
    assert_eq!(document.pages.len(), 1);
    document.pages[0].text.clone()
}

/// A one-page document with Helvetica as `/F1` and the given content.
fn one_page(content: &[u8]) -> Vec<u8> {
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content, "");
    pdf.finish()
}

/// An invoice table drawn cell by cell.
const TABLE: &[(f32, f32, f32, &str)] = &[
    (10.0, 50.0, 700.0, "Description"),
    (10.0, 250.0, 700.0, "Qty"),
    (10.0, 330.0, 700.0, "Unit"),
    (10.0, 430.0, 700.0, "Total"),
    (10.0, 50.0, 685.0, "Widget A"),
    (10.0, 250.0, 685.0, "2"),
    (10.0, 330.0, 685.0, "10.00"),
    (10.0, 430.0, 685.0, "20.00"),
    (10.0, 50.0, 670.0, "Gadget B"),
    (10.0, 250.0, 670.0, "1"),
    (10.0, 330.0, 670.0, "125.50"),
    (10.0, 430.0, 670.0, "125.50"),
];

fn words(line: &str) -> Vec<&str> {
    line.split("  ").map(str::trim).filter(|w| !w.is_empty()).collect()
}

#[test]
fn table_rows_stay_on_one_line_with_aligned_columns() {
    let text = page_text(&one_page(&text_ops("F1", TABLE)));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(words(lines[0]), ["Description", "Qty", "Unit", "Total"]);
    assert_eq!(words(lines[1]), ["Widget A", "2", "10.00", "20.00"]);
    assert_eq!(words(lines[2]), ["Gadget B", "1", "125.50", "125.50"]);
    // Left-aligned columns start at the same character position on every row.
    for row in &lines[1..] {
        assert_eq!(lines[0].find("Qty"), Some(row.find(char::is_numeric).unwrap()), "{text}");
        assert_eq!(lines[0].find("Total"), row.rfind(' ').map(|p| p + 1), "{text}");
    }
}

#[test]
fn reading_order_ignores_drawing_order() {
    let mut shuffled = TABLE.to_vec();
    let mut rng = Rng::new(7);
    for i in (1..shuffled.len()).rev() {
        shuffled.swap(i, rng.below(i + 1));
    }
    let in_order = page_text(&one_page(&text_ops("F1", TABLE)));
    assert_eq!(page_text(&one_page(&text_ops("F1", &shuffled))), in_order);
    // Bottom line first, right column before left.
    let text = page_text(&one_page(&text_ops(
        "F1",
        &[
            (10.0, 50.0, 100.0, "Footer note"),
            (10.0, 300.0, 700.0, "Right column"),
            (10.0, 50.0, 700.0, "Left column"),
        ],
    )));
    assert_eq!(words(text.lines().next().unwrap()), ["Left column", "Right column"]);
    assert_eq!(text.lines().last().unwrap(), "Footer note");
}

#[test]
fn slightly_offset_baselines_share_a_line() {
    // Cells of one row whose baselines differ by a fraction of the font size
    // (vertically centred cells of different sizes) stay on one line.
    let text = page_text(&one_page(&text_ops(
        "F1",
        &[
            (9.0, 50.0, 500.0, "Amount due"),
            (12.0, 300.0, 501.5, "EUR 99.00"),
            (9.0, 50.0, 480.0, "Next"),
        ],
    )));
    assert_eq!(words(text.lines().next().unwrap()), ["Amount due", "EUR 99.00"]);
}

#[test]
fn kerning_and_spacing_operators_are_honoured() {
    // TJ adjustments: small kerning keeps a word together, a large negative
    // adjustment opens a column gap; Tw widens word spaces, Tc spaces
    // letters, Tz scales horizontally, T* and ' move to the next line.
    let content = b"BT /F1 10 Tf 50 700 Td [(W) 80 (idget) -3000 (12.00)] TJ ET
        BT /F1 10 Tf 14 TL 50 650 Td 5 Tw (Net amount) Tj T* 0 Tw (second line) Tj (third line) ' ET
        BT /F1 10 Tf 50 600 Td 50 Tz (squeezed words) Tj ET
        BT /F1 10 Tf 50 550 Td 0 Tw 2 Tc (A B) Tj ET";
    let text = page_text(&one_page(content));
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(words(lines[0]), ["Widget", "12.00"], "{text}");
    assert_eq!(lines[1], "Net amount");
    assert_eq!(lines[2], "second line");
    assert_eq!(lines[3], "third line");
    assert_eq!(lines[4], "squeezed words");
    assert_eq!(lines[5], "A B");
}

#[test]
fn multiple_pages_are_numbered_and_separated_by_form_feeds() {
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    for n in 1..=3 {
        pdf.page(
            &format!("/Font << /F1 {font} 0 R >>"),
            &text_ops("F1", &[(12.0, 72.0, 700.0, &format!("Page number {n}"))]),
            "",
        );
    }
    let document = run(&pdf.finish()).unwrap();
    let numbers: Vec<u32> = document.pages.iter().map(|p| p.number).collect();
    assert_eq!(numbers, [1, 2, 3]);
    assert_eq!(document.text(), "Page number 1\n\u{c}\nPage number 2\n\u{c}\nPage number 3");
    assert_eq!(document.char_count(), 33);
}

#[test]
fn ligatures_and_special_spaces_are_normalised() {
    let mut pdf = PdfBuilder::new();
    let font = pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
         /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding \
         /Differences [1 /fi /fl /ffi /ff /space /f_f_l /uni00A0] >> >>",
    );
    let content =
        b"BT /F1 10 Tf 50 700 Td (o\x03ce \x01le \x02ow\x05e\x04ort\x07wa\x06e\xA0end) Tj ET";
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content, "");
    assert_eq!(page_text(&pdf.finish()), "office file flow effort waffle end");
}

/// A Type 0 font (`Identity-H`) whose `ToUnicode` `CMap` maps two-byte codes to
/// Turkish letters and the euro sign; ASCII goes through a `bfrange`.
fn type0_font(pdf: &mut PdfBuilder) -> usize {
    let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Test-UCS def /CMapType 2 def
1 begincodespacerange <0000> <FFFF> endcodespacerange
1 beginbfrange <0020> <007E> <0020> endbfrange
6 beginbfchar <0101> <011F> <0102> <015F> <0103> <0130> <0104> <0131> <0105> <20AC> <0106> <00660066> endbfchar
endcmap CMapName currentdict /CMap defineresource pop end end";
    let to_unicode = pdf.stream("", cmap, true);
    let descriptor = pdf.add("<< /Type /FontDescriptor /FontName /ABCDEF+TestSans /Flags 4 >>");
    let cid_font = pdf.add(format!(
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+TestSans \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
         /FontDescriptor {descriptor} 0 R /DW 600 /W [32 [278] 257 262 556] >>"
    ));
    pdf.add(format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+TestSans /Encoding /Identity-H \
         /DescendantFonts [{cid_font} 0 R] /ToUnicode {to_unicode} 0 R >>"
    ))
}

/// Encodes ASCII text and the special characters of [`type0_font`] as a hex
/// string of two-byte codes.
fn type0_hex(text: &str) -> String {
    let codes = text.chars().map(|c| match c {
        'ğ' => 0x101,
        'ş' => 0x102,
        'İ' => 0x103,
        'ı' => 0x104,
        '€' => 0x105,
        c => c as u32,
    });
    let hex: String = codes.map(|code| format!("{code:04X}")).collect();
    format!("<{hex}>")
}

#[test]
fn unicode_comes_from_to_unicode_cmaps() {
    let mut pdf = PdfBuilder::new();
    let font = type0_font(&mut pdf);
    let content = format!(
        "BT /F1 11 Tf 50 700 Td {} Tj ET BT /F1 11 Tf 50 680 Td [{} -4000 {}] TJ ET",
        type0_hex("Değişiklik İzmir ılık"),
        type0_hex("Toplam"),
        type0_hex("€1.250,00"),
    );
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content.as_bytes(), "");
    let text = page_text(&pdf.finish());
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Değişiklik İzmir ılık");
    assert_eq!(words(lines[1]), ["Toplam", "€1.250,00"]);
}

#[test]
fn rotated_pages_read_upright() {
    // A landscape page stored portrait: /Rotate 90 and text drawn along the
    // user-space y axis, so that it is upright on screen.
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    let content = b"BT /F1 12 Tf 0 1 -1 0 60 40 Tm (First line) Tj ET
        BT /F1 12 Tf 0 1 -1 0 60 400 Tm (Amount) Tj ET
        BT /F1 12 Tf 0 1 -1 0 80 40 Tm (Second line) Tj ET";
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content, "/Rotate 90");
    let text = page_text(&pdf.finish());
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(words(lines[0]), ["First line", "Amount"]);
    assert_eq!(lines[1], "Second line");
}

#[test]
fn rotated_runs_do_not_break_the_main_flow() {
    let mut content = text_ops("F1", TABLE);
    content.extend_from_slice(
        b"BT /F1 7 Tf 0 1 -1 0 20 300 Tm (Registered office: Example Str. 1, Berlin) Tj ET\n",
    );
    content
        .extend_from_slice(b"BT /F1 40 Tf 0.7071 0.7071 -0.7071 0.7071 150 300 Tm (PAID) Tj ET\n");
    let text = page_text(&one_page(&content));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(words(lines[0]), ["Description", "Qty", "Unit", "Total"], "{text}");
    assert_eq!(words(lines[1]), ["Widget A", "2", "10.00", "20.00"]);
    assert_eq!(words(lines[2]), ["Gadget B", "1", "125.50", "125.50"]);
    let rest = lines[3..].join("\n");
    assert!(rest.contains("Registered office: Example Str. 1, Berlin"), "{text}");
    assert!(rest.contains("PAID"), "{text}");
}

#[test]
fn form_xobjects_are_executed_with_their_matrix() {
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    let inner = pdf.stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 200 50] /Resources << /Font << /F1 {font} 0 R >> >>"),
        b"BT /F1 10 Tf 0 0 Td (Inner form text) Tj ET",
        true,
    );
    // The outer form draws itself again (a cycle) and the inner form.
    let outer = pdf.reserve();
    let outer_body = format!(
        "/Type /XObject /Subtype /Form /BBox [0 0 500 100] /Matrix [1 0 0 1 50 600] \
         /Resources << /Font << /F1 {font} 0 R >> /XObject << /Self {outer} 0 R /Inner {inner} 0 R >> >>"
    );
    let content =
        b"BT /F1 10 Tf 0 40 Td (Header from a form) Tj ET /Self Do q 1 0 0 1 0 20 cm /Inner Do Q";
    let data = common::zlib_stored(content);
    let mut body =
        format!("<< {outer_body} /Filter /FlateDecode /Length {} >>\nstream\n", data.len())
            .into_bytes();
    body.extend_from_slice(&data);
    body.extend_from_slice(b"\nendstream");
    pdf.set(outer, body);
    let image = pdf.stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8", b"\x00", false);
    pdf.page(
        &format!("/Font << /F1 {font} 0 R >> /XObject << /Fm {outer} 0 R /Im {image} 0 R >>"),
        b"/Im Do /Fm Do BT /F1 10 Tf 50 500 Td (Body text) Tj ET",
        "",
    );
    let text = page_text(&pdf.finish());
    assert_eq!(text, "Header from a form\nInner form text\n\nBody text");
}

#[test]
fn filled_form_fields_contribute_their_values() {
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    let appearance = pdf.stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources << /Font << /F1 {font} 0 R >> >>"),
        b"/Tx BMC BT /F1 10 Tf 2 5 Td (DE-4711) Tj ET EMC",
        false,
    );
    let hidden = pdf.stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources << /Font << /F1 {font} 0 R >> >>"),
        b"BT /F1 10 Tf 2 5 Td (hidden value) Tj ET",
        false,
    );
    let field = pdf.add(format!(
        "<< /Type /Annot /Subtype /Widget /Rect [200 695 300 715] /FT /Tx /AP << /N {appearance} 0 R >> >>"
    ));
    let hidden_field = pdf.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 2 /Rect [200 600 300 620] /AP << /N {hidden} 0 R >> >>"
    ));
    let content = text_ops("F1", &[(10.0, 50.0, 700.0, "Customer number:")]);
    pdf.page(
        &format!("/Font << /F1 {font} 0 R >>"),
        &content,
        &format!("/Annots [{field} 0 R {hidden_field} 0 R]"),
    );
    let text = page_text(&pdf.finish());
    assert_eq!(words(&text), ["Customer number:", "DE-4711"], "{text}");
}

#[test]
fn object_and_cross_reference_streams_are_read() {
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), &text_ops("F1", TABLE), "");
    let modern = pdf.finish_with_object_streams();
    assert_eq!(page_text(&modern), page_text(&one_page(&text_ops("F1", TABLE))));
}

#[test]
fn image_only_documents_report_no_text() {
    let mut pdf = PdfBuilder::new();
    let image = pdf.stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8", b"\x80", false);
    pdf.page(&format!("/XObject << /Scan {image} 0 R >>"), b"q 595 0 0 842 0 0 cm /Scan Do Q", "");
    pdf.page("", b"", "");
    match run(&pdf.finish()) {
        Err(error @ Error::NoText { pages: 2 }) => assert!(error.to_string().contains("OCR")),
        other => panic!("expected NoText, got {other:?}"),
    }
    // A few stray characters (a page number) do not count as text either.
    assert!(matches!(
        run(&one_page(b"BT /F1 9 Tf 300 30 Td (1/1) Tj ET")),
        Err(Error::NoText { pages: 1 })
    ));
}

#[test]
fn invisible_ocr_text_is_kept() {
    let text =
        page_text(&one_page(b"BT 3 Tr /F1 10 Tf 50 700 Td (Recognised scan text 123) Tj ET"));
    assert_eq!(text, "Recognised scan text 123");
}

#[test]
fn non_pdf_input_is_rejected() {
    assert!(matches!(run(b""), Err(Error::NotPdf)));
    assert!(matches!(run(b"Hello, this is plain text and not a PDF at all."), Err(Error::NotPdf)));
    // The start of an XLSX file (a ZIP archive).
    let xlsx = b"PK\x03\x04\x14\x00\x06\x00\x08\x00\x00\x00!\x00[Content_Types].xml";
    assert!(matches!(run(xlsx), Err(Error::NotPdf)));
    assert!(matches!(run(b"%PDF-1.7\ngarbage without objects"), Err(Error::Malformed(_))));
}

#[test]
fn truncated_files_fail_cleanly_or_yield_partial_text() {
    let full = std::fs::read(fixture("invoice_quartz.pdf")).unwrap();
    for cut in [10, 100, full.len() / 4, full.len() / 2, full.len() - 200, full.len() - 20] {
        match run(&full[..cut]) {
            Ok(document) => assert!(document.char_count() >= 16),
            Err(Error::Malformed(_) | Error::NoText { .. } | Error::NotPdf) => {}
            Err(other) => panic!("unexpected error at {cut}: {other:?}"),
        }
    }
}

#[test]
fn real_world_quartz_invoice() {
    let document =
        extract(&fixture("invoice_quartz.pdf"), &Options::default(), &AtomicBool::new(false))
            .unwrap();
    assert_eq!(document.pages.len(), 2);
    let page = &document.pages[0].text;
    let lines: Vec<&str> = page.lines().collect();
    assert_eq!(lines[0], "INVOICE / FATURA");
    let row = |label: &str| {
        *lines.iter().find(|l| l.starts_with(label)).unwrap_or_else(|| panic!("{label}\n{page}"))
    };
    assert_eq!(words(row("Description")), ["Description", "Qty", "Unit price", "Amount"]);
    assert_eq!(words(row("Widget A")), ["Widget A", "2", "10.00", "20.00"]);
    assert_eq!(words(row("Gadget")), ["Gadget ğşİı (special)", "1", "125.50", "125.50"]);
    assert_eq!(
        words(row("Office")),
        ["Office file service – workflow fix", "3", "40.00", "120.00"]
    );
    assert_eq!(words(row("Façade")), ["Façade cleaning für Büro", "12", "7.25", "87.00"]);
    assert_eq!(words(row("Örnek")), ["Örnek Yazılım Ltd. Şti.", "Bill to:"]);
    assert_eq!(
        words(lines.iter().find(|l| l.contains("Total EUR")).unwrap()),
        ["Total EUR", "€423.00"]
    );
    assert!(page.contains("IBAN: DE89 3704 0044 0532 0130 00 · BIC: COBADEFFXXX"));
    assert!(
        page.contains("Примечание: оплата в течение 14 дней · Σημείωση: πληρωμή εντός 14 ημερών")
    );
    // The vertical sidebar comes after the main text.
    assert_eq!(
        lines.last(),
        Some(&"Örnek Yazılım Ltd. Şti. · Ticaret Sicil No: 987654 · Mersis: 0123456789012345")
    );
    assert!(
        document.pages[1].text.starts_with("Terms and conditions\nPayment is due within 14 days")
    );
}

#[test]
fn encrypted_documents() {
    let plain = run(&std::fs::read(fixture("invoice_quartz.pdf")).unwrap()).unwrap();
    // Empty user password: opens transparently.
    let owner_only = std::fs::read(fixture("invoice_quartz_owner_only.pdf")).unwrap();
    assert_eq!(run(&owner_only).unwrap(), plain);

    let protected = std::fs::read(fixture("invoice_quartz_user_password.pdf")).unwrap();
    assert!(matches!(run(&protected), Err(Error::Encrypted)));
    let wrong = Options { password: Some("wrong".into()), ..Options::default() };
    assert!(matches!(
        extract_bytes(&protected, &wrong, &AtomicBool::new(false)),
        Err(Error::Encrypted)
    ));
    let right = Options { password: Some("parsek".into()), ..Options::default() };
    assert_eq!(extract_bytes(&protected, &right, &AtomicBool::new(false)).unwrap(), plain);
}

#[test]
fn size_and_page_limits_are_enforced() {
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    for _ in 0..3 {
        pdf.page(&format!("/Font << /F1 {font} 0 R >>"), &text_ops("F1", TABLE), "");
    }
    let bytes = pdf.finish();
    let two_pages = Options { max_pages: 2, ..Options::default() };
    assert!(matches!(
        extract_bytes(&bytes, &two_pages, &AtomicBool::new(false)),
        Err(Error::TooManyPages { pages: 3, limit: 2 })
    ));

    let small = Options { max_bytes: 100, ..Options::default() };
    let size = bytes.len() as u64;
    assert!(matches!(
        extract_bytes(&bytes, &small, &AtomicBool::new(false)),
        Err(Error::TooLarge { size: s, limit: 100 }) if s == size
    ));
    let dir = TempDir::new("limits");
    let path = dir.path().join("three pages.pdf");
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        extract(&path, &small, &AtomicBool::new(false)),
        Err(Error::TooLarge { limit: 100, .. })
    ));
    assert_eq!(
        extract(&path, &Options::default(), &AtomicBool::new(false)).unwrap().pages.len(),
        3
    );
    match extract(&dir.path().join("missing.pdf"), &Options::default(), &AtomicBool::new(false)) {
        Err(error @ Error::Io { .. }) => assert!(std::error::Error::source(&error).is_some()),
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn cancellation_is_honoured() {
    let bytes = one_page(&text_ops("F1", TABLE));
    assert!(matches!(
        extract_bytes(&bytes, &Options::default(), &AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
    // Polling inside long content streams is covered by the unit tests of
    // the interpreter, which can raise the flag deterministically mid-page.
}

#[test]
fn mutated_files_never_panic_or_hang() {
    let real = std::fs::read(fixture("invoice_quartz.pdf")).unwrap();
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    let cid = type0_font(&mut pdf);
    pdf.page(&format!("/Font << /F1 {font} 0 R /F2 {cid} 0 R >>"), &text_ops("F1", TABLE), "");
    let synthetic = pdf.finish_with_object_streams();

    let started = Instant::now();
    let mut rng = Rng::new(0x5eed);
    for round in 0..1500 {
        let source = if round % 4 == 0 { &real } else { &synthetic };
        let mut bytes = source.clone();
        match round % 3 {
            0 => bytes.truncate(rng.below(bytes.len())),
            1 => {
                for _ in 0..=rng.below(8) {
                    let at = rng.below(bytes.len());
                    bytes[at] = rng.next() as u8;
                }
            }
            _ => {
                let at = rng.below(bytes.len());
                let len = rng.below(64).min(bytes.len() - at);
                let junk: Vec<u8> = (0..rng.below(64)).map(|_| rng.next() as u8).collect();
                bytes.splice(at..at + len, junk);
            }
        }
        let _ = run(&bytes);
    }
    assert!(started.elapsed() < Duration::from_secs(10), "fuzz loop took {:?}", started.elapsed());
}

/// The reviewer's object-stream bomb layout: catalog, page tree and page
/// live in object stream 1 (dictionary `dict`, data `data`), indexed by a
/// cross-reference stream.
fn object_stream_document(dict: &str, data: &[u8]) -> Vec<u8> {
    let content = b"BT /F1 12 Tf 20 150 Td (Invoice 2026-001 Total 120.00 EUR) Tj ET";
    let mut out = b"%PDF-1.7\n".to_vec();
    let first = out.len();
    out.extend_from_slice(
        format!("1 0 obj\n<< {dict} /N 3 /Length {} >>\nstream\n", data.len()).as_bytes(),
    );
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let fifth = out.len();
    out.extend_from_slice(format!("5 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let sixth = out.len();
    let rows: [(u8, u32, u16); 7] = [
        (0, 0, 0xFFFF),
        (1, first as u32, 0),
        (2, 1, 0),
        (2, 1, 1),
        (2, 1, 2),
        (1, fifth as u32, 0),
        (1, sixth as u32, 0),
    ];
    let table: Vec<u8> = rows
        .iter()
        .flat_map(|(t, f, g)| [&[*t][..], &f.to_be_bytes(), &g.to_be_bytes()].concat())
        .collect();
    out.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XRef /Size 7 /W [1 4 2] /Root 2 0 R /Length {} >>\nstream\n",
            table.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&table);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{sixth}\n%%EOF\n").as_bytes());
    out
}

/// The uncompressed object-stream payload for [`object_stream_document`].
fn object_stream_payload() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 3 0 R >>",
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 5 0 R >>",
    ];
    let mut body = String::new();
    let mut offsets = Vec::new();
    for object in objects {
        offsets.push(body.len());
        body.push_str(object);
        body.push('\n');
    }
    let header = format!("2 {} 3 {} 4 {}\n", offsets[0], offsets[1], offsets[2]);
    format!("{header}{body}").into_bytes()
}

#[test]
fn object_stream_bombs_are_rejected_however_they_are_disguised() {
    // A valid object stream followed by 64 MiB of padding.
    let payload = object_stream_payload();
    let first = payload.iter().position(|&b| b == b'\n').unwrap() + 1;
    let mut plain = payload.clone();
    plain.resize(payload.len() + (65 << 20), b' ');
    let bomb = common::zero_bomb_after(&plain);
    let hex: Vec<u8> = bomb.iter().flat_map(|b| format!("{b:02x}").into_bytes()).collect();
    let pad = format!("/Pad ({}) ", "x".repeat(5000));
    let variants = [
        (format!("/Type /ObjStm /First {first} /Filter /FlateDecode"), bomb.clone()),
        (format!("/First {first} /Filter /FlateDecode"), bomb.clone()),
        (format!("/Type /ObjStm /First {first} /Filter [/ASCIIHexDecode /FlateDecode]"), hex),
        (format!("/Type /ObjStm {pad}/First {first} /Filter /FlateDecode"), bomb.clone()),
        (format!("/Type /ObjStm /First {first} /F /Fl /DP << /Predictor 12 /Columns 4 >>"), bomb),
    ];
    for (dict, data) in variants {
        let started = Instant::now();
        match run(&object_stream_document(&dict, &data)) {
            Err(Error::Malformed(reason)) => {
                assert!(reason.contains("safety limit"), "{dict}: {reason}");
            }
            other => panic!("{dict}: expected rejection, got {other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(20), "{dict}: {:?}", started.elapsed());
    }
    // The same document with an honest object stream reads fine.
    let honest = common::zero_bomb_after(&payload);
    let text = page_text(&object_stream_document(
        &format!("/Type /ObjStm /First {first} /Filter /FlateDecode"),
        &honest,
    ));
    assert_eq!(text, "Invoice 2026-001 Total 120.00 EUR");
}

#[test]
fn condensed_and_kerned_amounts_keep_their_digits() {
    let mut content = Vec::new();
    let mut y = 780;
    for tz in [100, 80, 60, 50, 45, 40, 36, 30] {
        content.extend_from_slice(
            format!("q BT /F1 10 Tf {tz} Tz 50 {y} Td (Tz{tz}: 1111 11.11 2200) Tj ET Q\n")
                .as_bytes(),
        );
        y -= 14;
    }
    for tc in ["0", "-1", "-2", "-3", "-3.5", "-4", "-6"] {
        content.extend_from_slice(
            format!("q BT /F1 10 Tf {tc} Tc 50 {y} Td (Tc{tc}: 1111 11.11 2200) Tj ET Q\n")
                .as_bytes(),
        );
        y -= 14;
    }
    content.extend_from_slice(
        format!("BT /F1 10 Tf 50 {y} Td [(1) 300 (1) 300 (.) 300 (5) 300 (0)] TJ ET\n").as_bytes(),
    );
    let text = page_text(&one_page(&content));
    let lines: Vec<String> =
        text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    for (line, label) in lines.iter().zip([
        "Tz100", "Tz80", "Tz60", "Tz50", "Tz45", "Tz40", "Tz36", "Tz30", "Tc0", "Tc-1", "Tc-2",
        "Tc-3", "Tc-3.5", "Tc-4", "Tc-6",
    ]) {
        // Spacing may collapse under heavy condensing; the characters may not.
        assert_eq!(line.replace(' ', ""), format!("{label}:111111.112200"), "{text}");
    }
    assert_eq!(lines.last().map(String::as_str), Some("11.50"), "{text}");
}

#[test]
fn cancellation_interrupts_one_huge_text_array() {
    let mut content = b"BT /F1 10 Tf 50 700 Td (Invoice total 12.00 EUR) Tj [".to_vec();
    content.extend(std::iter::repeat_n(&b"(a) "[..], 3_000_000).flatten());
    content.extend_from_slice(b"] TJ ET");
    let bytes = one_page(&content);
    let cancel = AtomicBool::new(false);
    let raised = std::sync::OnceLock::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            raised.set(Instant::now()).unwrap();
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let result = extract_bytes(&bytes, &Options::default(), &cancel);
        let latency = raised.get().map(Instant::elapsed);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(latency.is_some_and(|l| l < Duration::from_millis(250)), "{latency:?}");
    });
}

#[test]
fn shared_heavy_content_is_bounded_per_document() {
    // 200 pages that all draw one form, which fans out 50-fold ten levels
    // deep, and 200 pages that share one huge text array.
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    let mut next = None;
    for _ in 0..10 {
        let body = match next {
            None => b"BT /F1 10 Tf 50 650 Td (leaf) Tj ET".to_vec(),
            Some(_) => b"/X Do ".repeat(50),
        };
        let resources = next.map_or(String::new(), |n| format!("/XObject << /X {n} 0 R >>"));
        let form = pdf.stream(
            &format!("/Type /XObject /Subtype /Form /BBox [0 0 595 842] /Resources << /Font << /F1 {font} 0 R >> {resources} >>"),
            &body,
            false,
        );
        next = Some(form);
    }
    let top = next.unwrap();
    for _ in 0..200 {
        pdf.page(
            &format!("/Font << /F1 {font} 0 R >> /XObject << /X {top} 0 R >>"),
            b"BT /F1 10 Tf 50 700 Td (Invoice total 12.00 EUR) Tj ET /X Do",
            "",
        );
    }
    let fan_out = pdf.finish();
    let mut pdf = PdfBuilder::new();
    let font = helvetica(&mut pdf);
    let mut tj = b"BT /F1 10 Tf 50 700 Td [".to_vec();
    tj.extend(std::iter::repeat_n(&b"(a)"[..], 300_000).flatten());
    tj.extend_from_slice(b"] TJ ET");
    let content = pdf.stream("", &tj, true);
    for _ in 0..200 {
        let page = pdf.add(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
        ));
        pdf.push_page(page);
    }
    let shared = pdf.finish();
    for document in [fan_out, shared] {
        let started = Instant::now();
        assert!(matches!(run(&document), Err(Error::Malformed(_))));
        // Debug builds are far slower than release (about 0.1-0.4 s there).
        assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    }
}

/// A simple font with ligature glyphs at codes 1–4 (`fi`, `fl`, `ffi`, `ff`)
/// and 500-unit ASCII widths (space 250); `ligature_widths` gives the
/// declared widths of codes 1–4, `None` leaving them out of `/Widths`.
fn ligature_font(pdf: &mut PdfBuilder, ligature_widths: Option<[u32; 4]>) -> usize {
    let (first, mut widths) = match ligature_widths {
        Some(ligatures) => {
            (1, ligatures.iter().map(u32::to_string).chain((5..32).map(|_| "0".into())).collect())
        }
        None => (32, Vec::new()),
    };
    widths.extend((32..=126).map(|c| if c == 32 { "250".to_string() } else { "500".to_string() }));
    pdf.add(format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+BodyText /FirstChar {first} /Widths [{}] \
         /Encoding << /BaseEncoding /WinAnsiEncoding /Differences [1 /fi /fl /ffi /ff] >> >>",
        widths.join(" ")
    ))
}

/// The words of the ligature tests, as codes for [`ligature_font`].
const LIGATURE_WORDS: &[&[u8]] =
    &[b"O\x03ce", b"o\x03cial", b"\x02uid", b"P\x01zer", b"Rai\x04eisen"];
const LIGATURE_TEXT: &str = "Office official fluid Pfizer Raiffeisen";

/// Draws `words` glyph by glyph, each in its own text operation, laid out
/// with the *true* advances (ligatures 1.1 em, other glyphs 0.5 em, word
/// spaces 0.25 em) whatever the font declares — as producers that position
/// every glyph do.
fn per_glyph_ops(words: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut x = 50.0f32;
    for word in words {
        for &code in *word {
            out.extend_from_slice(
                format!("BT /F1 10 Tf {x} 700 Td <{code:02X}> Tj ET\n").as_bytes(),
            );
            x += if code < 5 { 11.0 } else { 5.0 };
        }
        out.extend_from_slice(format!("BT /F1 10 Tf {x} 700 Td ( ) Tj ET\n").as_bytes());
        x += 2.5;
    }
    out
}

fn ligature_page(font: usize, content: &[u8], pdf: &mut PdfBuilder) {
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content, "");
}

#[test]
fn ligatures_with_declared_widths_stay_inside_their_words() {
    let mut pdf = PdfBuilder::new();
    let font = ligature_font(&mut pdf, Some([500, 500, 750, 500]));
    let mut content = b"BT /F1 10 Tf 50 700 Td (".to_vec();
    content.extend_from_slice(&LIGATURE_WORDS.join(&b' '));
    content.extend_from_slice(b") Tj ET");
    ligature_page(font, &content, &mut pdf);
    assert_eq!(page_text(&pdf.finish()), LIGATURE_TEXT);
}

#[test]
fn ligatures_without_usable_widths_open_no_word_gap() {
    for widths in [Some([0, 0, 0, 0]), None] {
        // One operation per line: positions follow the declared (zero or
        // missing) widths, exactly as a viewer would place the glyphs.
        let mut pdf = PdfBuilder::new();
        let font = ligature_font(&mut pdf, widths);
        let mut content = b"BT /F1 10 Tf 50 700 Td (".to_vec();
        content.extend_from_slice(&LIGATURE_WORDS.join(&b' '));
        content.extend_from_slice(b") Tj ET");
        ligature_page(font, &content, &mut pdf);
        assert_eq!(page_text(&pdf.finish()), LIGATURE_TEXT, "{widths:?}");
        // One operation per glyph, placed with the glyphs' true widths.
        let mut pdf = PdfBuilder::new();
        let font = ligature_font(&mut pdf, widths);
        ligature_page(font, &per_glyph_ops(LIGATURE_WORDS), &mut pdf);
        assert_eq!(page_text(&pdf.finish()), LIGATURE_TEXT, "{widths:?}");
    }
}

#[test]
fn composite_fonts_map_one_glyph_to_a_ligature() {
    let mut pdf = PdfBuilder::new();
    let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
1 begincodespacerange <0000> <FFFF> endcodespacerange
1 beginbfrange <0020> <007E> <0020> endbfrange
4 beginbfchar <0201> <00660069> <0202> <006600660069> <0203> <FB02> <0204> <00660066> endbfchar
endcmap CMapName currentdict /CMap defineresource pop end end";
    let to_unicode = pdf.stream("", cmap, true);
    let cid_font = pdf.add(
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+Body \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
         /DW 500 /W [32 [250] 513 [520 780 530 560]] >>",
    );
    let font = pdf.add(format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+Body /Encoding /Identity-H \
         /DescendantFonts [{cid_font} 0 R] /ToUnicode {to_unicode} 0 R >>"
    ));
    let hex = |text: &str| -> String {
        text.chars()
            .map(|c| match c {
                '1' => "0201".to_string(),
                '3' => "0202".to_string(),
                '2' => "0203".to_string(),
                '4' => "0204".to_string(),
                c => format!("{:04X}", c as u32),
            })
            .collect()
    };
    let content = format!(
        "BT /F1 10 Tf 50 700 Td <{}> Tj ET BT /F1 10 Tf 50 680 Td [<{}> -40 <{}>] TJ ET",
        hex("O3ce o3cial 2uid"),
        hex("P1zer Rai"),
        hex("4eisen"),
    );
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content.as_bytes(), "");
    assert_eq!(page_text(&pdf.finish()), "Office official fluid\nPfizer Raiffeisen");
}

#[test]
fn space_glyphs_kerned_away_inside_a_word_are_ignored() {
    // As typeset by a professional layout program: a space glyph drawn after
    // the `fi` ligature and then cancelled by kerning (seen in a dictionary
    // PDF shipped with macOS), and groff's equivalent inside "eval".
    let mut pdf = PdfBuilder::new();
    let font = pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+BodyText /FirstChar 32 /LastChar 222 \
         /Widths [250 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \
         0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \
         0 500 500 444 500 444 333 500 500 278 278 500 278 778 500 500 500 500 333 389 278 500 500 722 500 500 444 \
         0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \
         0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 712] \
         /Encoding /MacRomanEncoding >>",
    );
    let content = b"BT /F1 10 Tf 50 700 Td [(identi\\336) 356 ( ) -106 (ed separately)] TJ ET
        BT /F1 10 Tf 50 680 Td [(The ev) 15 ( ) 235 (al builtin)] TJ ET";
    pdf.page(&format!("/Font << /F1 {font} 0 R >>"), content, "");
    assert_eq!(page_text(&pdf.finish()), "identified separately\nThe eval builtin");
}
