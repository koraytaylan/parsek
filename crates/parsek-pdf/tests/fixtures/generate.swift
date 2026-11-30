// Generates the checked-in invoice fixtures with the macOS system PDF engine
// (Quartz), so that the tests exercise real-world font embedding: subset
// TrueType and CID fonts with ToUnicode CMaps, compressed streams and
// PDFKit encryption. All names, addresses, IBANs and amounts are made up.
//
// Usage (macOS only; the outputs are committed and read on every platform):
//   swiftc -O generate.swift -o /path/to/scratch/generate && /path/to/scratch/generate <output-dir>

import CoreGraphics
import CoreText
import Foundation
import PDFKit

let outputDirectory = URL(fileURLWithPath: CommandLine.arguments[1])

func font(_ name: String, _ size: CGFloat) -> CTFont {
    CTFontCreateWithName(name as CFString, size, nil)
}

let regular = font("Helvetica", 10)
let bold = font("Helvetica-Bold", 10)
let title = font("Helvetica-Bold", 20)
let small = font("Helvetica", 7)
let unicode = font("Arial Unicode MS", 9)

/// Draws `text` with its baseline origin at (x, y); `right` aligns the end of
/// the text at x instead.
func draw(_ ctx: CGContext, _ text: String, _ x: CGFloat, _ y: CGFloat, _ font: CTFont,
          right: Bool = false, angle: CGFloat = 0) {
    let attributes = [NSAttributedString.Key(kCTFontAttributeName as String): font]
    let line = CTLineCreateWithAttributedString(NSAttributedString(string: text, attributes: attributes))
    let width = right ? CGFloat(CTLineGetTypographicBounds(line, nil, nil, nil)) : 0
    ctx.saveGState()
    ctx.translateBy(x: x, y: y)
    ctx.rotate(by: angle)
    ctx.textPosition = CGPoint(x: -width, y: 0)
    CTLineDraw(line, ctx)
    ctx.restoreGState()
}

func invoice() -> Data {
    let data = NSMutableData()
    var box = CGRect(x: 0, y: 0, width: 595, height: 842)
    let consumer = CGDataConsumer(data: data as CFMutableData)!
    let ctx = CGContext(consumer: consumer, mediaBox: &box, nil)!

    ctx.beginPDFPage(nil)
    draw(ctx, "INVOICE / FATURA", 50, 780, title)
    for (i, line) in ["Örnek Yazılım Ltd. Şti.", "Büyükdere Cad. No: 7", "34394 Şişli / İstanbul",
                      "VKN: 1234567890"].enumerated() {
        draw(ctx, line, 50, 740 - CGFloat(i) * 14, regular)
    }
    draw(ctx, "Bill to:", 330, 740, bold)
    for (i, line) in ["Grüne Äpfel GmbH", "Straße des 17. Juni 1", "10623 Köln"].enumerated() {
        draw(ctx, line, 330, 726 - CGFloat(i) * 14, regular)
    }
    for (i, (label, value)) in [("Invoice No.:", "2026-0042"), ("Date:", "30.11.2026"),
                                ("Due date:", "15.12.2026")].enumerated() {
        draw(ctx, label, 330, 660 - CGFloat(i) * 14, regular)
        draw(ctx, value, 545, 660 - CGFloat(i) * 14, regular, right: true)
    }

    // The table is drawn column by column, as some report engines do.
    let rows = [("Widget A", "2", "10.00", "20.00"),
                ("Gadget ğşİı (special)", "1", "125.50", "125.50"),
                ("Office file service – workflow fix", "3", "40.00", "120.00"),
                ("Façade cleaning für Büro", "12", "7.25", "87.00")]
    draw(ctx, "Description", 50, 590, bold)
    draw(ctx, "Qty", 330, 590, bold, right: true)
    draw(ctx, "Unit price", 430, 590, bold, right: true)
    draw(ctx, "Amount", 545, 590, bold, right: true)
    ctx.setLineWidth(0.5)
    ctx.move(to: CGPoint(x: 50, y: 582)); ctx.addLine(to: CGPoint(x: 545, y: 582)); ctx.strokePath()
    for (i, row) in rows.enumerated() { draw(ctx, row.0, 50, 566 - CGFloat(i) * 16, regular) }
    for (i, row) in rows.enumerated() { draw(ctx, row.1, 330, 566 - CGFloat(i) * 16, regular, right: true) }
    for (i, row) in rows.enumerated() { draw(ctx, row.2, 430, 566 - CGFloat(i) * 16, regular, right: true) }
    for (i, row) in rows.enumerated() { draw(ctx, row.3, 545, 566 - CGFloat(i) * 16, regular, right: true) }

    for (i, (label, value, font)) in [("Subtotal", "352.50", regular), ("VAT 20%", "70.50", regular),
                                      ("Total EUR", "€423.00", bold)].enumerated() {
        draw(ctx, label, 430, 480 - CGFloat(i) * 14, font, right: true)
        draw(ctx, value, 545, 480 - CGFloat(i) * 14, font, right: true)
    }
    draw(ctx, "IBAN: DE89 3704 0044 0532 0130 00 · BIC: COBADEFFXXX", 50, 400, regular)
    draw(ctx, "Примечание: оплата в течение 14 дней · Σημείωση: πληρωμή εντός 14 ημερών", 50, 380, unicode)
    draw(ctx, "Örnek Yazılım Ltd. Şti. · Ticaret Sicil No: 987654 · Mersis: 0123456789012345",
         25, 150, small, angle: .pi / 2)
    draw(ctx, "Page 1 of 2", 297, 40, small)
    ctx.endPDFPage()

    ctx.beginPDFPage(nil)
    draw(ctx, "Terms and conditions", 50, 780, bold)
    draw(ctx, "Payment is due within 14 days of the invoice date.", 50, 760, regular)
    draw(ctx, "Late payments incur interest of 1.5% per month.", 50, 746, regular)
    draw(ctx, "Page 2 of 2", 297, 40, small)
    ctx.endPDFPage()
    ctx.closePDF()
    return data as Data
}

let plain = invoice()
try! plain.write(to: outputDirectory.appendingPathComponent("invoice_quartz.pdf"))
let document = PDFDocument(data: plain)!
// Only an owner password: opens without a password, like many bank statements.
precondition(document.write(to: outputDirectory.appendingPathComponent("invoice_quartz_owner_only.pdf"),
                            withOptions: [.ownerPasswordOption: "owner-secret"]))
precondition(document.write(to: outputDirectory.appendingPathComponent("invoice_quartz_user_password.pdf"),
                            withOptions: [.userPasswordOption: "parsek", .ownerPasswordOption: "owner-secret"]))
