#!/usr/bin/env python3
"""Native PDF exporter test (Writer, system/apps/richtext-editor.html).

Extracts the marked PDF-EXPORT section from the single-file app and
runs it under Node (the exporter is DOM-free by design), then checks
the PDFs with pdfinfo/pdftotext:

  * synthetic document: headings, bold/italic/code, lists, table
    with header row, pre diagram, JPEG + PNG images, an unsupported
    image placeholder, header/footer with {page}/{pages}, and
    different-first-page footer;
  * The LenaOS Book .jdoc from the workspace (skipped with a note
    if absent): valid PDF, A4, page count, title, header/footer,
    contents and appendix text present, Producer is the native
    exporter (not WeasyPrint).

Usage: python3 tests/pdf_export.py [path-to-book.jdoc]
Artifacts: target/pdf-test/
"""
import base64
import os
import re
import struct
import subprocess
import sys
import zlib

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "pdf-test")
DEFAULT_BOOK = os.path.expanduser(
    "~/workspace/your_files/lenaos-book/THE-LENAOS-BOOK.jdoc")
RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}"
          + (f" — {detail}" if detail else ""), flush=True)
    return bool(ok)


def make_png(w, h, rgb):
    raw = b"".join(b"\x00" + bytes(rgb) * w for _ in range(h))

    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw))
    png += chunk(b"IEND", b"")
    return "data:image/png;base64," + base64.b64encode(png).decode()


def make_jpeg(path):
    subprocess.run(["ffmpeg", "-y", "-v", "error", "-f", "lavfi",
                    "-i", "color=c=0x336699:s=64x48", "-frames:v", "1",
                    path], check=True)
    with open(path, "rb") as f:
        return "data:image/jpeg;base64," + base64.b64encode(f.read()).decode()


def pdfinfo(path):
    out = subprocess.run(["pdfinfo", path], capture_output=True,
                         text=True, check=True).stdout
    return dict(line.split(":", 1) for line in out.splitlines() if ":" in line)


def pdftotext(path):
    return subprocess.run(["pdftotext", path, "-"], capture_output=True,
                          text=True, check=True).stdout


def main():
    os.makedirs(WORK, exist_ok=True)
    book = sys.argv[1] if len(sys.argv) > 1 else DEFAULT_BOOK
    png = make_png(80, 40, (200, 60, 40))
    jpeg = make_jpeg(os.path.join(WORK, "fixture.jpg"))
    filler = "".join(
        f"<p>Filler paragraph {i} with enough words to take a couple "
        f"of lines on the page so pagination is exercised properly "
        f"and the footer page numbers have something to count.</p>"
        for i in range(30))
    synthetic = f"""<div style="font-family: Georgia, serif; font-size: 12pt;">
<h1>Synthetic Title</h1>
<p>Body with <strong>bold</strong>, <em>italic</em>, <code>code</code>
and an em dash — plus a £ sign.</p>
<h2>A table</h2>
<table><thead><tr><th>Name</th><th>Value</th></tr></thead>
<tbody><tr><td>Alpha</td><td>One</td></tr>
<tr><td>Beta</td><td>Two</td></tr></tbody></table>
<ul><li>First bullet</li><li>Second bullet</li></ul>
<ol><li>Numbered one</li><li>Numbered two</li></ol>
<pre>+------+------+
| left | right|
+------+------+</pre>
<p><img src="{png}" alt="Red block"></p>
<p><img src="{jpeg}" alt="Blue block"></p>
<p><img src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" alt="Tiny gif"></p>
{filler}
</div>"""
    setup = {
        "layout": {"size": "A4", "orientation": "portrait",
                   "margins": {"top": 20, "bottom": 20,
                               "left": 15, "right": 15}},
        "header": {"text": "Synthetic header", "align": "center"},
        "footer": {"text": "Page {page} of {pages}", "align": "center"},
        "differentFirstPage": True,
        "firstHeader": {"text": "", "align": "center"},
        "firstFooter": {"text": "First page footer", "align": "center"},
    }
    harness = os.path.join(WORK, "harness.js")
    with open(harness, "w") as f:
        f.write("""
const fs = require('fs');
const html = fs.readFileSync(process.argv[2], 'utf8');
const js = html.split('/*PDF-EXPORT-BEGIN*/')[1]
               .split('/*PDF-EXPORT-END*/')[0];
eval(js);
const synthetic = fs.readFileSync(process.argv[3], 'utf8');
const setup = JSON.parse(fs.readFileSync(process.argv[4], 'utf8'));
fs.writeFileSync(process.argv[5],
                 pdfExportHtml(synthetic, setup, 'Synthetic Title'));
if (process.argv[6] && fs.existsSync(process.argv[6])) {
    const jdoc = fs.readFileSync(process.argv[6], 'utf8');
    fs.writeFileSync(process.argv[7],
                     pdfExportJdoc(jdoc, 'The LenaOS Book'));
    console.log('book exported');
} else {
    console.log('book absent, skipped');
}
""")
    syn_path = os.path.join(WORK, "synthetic.html")
    setup_path = os.path.join(WORK, "setup.json")
    syn_pdf = os.path.join(WORK, "synthetic.pdf")
    book_pdf = os.path.join(WORK, "THE-LENAOS-BOOK-native.pdf")
    import json
    with open(syn_path, "w") as f:
        f.write(synthetic)
    with open(setup_path, "w") as f:
        json.dump(setup, f)
    out = subprocess.run(
        ["node", harness,
         os.path.join(REPO, "system/apps/richtext-editor.html"),
         syn_path, setup_path, syn_pdf, book, book_pdf],
        capture_output=True, text=True)
    leg("node exporter runs", out.returncode == 0,
        (out.stdout + out.stderr).strip().splitlines()[-1]
        if (out.stdout + out.stderr).strip() else "")
    if out.returncode != 0:
        print(out.stdout, out.stderr)
        return 1

    with open(syn_pdf, "rb") as f:
        head = f.read(8)
    info = {k.strip(): v.strip() for k, v in pdfinfo(syn_pdf).items()}
    text = pdftotext(syn_pdf)
    pages = int(info.get("Pages", "0"))
    leg("synthetic is a PDF", head.startswith(b"%PDF-1.4"))
    leg("synthetic producer is native exporter",
        "LenaOS Writer native PDF exporter" in info.get("Producer", ""),
        info.get("Producer", ""))
    leg("synthetic paginates", pages >= 2, f"{pages} pages")
    leg("synthetic A4", "595" in info.get("Page size", "")
        and "841" in info.get("Page size", ""), info.get("Page size", ""))
    for needle in ["Synthetic Title", "bold", "italic", "code",
                   "Name", "Alpha", "Beta", "First bullet",
                   "Numbered one", "| left | right|",
                   "[Image: Tiny gif]", "Synthetic header",
                   "First page footer", f"Page {pages} of {pages}"]:
        leg(f"synthetic text: {needle}", needle in text)
    with open(syn_pdf, "rb") as f:
        raw = f.read()
    leg("synthetic embeds PNG (FlateDecode predictor)",
        b"/Predictor 15" in raw)
    leg("synthetic embeds JPEG (DCTDecode)", b"/DCTDecode" in raw)
    leg("synthetic serif base-14 font", b"/Times-Roman" in raw)

    if os.path.exists(book):
        info = {k.strip(): v.strip() for k, v in pdfinfo(book_pdf).items()}
        text = pdftotext(book_pdf)
        pages = int(info.get("Pages", "0"))
        leg("book producer is native exporter (not WeasyPrint)",
            "LenaOS Writer native PDF exporter" in info.get("Producer", ""),
            info.get("Producer", ""))
        leg("book title", info.get("Title") == "The LenaOS Book",
            info.get("Title", ""))
        leg("book page count sane", 10 <= pages <= 40, f"{pages} pages")
        leg("book A4", "595" in info.get("Page size", ""),
            info.get("Page size", ""))
        for needle in ["The LenaOS Book",
                       "Features, Standards and Test Evidence",
                       "Contents", "1. The system in one diagram",
                       "10. Honest limits",
                       "Appendix C. Screenshot gallery",
                       "Page 2 of " + str(pages),
                       "LenaOS — 15 December 2026"]:
            leg(f"book text: {needle}", needle in text)
        with open(book_pdf, "rb") as f:
            raw = f.read()
        leg("book embeds screenshot PNGs",
            raw.count(b"/Subtype /Image") >= 12,
            f"{raw.count(b'/Subtype /Image')} images, {len(raw)} bytes")
    else:
        leg("book .jdoc present", False, f"absent: {book}")

    failed = [n for n, ok in RESULTS if not ok]
    print("FAIL:", ", ".join(failed)) if failed else print("PASS: pdf_export")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
