#!/usr/bin/env python3
"""A small synthetic extraction evaluation for GGUF models.

Writes 14 made-up invoices (PDF) and their workbooks, runs `parsek-cli
extract --dry-run` for each model and grades the rows against the expected
values. Standard library only. All parties and amounts are invented.

Usage, from the repository root after
`cargo build --release -p parsek-cli`:

    python3 crates/parsek-extract/eval/evaluate.py MODEL.gguf [MODEL.gguf ...]
"""

import argparse
import json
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
            code = codes.get(char) or ord(char)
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
def doc(name, ledger, lines, *values):
    pdf(name, lines); truth[name] = {"ledger": ledger, "rows": [dict(zip(KEYS, values))]}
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
    truth[name] = {"ledger": "lines", "rows": [dict(zip(["number","qty","price","amount"], (number, *r))) for r in rows]}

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


def extract(cli, model, folder):
    """Runs every case; returns the JSON results and seconds per document."""
    results, seconds = {}, []
    for ledger in LEDGERS:
        names = [n for n, case in truth.items() if case["ledger"] == ledger]
        command = [cli, "extract", *[str(folder / f"{n}.pdf") for n in names],
                   "--workbook", str(folder / f"{ledger}.xlsx"), "--model-file", model,
                   "--dry-run", "--force", "--json"]
        process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   text=True, encoding="utf-8")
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
                    seconds.append(time.monotonic() - started[name])
        process.wait()
        watcher.join()
        killer.cancel()
        if not any(n in results for n in names):
            sys.exit(f"{model}: parsek-cli produced no results\n{''.join(errors[-15:])}")
    return results, seconds


def grade(results):
    """Returns (fields right, fields, {document: (mistakes, warned)})."""
    good = total = 0
    mistakes = {}
    for name, case in truth.items():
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


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("models", nargs="+", help="GGUF model files")
    parser.add_argument("--cli", default="target/release/parsek-cli", help="the parsek-cli binary")
    parser.add_argument("--details", action="store_true", help="list every mistake")
    parser.add_argument("--keep", type=pathlib.Path, help="write the documents here and keep them")
    arguments = parser.parse_args()
    with tempfile.TemporaryDirectory() as temporary:
        folder = arguments.keep or pathlib.Path(temporary)
        folder.mkdir(parents=True, exist_ok=True)
        for name, data in documents.items():
            (folder / f"{name}.pdf").write_bytes(data)
        for name, headers in LEDGERS.items():
            write_workbook(folder / f"{name}.xlsx", headers)
        print(f"{'model':40} {'fields':>9} {'clean docs':>10} {'unwarned':>8} {'median s':>8}")
        for model in arguments.models:
            results, seconds = extract(arguments.cli, model, folder)
            good, total, mistakes = grade(results)
            unwarned = sum(not warned for _, warned in mistakes.values())
            median = sorted(seconds)[len(seconds) // 2] if seconds else float("nan")
            print(f"{pathlib.Path(model).stem[:40]:40} {f'{good}/{total}':>9} "
                  f"{f'{len(truth) - len(mistakes)}/{len(truth)}':>10} {unwarned:>8} {median:>8.2f}",
                  flush=True)
            if arguments.details:
                for name, (wrong, warned) in mistakes.items():
                    print(f"  {name} ({'warned' if warned else 'no warning'}): {'; '.join(wrong)}")


if __name__ == "__main__":
    main()
