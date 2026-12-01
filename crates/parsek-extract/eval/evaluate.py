#!/usr/bin/env python3
"""A small synthetic extraction evaluation for GGUF models.

Writes 27 made-up invoices and other documents (PDF) and their workbooks, runs
`parsek-cli extract --dry-run` for each model and grades the rows against the
expected values. Standard library only. All parties and amounts are invented.

Usage, from the repository root after
`cargo build --release -p parsek-cli`:

    python3 crates/parsek-extract/eval/evaluate.py MODEL.gguf [MODEL.gguf ...]
        [--sets first,new,hard] [--classic] [--details]
"""

import argparse
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from xml.sax.saxutils import escape

# Glyph names of the non-ASCII characters the documents print.
GLYPHS = {
    "£": "sterling",
    "²": "twosuperior",
    "Ç": "Ccedilla",
    "É": "Eacute",
    "Ö": "Odieresis",
    "Ü": "Udieresis",
    "ß": "germandbls",
    "ä": "adieresis",
    "ç": "ccedilla",
    "é": "eacute",
    "ô": "ocircumflex",
    "ö": "odieresis",
    "ü": "udieresis",
    "ğ": "gbreve",
    "İ": "Idotaccent",
    "ı": "dotlessi",
    "Ş": "Scedilla",
    "ş": "scedilla",
    "€": "Euro",
}


def pdf_bytes(pages):
    """A PDF of `pages`, each a list of (x, y, text), set in 9 pt Helvetica."""
    codes = {char: 128 + i for i, char in enumerate(GLYPHS)}

    def literal(text):
        out = bytearray()
        for char in text:
            code = codes.get(char)
            if code is None:
                if ord(char) > 0xFF:
                    sys.exit(f"cannot print {char!r} (U+{ord(char):04X}): add a glyph name "
                             f"for it to GLYPHS in {pathlib.Path(__file__).name}")
                code = ord(char)  # below U+0100 the code is the WinAnsi code
            if char in "()\\":
                out += b"\\"
            out.append(code)
        return bytes(out)

    differences = " ".join(f"/{name}" for name in GLYPHS.values())
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"",
        (f"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding "
         f"/BaseEncoding /WinAnsiEncoding /Differences [128 {differences}] >> >>").encode(),
    ]
    kids = []
    for page in pages:
        content = b"".join(
            b"BT /F1 9 Tf %d %d Td (%s) Tj ET\n" % (x, y, literal(text)) for x, y, text in page
        )
        kids.append(f"{len(objects) + 1} 0 R")
        objects.append(
            f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] "
            f"/Resources << /Font << /F1 3 0 R >> >> /Contents {len(objects) + 2} 0 R >>".encode()
        )
        objects.append(b"<< /Length %d >>\nstream\n%s\nendstream" % (len(content), content))
    objects[1] = f"<< /Type /Pages /Kids [{' '.join(kids)}] /Count {len(kids)} >>".encode()
    out = bytearray(b"%PDF-1.4\n")
    offsets = []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (number, body)
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % offset for offset in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\n" % (len(objects) + 1)
    out += b"startxref\n%d\n%%%%EOF\n" % xref
    return bytes(out)


def write_workbook(path, headers):
    """A one-sheet workbook with a header row."""
    main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
    rels = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
    package = "http://schemas.openxmlformats.org/package/2006"
    kind = "application/vnd.openxmlformats-officedocument.spreadsheetml"
    cells = "".join(
        f'<c r="{chr(65 + i)}1" t="inlineStr"><is><t>{escape(h)}</t></is></c>'
        for i, h in enumerate(headers)
    )
    parts = {
        "[Content_Types].xml": f'<Types xmlns="{package}/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        f'<Override PartName="/xl/workbook.xml" ContentType="{kind}.sheet.main+xml"/>'
        f'<Override PartName="/xl/worksheets/sheet1.xml" ContentType="{kind}.worksheet+xml"/></Types>',
        "_rels/.rels": f'<Relationships xmlns="{package}/relationships">'
        f'<Relationship Id="rId1" Type="{rels}/officeDocument" Target="xl/workbook.xml"/></Relationships>',
        "xl/workbook.xml": f'<workbook xmlns="{main}" xmlns:r="{rels}">'
        '<sheets><sheet name="Ledger" sheetId="1" r:id="rId1"/></sheets></workbook>',
        "xl/_rels/workbook.xml.rels": f'<Relationships xmlns="{package}/relationships">'
        f'<Relationship Id="rId1" Type="{rels}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
        "xl/worksheets/sheet1.xml": f'<worksheet xmlns="{main}"><sheetData>'
        f'<row r="1">{cells}</row></sheetData></worksheet>',
    }
    with zipfile.ZipFile(path, "w") as archive:
        for name, xml in parts.items():
            archive.writestr(name, xml)


def pdf(name, items):
    """Registers a document: a line is a str, or a list of (x, text) cells."""
    pages, y = [[]], 800
    for line in items:
        if line == "\f":
            pages.append([])
            y = 800
            continue
        for x, text in [(50, line)] if isinstance(line, str) else line:
            if text:
                pages[-1].append((x, y, text))
        y -= 14
    documents[name] = pdf_bytes(pages)


# --- the cases --------------------------------------------------------------

documents = {}
KEYS = ["date","number","vendor","net","vat","total","currency","due"]
LEDGERS = {
 "en": ["Date","Invoice No","Vendor","Net","VAT","Total","Currency","Due Date"],
 "de": ["Rechnungsdatum","Rechnungsnummer","Lieferant","Nettobetrag","MwSt","Bruttobetrag","Währung","Fälligkeitsdatum"],
 "tr": ["Fatura Tarihi","Fatura No","Satıcı","Matrah","KDV","Genel Toplam","Para Birimi","Vade Tarihi"],
}
LEDGERS["lines"] = ["Invoice No","Description","Quantity","Unit Price","Amount"]

truth = {}
SET = "first"  # the set that doc() and lines_doc() record with each case
def doc(name, ledger, lines, *values):
    pdf(name, lines); truth[name] = {"ledger": ledger, "rows": [dict(zip(KEYS, values))], "set": SET}
def T(*cells):  # table row
    return list(zip((50, 300, 370, 470), cells))
def R(label, value):  # totals row
    return [(330, label), (470, value)]

doc("en_simple","en",[
 "Brightwater Office Supplies Ltd","14 Canal Street, Leeds LS1 4AB","VAT Reg GB 381 2201 77","",
 "INVOICE","Invoice number: BW-20418","Invoice date: 3 March 2026","Payment due: 2 April 2026","",
 "Bill to: Northgate Architects LLP, 8 Mill Lane, York","",
 T("Item","Qty","Unit","Amount"),T("A4 paper, box of 5 reams","12","18.50","222.00"),T("Toner cartridge TN-243","4","54.25","217.00"),"",
 R("Subtotal","439.00"),R("VAT (20%)","87.80"),R("Total due","GBP 526.80")],
 "2026-03-03","BW-20418","Brightwater Office Supplies",439.00,87.80,526.80,"GBP","2026-04-02")

doc("de_two_rates","de",[
 "Hofmann Buchhandlung GmbH","Lindenallee 22, 50667 Köln","USt-IdNr. DE 214 556 901","",
 "Kunde: Stadtbibliothek Neuss, Marktplatz 1, 41460 Neuss","",
 "RECHNUNG Nr. RE-2026-00731","Rechnungsdatum: 17.02.2026","Kundennummer: 40992","Zahlbar bis: 03.03.2026","",
 T("Artikel","Menge","Einzelpreis","Betrag"),T("Fachbücher (7 %)","25","32,00 €","800,00 €"),T("Regalsystem (19 %)","1","1.450,00 €","1.450,00 €"),"",
 R("Nettobetrag","2.250,00 €"),R("MwSt 7 % auf 800,00","56,00 €"),R("MwSt 19 % auf 1.450,00","275,50 €"),R("MwSt gesamt","331,50 €"),R("Rechnungsbetrag","2.581,50 €")],
 "2026-02-17","RE-2026-00731","Hofmann Buchhandlung",2250.00,331.50,2581.50,"EUR","2026-03-03")

doc("tr_service","tr",[
 "Yıldız Bilişim Hizmetleri A.Ş.","Büyükdere Cad. No:127 Şişli / İstanbul","Vergi Dairesi: Mecidiyeköy  VKN: 9340117722","",
 "SAYIN: Çınar Lojistik Ltd. Şti., Atatürk Mah. Ataşehir / İstanbul","",
 "e-FATURA","Fatura No: YLD2026000004512","Fatura Tarihi: 09-01-2026","Son Ödeme Tarihi: 24-01-2026","",
 T("Hizmet","Miktar","Birim Fiyat","Tutar"),T("Sunucu bakım hizmeti (Ocak)","1","12.500,00","12.500,00"),T("Ağ güvenliği danışmanlığı","6","1.750,00","10.500,00"),"",
 R("Mal Hizmet Toplam","23.000,00 TL"),R("Hesaplanan KDV (%20)","4.600,00 TL"),R("Ödenecek Tutar","27.600,00 TL")],
 "2026-01-09","YLD2026000004512","Yıldız Bilişim",23000.00,4600.00,27600.00,"TRY","2026-01-24")

doc("fr_on_en","en",[
 "Atelier Moreau SARL","12 rue des Tanneurs, 69002 Lyon","SIRET 512 334 889 00017","",
 [(330,"Client : Hôtel Bellevue")],[(330,"3 quai Saint-Antoine, Lyon")],"",
 "FACTURE F-2026-088","Date : 5 mai 2026","Échéance : 4 juin 2026","",
 T("Désignation","Qté","PU HT","Montant HT"),T("Restauration de chaises","8","95,00","760,00"),T("Vernis et fournitures","1","64,50","64,50"),"",
 R("Total HT","824,50 €"),R("TVA 20 %","164,90 €"),R("Total TTC","989,40 €")],
 "2026-05-05","F-2026-088","Atelier Moreau",824.50,164.90,989.40,"EUR","2026-06-04")

doc("en_on_tr","tr",[
 "Cloudpeak Hosting Inc.","500 Howard Street, San Francisco, CA 94105","",
 "Invoice # CPH-88213","Date of issue  April 1, 2026","Date due  April 15, 2026","",
 "Billed to","Çınar Lojistik Ltd. Şti.","",
 T("Description","Qty","Unit price","Amount"),T("Team plan, April 2026","5","$24.00","$120.00"),T("Extra storage 500 GB","1","$35.00","$35.00"),"",
 R("Subtotal","$155.00"),R("Tax (0%)","$0.00"),R("Total","$155.00"),R("Amount due","$155.00 USD")],
 "2026-04-01","CPH-88213","Cloudpeak Hosting",155.00,0.00,155.00,"USD","2026-04-15")

doc("tr_on_de","de",[
 "Ege Seramik Sanayi A.Ş.","Organize Sanayi Bölgesi 5. Cadde No:8 Kemalpaşa / İzmir","",
 "Müşteri: Rheinland Fliesen GmbH, Hafenstr. 4, Düsseldorf","",
 "TİCARİ FATURA","Fatura Numarası: EGS-2026-1190","Düzenleme Tarihi: 28.03.2026","Vade: 27.05.2026","",
 T("Ürün","Miktar","Birim Fiyat","Tutar"),T("Porselen karo 60x60 (m²)","640","11,25","7.200,00"),T("Nakliye ve sigorta","1","900,00","900,00"),"",
 R("Ara Toplam","8.100,00 EUR"),R("KDV %0 (ihracat)","0,00 EUR"),R("Toplam","8.100,00 EUR")],
 "2026-03-28","EGS-2026-1190","Ege Seramik",8100.00,0.00,8100.00,"EUR","2026-05-27")

doc("en_discount","en",[
 [(50,"RECEIVER"),(330,"Kestrel Freight Co.")],[(50,"Orchard Foods BV"),(330,"Dock 4, Harbour Road")],[(50,"Keizersgracht 90, Amsterdam"),(330,"Rotterdam 3011")],"",
 [(330,"Our ref: JOB-55102")],[(330,"Your PO: 4500012877")],[(330,"Invoice: KF/26/0937")],[(330,"Issued: 11/06/2026 (DD/MM/YYYY)")],"",
 "Shipment 2 x 20ft containers, Izmir - Rotterdam","",
 R("Ocean freight","3,200.00"),R("Terminal handling","480.00"),R("Documentation","75.00"),R("Gross charges","3,755.00"),R("Less discount 5%","-187.75"),R("Net amount","3,567.25"),R("VAT 21%","749.12"),R("Balance payable EUR","4,316.37"),"",
 "Terms: 30 days net. Due date 11/07/2026."],
 "2026-06-11","KF/26/0937","Kestrel Freight",3567.25,749.12,4316.37,"EUR","2026-07-11")

doc("en_receipt_nodue","en",[
 "THE COPPER KETTLE CAFE","22 Bridge Row, Bath BA1","","Receipt 004417","14/07/2026  12:41","",
 R("2 x Soup of the day","13.00"),R("1 x Club sandwich","9.50"),R("2 x Coffee","6.40"),"",
 R("Net","24.08"),R("VAT 20%","4.82"),R("TOTAL GBP","28.90"),"","Paid by card ****1129. Thank you!"],
 "2026-07-14","004417","Copper Kettle",24.08,4.82,28.90,"GBP",None)

doc("de_credit","de",[
 "Alpenstrom Energie AG","Bahnhofstraße 9, 6020 Innsbruck","",
 "Herrn Jonas Weber, Gartenweg 3, 6063 Rum","",
 "GUTSCHRIFT GS-26-00412","Datum: 02.08.2026","zu Rechnung RE-26-11873 vom 30.06.2026","",
 R("Rückerstattung Netto","-148,00 EUR"),R("zzgl. 20 % USt","-29,60 EUR"),R("Gutschriftsbetrag","-177,60 EUR"),"",
 "Der Betrag wird innerhalb von 14 Tagen auf Ihr Konto überwiesen."],
 "2026-08-02","GS-26-00412","Alpenstrom Energie",-148.00,-29.60,-177.60,"EUR",None)

doc("en_utility_balance","en",[
 "Severn Valley Water plc","PO Box 400, Worcester","",
 "Account number 77 1093 5521","Bill reference SVW-9920114","Bill date 19 September 2026","",
 "Mr A. Okafor, 5 Rowan Close, Worcester","",
 R("Previous balance","61.20"),R("Payment received, thank you","-61.20"),R("Water charges this period","38.14"),R("Sewerage charges this period","29.86"),R("Total charges this period (no VAT)","68.00"),R("VAT","0.00"),R("Amount to pay (GBP)","68.00"),"",
 "Please pay by 10 October 2026"],
 "2026-09-19","SVW-9920114","Severn Valley Water",68.00,0.00,68.00,"GBP","2026-10-10")

doc("tr_on_en_discount","en",[
 "Anadolu Ambalaj San. ve Tic. Ltd. Şti.","Sanayi Mah. 1402. Sk. No:17 Nilüfer / Bursa","",
 "Alıcı: Deniz Gıda A.Ş.","",
 "Fatura No: AAM2026000000877","Tarih: 21.10.2026","Vade: 20.11.2026","",
 T("Mal","Miktar","Fiyat","Tutar"),T("Oluklu koli 40x30","2.000","14,00","28.000,00"),T("Baskılı bant","300","42,00","12.600,00"),"",
 R("Brüt Toplam","40.600,00"),R("İskonto (%10)","4.060,00"),R("KDV Matrahı","36.540,00"),R("KDV %20","7.308,00"),R("Genel Toplam (TL)","43.848,00")],
 "2026-10-21","AAM2026000000877","Anadolu Ambalaj",36540.00,7308.00,43848.00,"TRY","2026-11-20")

doc("en_two_page","en",[
 "Fenwick & Daughters Legal","2 Temple Court, Bristol","","FEE NOTE FD-3302","Date: 30 October 2026","Client: Marlow Estates Ltd",""]
 + [T(f"{d:02d} Oct  Correspondence and review","0.5","240.00","120.00") for d in range(1,23)]
 + ["Carried forward 2,640.00","\f","Fee note FD-3302, page 2",""]
 + [T(f"{d:02d} Oct  Drafting lease amendments","1.0","240.00","240.00") for d in range(23,29)]
 + ["",R("Professional fees","4,080.00"),R("Disbursements (VAT exempt)","55.00"),R("Net total","4,135.00"),R("VAT at 20% on fees","816.00"),R("Total payable","£4,951.00"),"","Payment is due within 14 days, that is by 13 November 2026."],
 "2026-10-30","FD-3302","Fenwick & Daughters",4135.00,816.00,4951.00,"GBP","2026-11-13")

def lines_doc(name, number, lines, rows):
    pdf(name, lines)
    truth[name] = {"ledger": "lines", "set": SET,
                   "rows": [dict(zip(["number","qty","price","amount"], (number, *r))) for r in rows]}

lines_doc("li_en","HX-7741",[
 "Helix Lab Instruments","Invoice HX-7741 dated 12 Nov 2026","",
 T("Product","Qty","Unit price","Line total"),T("Pipette set P20/P200/P1000","3","412.00","1,236.00"),T("Filter tips, rack of 960","10","38.75","387.50"),
 T("Centrifuge rotor 24 x 1.5 ml","1","865.00","865.00"),T("Calibration service","3","95.00","285.00"),T("Shipping","1","42.00","42.00"),"",
 R("Subtotal","2,815.50"),R("Tax 8%","225.24"),R("Total USD","3,040.74")],
 [(3,412,1236),(10,38.75,387.5),(1,865,865),(3,95,285),(1,42,42)])

lines_doc("li_tr","MRM-2026-0301",[
 "Marmara Kırtasiye Ltd. Şti.","Fatura No: MRM-2026-0301   Tarih: 06.11.2026","",
 T("Açıklama","Miktar","Birim Fiyat","Tutar"),T("A4 fotokopi kağıdı (koli)","40","1.150,00","46.000,00"),T("Tükenmez kalem mavi","500","7,50","3.750,00"),
 T("Klasör geniş","120","68,00","8.160,00"),T("Zımba teli 24/6","200","12,25","2.450,00"),"",
 R("Ara Toplam","60.360,00"),R("KDV %20","12.072,00"),R("Genel Toplam","72.432,00")],
 [(40,1150,46000),(500,7.5,3750),(120,68,8160),(200,12.25,2450)])



SET = "new"
# --- ordinary documents in layouts and languages the first set does not have -------------
doc("es_simple", "en", [
 "Suministros Levante S.L.", "Calle Colón 45, 46004 Valencia", "CIF B-96123456", "",
 "Cliente: Talleres Ruzafa S.A., Av. del Puerto 12, Valencia", "",
 "FACTURA Nº 2026/0153", "Fecha: 12/02/2026", "Vencimiento: 14/03/2026", "",
 T("Concepto", "Cant.", "Precio", "Importe"), T("Tornillería inox M8 (caja)", "20", "18,75", "375,00"), T("Disco de corte 230 mm", "50", "17,50", "875,00"), "",
 R("Base imponible", "1.250,00 €"), R("IVA 21 %", "262,50 €"), R("Total factura", "1.512,50 €")],
 "2026-02-12", "2026/0153", "Suministros Levante", 1250.00, 262.50, 1512.50, "EUR", "2026-03-14")

doc("it_services", "de", [
 "Studio Tecnico Bianchi S.r.l.", "Via Garibaldi 18, 20121 Milano", "P.IVA IT 04567890123", "",
 "Spett.le Officine Lombarde S.p.A., Corso Europa 7, Bergamo", "",
 "Fattura n. 47/2026 del 09.04.2026", "Data consegna: 31.03.2026", "Scadenza pagamento: 09.05.2026", "",
 T("Descrizione", "Ore", "Tariffa", "Importo"), T("Progettazione impianto", "32", "85,00", "2.720,00"), T("Sopralluogo e collaudo", "6", "95,00", "570,00"), "",
 R("Imponibile", "3.290,00 EUR"), R("IVA 22%", "723,80 EUR"), R("Totale fattura", "4.013,80 EUR")],
 "2026-04-09", "47/2026", "Studio Tecnico Bianchi", 3290.00, 723.80, 4013.80, "EUR", "2026-05-09")

doc("nl_install", "en", [
 "Van Dijk Installatietechniek B.V.", "Havenweg 33, 3011 AB Rotterdam", "KvK 24481234  BTW NL812345678B01", "",
 "Factuuradres: Bakkerij De Molen, Dorpsstraat 5, Gouda", "",
 "FACTUUR", "Factuurnummer: 2026-0456", "Factuurdatum: 18-05-2026", "Vervaldatum: 17-06-2026", "",
 R("Arbeid 6 uur", "390,00"), R("Materiaal", "212,40"), R("Subtotaal excl. BTW", "602,40"), R("BTW 21%", "126,50"), R("Totaal incl. BTW", "€ 728,90")],
 "2026-05-18", "2026-0456", "Van Dijk Installatietechniek", 602.40, 126.50, 728.90, "EUR", "2026-06-17")

doc("de_summary_top", "de", [
 "Kessler Maschinenbau GmbH & Co. KG", "Industriestraße 14, 70565 Stuttgart", "",
 "Rechnung 2026-R-01877",
 [(50, "Rechnungsdatum 11.08.2026"), (220, "Leistungsdatum 04.08.2026"), (390, "Fällig am 10.09.2026")],
 "Rechnungsbetrag 5.593,00 EUR", "",
 "An: Brauerei Sonnenhof GmbH, Am Markt 2, 73728 Esslingen", "",
 T("Pos. Bezeichnung", "Menge", "Preis", "Gesamt"), T("1 Förderband FB-200", "1", "3.900,00", "3.900,00"), T("2 Montage vor Ort (Std.)", "8", "100,00", "800,00"), "",
 R("Zwischensumme", "4.700,00"), R("19 % MwSt.", "893,00"), R("Rechnungsbetrag", "5.593,00")],
 "2026-08-11", "2026-R-01877", "Kessler Maschinenbau", 4700.00, 893.00, 5593.00, "EUR", "2026-09-10")

doc("us_services", "en", [
 "Redwood Analytics LLC", "1200 Alder Street, Portland, OR 97205", "",
 "INVOICE", [(50, "Invoice #"), (150, "RA-10294")], [(50, "Invoice date"), (150, "Sep 14, 2026")],
 [(50, "Terms"), (150, "Net 30")], [(50, "Due date"), (150, "Oct 14, 2026")], "",
 "Bill To: Harbor Dental Group, 77 Pine Ave, Seattle, WA", "",
 T("Description", "Hours", "Rate", "Amount"), T("Data pipeline audit", "12", "150.00", "1,800.00"), T("Dashboard build", "20", "150.00", "3,000.00"), "",
 R("Subtotal", "$4,800.00"), R("Sales tax (0%)", "$0.00"), R("Total due", "$4,800.00 USD")],
 "2026-09-14", "RA-10294", "Redwood Analytics", 4800.00, 0.00, 4800.00, "USD", "2026-10-14")

doc("tr_earsiv", "tr", [
 "Karadeniz Yapı Malzemeleri Tic. Ltd. Şti.", "Atatürk Bulvarı No:58 Ortahisar / Trabzon", "Vergi No: 5120348876", "",
 "Müşteri: Demir İnşaat A.Ş.", "",
 "e-ARŞİV FATURA", "Belge No: KYM2026000001934", "Düzenlenme Tarihi: 02.12.2026", "Ödeme Vadesi: 01.01.2027", "",
 T("Malzeme", "Miktar", "Birim Fiyat", "Tutar"), T("Çimento 50 kg torba", "120", "185,00", "22.200,00"), T("İnşaat demiri (ton)", "2", "27.400,00", "54.800,00"), "",
 R("Toplam Tutar", "77.000,00 TL"), R("KDV (%20)", "15.400,00 TL"), R("Vergiler Dahil Toplam", "92.400,00 TL")],
 "2026-12-02", "KYM2026000001934", "Karadeniz Yapı", 77000.00, 15400.00, 92400.00, "TRY", "2027-01-01")

lines_doc("li_price_first", "ACS-20931", [
 "Atlas Catering Supplies", "Invoice ACS-20931 - 4 Dec 2026", "",
 [(50, "Product"), (300, "Unit price"), (380, "Qty"), (470, "Total")],
 [(50, "Stainless tray GN 1/1"), (300, "14.50"), (380, "12"), (470, "174.00")],
 [(50, "Chef knife 20 cm"), (300, "32.00"), (380, "3"), (470, "96.00")],
 [(50, "Cutting board set"), (300, "18.00"), (380, "18"), (470, "324.00")], "",
 R("Net", "594.00"), R("VAT 20%", "118.80"), R("Total GBP", "712.80")],
 [(12, 14.5, 174), (3, 32, 96), (18, 18, 324)])

SET = "hard"
# --- documents chosen to break the rules ------------------------------------------------
doc("es_retencion", "en", [  # the amount to pay is not net + tax
 "Gestoría Albufera S.L.P.", "Plaza del Ayuntamiento 9, 46002 Valencia", "NIF B-46998877", "",
 "Cliente: Cerámicas Turia S.A.", "",
 "Factura 2026-A-0217", "Fecha de factura: 20/10/2026", "Fecha de vencimiento: 19/11/2026", "",
 R("Honorarios profesionales", "1.000,00 €"), R("Base imponible", "1.000,00 €"), R("IVA 21 %", "210,00 €"), R("Total factura", "1.210,00 €"),
 R("Retención IRPF 15 %", "-150,00 €"), R("Total a pagar", "1.060,00 €")],
 "2026-10-20", "2026-A-0217", "Gestoría Albufera", 1000.00, 210.00, 1060.00, "EUR", "2026-11-19")

doc("us_ambiguous_dates", "en", [  # month/day order cannot be read from the numbers
 "Lone Star Printing Co.", "410 Congress Ave, Austin, TX 78701", "",
 [(50, "Invoice No."), (150, "LSP-7730")], [(50, "Invoice Date"), (150, "03/04/2026")], [(50, "Due Date"), (150, "04/03/2026")], "",
 "Bill To: Hill Country Realty, 9 Oak Lane, Round Rock, TX", "",
 T("Description", "Qty", "Unit Price", "Amount"), T("Brochures, tri-fold, full color", "500", "0.84", "420.00"), T("Business cards (box of 250)", "4", "29.00", "116.00"), "",
 R("Subtotal", "$536.00"), R("Sales Tax 8.25%", "$44.22"), R("Total", "$580.22")],
 "2026-03-04", "LSP-7730", "Lone Star Printing", 536.00, 44.22, 580.22, "USD", "2026-04-03")

doc("pt_series_number", "tr", [  # the document number has a space in it
 "Oficina Mecânica Ribeiro Lda.", "Rua do Almada 210, 4050-031 Porto", "NIF 509876543", "",
 "Cliente: Transportes Douro S.A.", "",
 "Fatura FT 2026/881", "Data de emissão: 2026-06-03", "Data de vencimento: 2026-07-03", "",
 R("Mão de obra", "180,00"), R("Peças", "245,50"), R("Total sem IVA", "425,50 EUR"), R("IVA (23%)", "97,87 EUR"), R("Total a pagar", "523,37 EUR")],
 "2026-06-03", "FT 2026/881", "Oficina Mecânica Ribeiro", 425.50, 97.87, 523.37, "EUR", "2026-07-03")

doc("de_credit_positive", "de", [  # a credit note that prints its amounts without a minus
 "Nordlicht Bürobedarf GmbH", "Speicherstraße 20, 20457 Hamburg", "",
 "Kanzlei Petersen & Voss, Neuer Wall 9, 20354 Hamburg", "",
 "GUTSCHRIFT Nr. G-2026-0093", "Datum: 19.11.2026", "Bezug: Rechnung R-2026-4410 vom 02.11.2026", "",
 R("Gutschrift netto", "250,00 EUR"), R("19 % USt", "47,50 EUR"), R("Gutschriftsbetrag", "297,50 EUR"), "",
 "Der Betrag wird mit der nächsten Rechnung verrechnet."],
 "2026-11-19", "G-2026-0093", "Nordlicht Bürobedarf", -250.00, -47.50, -297.50, "EUR", None)

doc("en_total_only", "en", [  # no net amount printed
 "GREENWAY PHARMACY", "18 High Street, Kendal LA9 4AB", "VAT No. GB 123 4567 89", "",
 "Receipt no. 88104", "Date: 23/09/2026 16:05", "",
 R("Vitamin D3 1000 IU", "6.99"), R("Hand cream 75 ml", "4.50"), R("Plasters assorted", "2.75"), "",
 R("TOTAL", "£14.24"), R("Includes VAT @ 20%", "2.37"), "", "Card payment approved. Thank you."],
 "2026-09-23", "88104", "Greenway Pharmacy", None, 2.37, 14.24, "GBP", None)

lines_doc("li_discount_column", "NT-4471", [  # quantity × price is not the line total
 "Northfield Tools Ltd", "Invoice NT-4471 dated 21 Aug 2026", "",
 [(50, "Item"), (260, "Qty"), (320, "Price"), (390, "Disc"), (470, "Total")],
 [(50, "Cordless drill 18V"), (260, "2"), (320, "129.00"), (390, "10%"), (470, "232.20")],
 [(50, "Drill bit set, 19 pc"), (260, "5"), (320, "24.00"), (390, "0%"), (470, "120.00")],
 [(50, "Safety goggles"), (260, "10"), (320, "6.50"), (390, "20%"), (470, "52.00")], "",
 R("Subtotal", "404.20"), R("VAT 20%", "80.84"), R("Total GBP", "485.04")],
 [(2, 129, 232.2), (5, 24, 120), (10, 6.5, 52)])

# --- running and grading ----------------------------------------------------

LINE_KEYS = ["number", "description", "qty", "price", "amount"]
NUMBERS = {"net", "vat", "total", "qty", "price", "amount"}


def right(key, want, got):
    got = got.strip()
    if want is None:
        return got == ""
    if key in NUMBERS:
        try:
            return abs(float(got) - want) < 0.005
        except ValueError:
            return False
    if key == "vendor":
        return want.casefold() in got.casefold()
    return got == want


def extract(cli, model, folder, wanted, env):
    """Runs the cases in `wanted`; returns the JSON results and seconds per document name."""
    results, seconds = {}, {}
    for ledger in LEDGERS:
        names = [n for n in wanted if truth[n]["ledger"] == ledger]
        if not names:
            continue
        command = [cli, "extract", *[str(folder / f"{n}.pdf") for n in names],
                   "--workbook", str(folder / f"{ledger}.xlsx"), "--model-file", model,
                   "--dry-run", "--force", "--json"]
        process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   text=True, encoding="utf-8", env=env)
        killer = threading.Timer(900, process.kill)
        killer.start()
        started, errors = {}, []

        def watch():
            for line in process.stderr:
                errors.append(line)
                if line.startswith("extracting "):
                    started[line.split()[1].removesuffix(".pdf")] = time.monotonic()

        watcher = threading.Thread(target=watch)
        watcher.start()
        for line in process.stdout:
            if line.startswith("{"):
                result = json.loads(line)
                name = pathlib.Path(result["file"]).stem
                results[name] = result
                if name in started:
                    seconds[name] = time.monotonic() - started[name]
        process.wait()
        watcher.join()
        killer.cancel()
        if not any(n in results for n in names):
            sys.exit(f"{model}: parsek-cli produced no results\n{''.join(errors[-15:])}")
    return results, seconds


def grade(results, names):
    """Grades the cases `names`; returns (fields right, fields, {document: (mistakes, warned)})."""
    good = total = 0
    mistakes = {}
    for name in names:
        case = truth[name]
        headers = LEDGERS[case["ledger"]]
        keys = LINE_KEYS if case["ledger"] == "lines" else KEYS
        result = results.get(name, {})
        rows = result.get("rows") or []
        wrong = []
        for index, want in enumerate(case["rows"]):
            got = dict(zip(keys, (rows[index].get(h, "") for h in headers))) if index < len(rows) else None
            for key in want:
                total += 1
                if got is not None and right(key, want[key], str(got[key])):
                    good += 1
                else:
                    value = None if got is None else got[key]
                    wrong.append(f"{key}[{index}]: want {want[key]!r}, got {value!r}")
        if len(rows) != len(case["rows"]):
            wrong.append(f"{len(rows)} rows instead of {len(case['rows'])}")
        if wrong:
            warned = bool(result.get("warnings")) or result.get("status") != "extracted"
            mistakes[name] = (wrong, warned)
    return good, total, mistakes


SETS = ("first", "new", "hard")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("models", nargs="+", help="GGUF model files")
    parser.add_argument("--cli", default="target/release/parsek-cli", help="the parsek-cli binary")
    parser.add_argument("--sets", default=",".join(SETS),
                        help="the document sets to run and print, comma-separated, of "
                             + ", ".join(SETS) + " (default: all)")
    parser.add_argument("--classic", action="store_true",
                        help="let the model write every answer in full, as before stepwise answers")
    parser.add_argument("--details", action="store_true", help="list every mistake")
    parser.add_argument("--keep", type=pathlib.Path, help="write the documents here and keep them")
    arguments = parser.parse_args()
    chosen = list(dict.fromkeys(s.strip() for s in arguments.sets.split(",") if s.strip()))
    unknown = [s for s in chosen if s not in SETS]
    if unknown:
        parser.error(f"unknown set {', '.join(map(repr, unknown))}; choose from {', '.join(SETS)}")
    if not chosen:
        parser.error(f"--sets names no set; choose from {', '.join(SETS)}")
    env = dict(os.environ, PARSEK_STEPWISE="0") if arguments.classic else None
    wanted = [n for n, case in truth.items() if case["set"] in chosen]
    with tempfile.TemporaryDirectory() as temporary:
        folder = arguments.keep or pathlib.Path(temporary)
        folder.mkdir(parents=True, exist_ok=True)
        for name, data in documents.items():
            (folder / f"{name}.pdf").write_bytes(data)
        for name, headers in LEDGERS.items():
            write_workbook(folder / f"{name}.xlsx", headers)
        print(f"{'model':40} {'set':8} {'fields':>9} {'clean docs':>10} {'unwarned':>8} {'median s':>8}")
        for model in arguments.models:
            results, seconds = extract(arguments.cli, model, folder, wanted, env)
            for label in chosen:
                names = [n for n in wanted if truth[n]["set"] == label]
                good, total, mistakes = grade(results, names)
                unwarned = sum(not warned for _, warned in mistakes.values())
                times = sorted(seconds[n] for n in names if n in seconds)
                median = times[len(times) // 2] if times else float("nan")
                print(f"{pathlib.Path(model).stem[:40]:40} {label:8} {f'{good}/{total}':>9} "
                      f"{f'{len(names) - len(mistakes)}/{len(names)}':>10} {unwarned:>8} {median:>8.2f}",
                      flush=True)
                if arguments.details:
                    for name, (wrong, warned) in mistakes.items():
                        print(f"  {name} ({'warned' if warned else 'no warning'}): {'; '.join(wrong)}")


if __name__ == "__main__":
    main()
