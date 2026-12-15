#!/usr/bin/env python3
"""Combine LenaOS spec-type markdown docs into one PDF via WeasyPrint."""
import html
import os
import re
import sys

sys.path.insert(0, os.path.expanduser("~/.local/lib/python3.12/site-packages"))
import markdown
from weasyprint import HTML

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT_DIR = os.path.join(REPO, "target", "specs")
OUT_PDF = os.path.join(OUT_DIR, "LenaOS-Specs.pdf")

# (title, repo-relative path) in reading order
DOCS = [
    ("README — Overview", "README.md"),
    ("User Requirements Specification (URS)", "urs.md"),
    ("Functional / System Specification", "spec.md"),
    ("Architecture", "docs/ARCHITECTURE.md"),
    ("Features", "docs/FEATURES.md"),
    ("Knowledge Store & Entropy-Triggered RAG", "docs/KNOWLEDGE.md"),
    ("AI Evaluation Framework", "docs/EVAL.md"),
    ("Settings & Scheduled Inference Jobs", "docs/SETTINGS.md"),
    ("App Store", "docs/APPSTORE.md"),
    ("MP3 Playback", "docs/MP3.md"),
    ("Scalable Fonts & Language Support", "docs/I18N-FONTS.md"),
    ("Browser Compliance", "docs/BROWSER-COMPLIANCE.md"),
    ("Code Quality: Lint & Static Analysis", "docs/QUALITY.md"),
    ("Testing", "docs/TESTING.md"),
]
INCLUDED = {os.path.basename(p).lower(): i for i, (_, p) in enumerate(DOCS)}

CSS = """
@page {
  size: A4;
  margin: 22mm 18mm 20mm 18mm;
  @bottom-left { content: "LenaOS — Specifications"; font-size: 8pt; color: #666; }
  @bottom-right { content: "Page " counter(page) " of " counter(pages); font-size: 8pt; color: #666; }
}
@page :first { @bottom-left { content: none; } @bottom-right { content: none; } }
body { font-family: "DejaVu Serif", Georgia, serif; font-size: 10pt; line-height: 1.45; color: #1a1a1a; }
.cover { text-align: center; padding-top: 70mm; page-break-after: always; }
.cover h1 { font-size: 34pt; margin-bottom: 6mm; border: none; }
.cover .sub { font-size: 14pt; color: #444; }
.cover .meta { margin-top: 25mm; font-size: 10.5pt; color: #555; line-height: 1.8; }
h1 { font-family: "DejaVu Sans", Helvetica, sans-serif; font-size: 17pt; border-bottom: 2px solid #333; padding-bottom: 4px; }
h2 { font-family: "DejaVu Sans", Helvetica, sans-serif; font-size: 13.5pt; margin-top: 1.2em; }
h3 { font-family: "DejaVu Sans", Helvetica, sans-serif; font-size: 11.5pt; margin-top: 1em; }
h4, h5, h6 { font-family: "DejaVu Sans", Helvetica, sans-serif; font-size: 10.5pt; margin-top: 0.9em; }
section.doc { page-break-before: always; }
section.doc > h1 { font-size: 20pt; }
.source { color: #666; font-size: 9pt; font-family: "DejaVu Sans Mono", monospace; margin-bottom: 1.5em; }
code { font-family: "DejaVu Sans Mono", monospace; font-size: 8.5pt; background: #f2f2f2; padding: 0 2px; }
pre { background: #f6f6f6; border: 1px solid #ddd; padding: 8px 10px; overflow-wrap: break-word; white-space: pre-wrap; }
pre code { background: none; padding: 0; font-size: 8pt; }
table { border-collapse: collapse; margin: 0.8em 0; font-size: 8.8pt; width: 100%; }
th, td { border: 1px solid #bbb; padding: 4px 6px; text-align: left; vertical-align: top; }
th { background: #eee; font-family: "DejaVu Sans", sans-serif; }
img { max-width: 100%; }
blockquote { border-left: 3px solid #999; margin-left: 0; padding-left: 12px; color: #333; }
a { color: #14509e; text-decoration: none; }
hr { border: none; border-top: 1px solid #ccc; margin: 1.2em 0; }
.toc { page-break-after: always; }
.toc h1 { border-bottom: 2px solid #333; }
.toc ol { list-style: none; padding-left: 0; font-size: 11pt; line-height: 2.1; }
.toc a { color: #1a1a1a; }
.toc a::after { content: leader('.') " " target-counter(attr(href), page); }
"""

def convert(idx, title, relpath):
    with open(os.path.join(REPO, relpath), encoding="utf-8") as f:
        text = f.read()
    body = markdown.markdown(
        text,
        extensions=["tables", "fenced_code", "toc", "sane_lists", "attr_list"],
    )
    prefix = f"doc{idx}-"
    # namespace heading ids and in-page anchors
    body = re.sub(r'id="', f'id="{prefix}', body)
    body = re.sub(r'href="#', f'href="#{prefix}', body)
    # links to other included .md docs -> section anchors; other .md links -> plain text-ish (keep href, harmless)
    def fix_md_link(m):
        href = m.group(1)
        base = os.path.basename(href.split("#")[0]).lower()
        if base in INCLUDED:
            return f'href="#doc{INCLUDED[base]}"'
        return m.group(0)
    body = re.sub(r'href="([^"]+\.md(?:#[^"]*)?)"', fix_md_link, body)
    # relative image srcs -> absolute file paths under repo (docs/ images relative to docs/)
    base_dir = os.path.dirname(os.path.join(REPO, relpath))
    def fix_img(m):
        src = m.group(1)
        if src.startswith(("http://", "https://", "data:", "#")):
            return m.group(0)
        return f'src="file://{os.path.normpath(os.path.join(base_dir, src))}"'
    body = re.sub(r'src="([^"]+)"', fix_img, body)
    # demote headings one level (section title is the h1)
    for lvl in range(5, 0, -1):
        body = body.replace(f"<h{lvl}", f"<h{lvl+1}").replace(f"</h{lvl}>", f"</h{lvl+1}>")
    return (
        f'<section class="doc" id="doc{idx}">'
        f"<h1>{idx+1}. {html.escape(title)}</h1>"
        f'<p class="source">Source: {html.escape(relpath)} (LenaOS repository, master)</p>'
        f"{body}</section>"
    )

def main():
    sections = []
    toc_items = []
    for i, (title, rel) in enumerate(DOCS):
        sections.append(convert(i, title, rel))
        toc_items.append(f'<li><a href="#doc{i}">{i+1}. {html.escape(title)}</a></li>')
    doc = f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<title>LenaOS — Specifications</title><style>{CSS}</style></head>
<body>
<div class="cover">
  <h1>LenaOS</h1>
  <p class="sub">Specifications</p>
  <p class="meta">Complete operating system (x86_64 and ARM64) with its own browser,
  desktop and local inference engine to facilitate airgapped local intelligence,
  written in Rust by LLMs — originally Kimi and Claude, more recently Muse.</p>
  <p class="meta">Compiled 15 December 2026<br>
  From the LenaOS repository (github.com/hipparchus2000/LenaOS), master branch<br>
  Fourteen documents: README, URS, specification, architecture, features,<br>
  knowledge/RAG, evaluation, settings, app store, MP3, fonts/i18n,<br>
  browser compliance, code quality, testing</p>
</div>
<div class="toc"><h1>Contents</h1><ol>{''.join(toc_items)}</ol></div>
{''.join(sections)}
</body></html>"""
    os.makedirs(OUT_DIR, exist_ok=True)
    html_path = os.path.join(OUT_DIR, "LenaOS-Specs.html")
    with open(html_path, "w", encoding="utf-8") as f:
        f.write(doc)
    HTML(string=doc, base_url=REPO).write_pdf(OUT_PDF)
    print("wrote", OUT_PDF, os.path.getsize(OUT_PDF), "bytes")

if __name__ == "__main__":
    main()
