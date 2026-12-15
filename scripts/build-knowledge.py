#!/usr/bin/env python3
"""Build a LenaOS knowledge store (KNOWLEDG.LKB + KNOWLEDG.IDX).

Converts either

  * a directory of articles, one per .txt/.md file (the first non-empty
    line is the title -- a leading Markdown "# " is stripped -- and the
    rest of the file is the body; if a file has no non-empty first line
    the title falls back to the filename), or
  * a single .txt/.md article file, or
  * an existing .lkb corpus (see system/knowledge/seed.lkb for the
    format; it is parsed, normalised and re-emitted),

into the two files the appliance reads:

  KNOWLEDG.LKB  plain-text articles, UTF-8, LF line endings:
                    @title <title>
                    @source <source>
                    <body lines>
                    @@
                repeated, no file header.  The byte offset of an
                article is the offset of its "@title" line.

  KNOWLEDG.IDX  inverted index of fixed 16-byte little-endian records
                    u64  FNV-1a 64-bit hash of the lowercase term
                    u64  byte offset of the article in KNOWLEDG.LKB
                sorted by (hash, offset), one posting per distinct
                term per article.  Terms are lowercase alphanumeric
                runs of at least 3 characters, stopwords excluded
                (see STOPWORDS below), taken from title and body.
                The kernel binary-searches this file by hash; the
                run of records with one hash is that term's posting
                list, and its length is the term's document frequency.

The 8.3 filenames are deliberate: the store must be readable from a
plain FAT32 partition.  See docs/KNOWLEDGE.md for the full format
specification, corpus tiers and the entropy-triggered lookup design.

Examples:
  # Build the seed store into /tmp/knowledge/
  python3 scripts/build-knowledge.py system/knowledge/seed.lkb -o /tmp/knowledge

  # Build from a directory of extracted Wikipedia articles
  python3 scripts/build-knowledge.py ~/wiki-txt --recursive \\
      --source "Wikipedia via Kiwix ZIM (CC BY-SA)" -o /tmp/knowledge

Postings are sorted with an external merge sort, so corpora whose
index is far larger than RAM still build; --chunk-records bounds how
many postings are sorted in memory at once.  Outputs are written to
temporary files in the output directory and renamed into place only
on success, so a failed build never clobbers a good store.
"""

import argparse
import heapq
import os
import re
import struct
import sys
import tempfile

LKB_NAME = "KNOWLEDG.LKB"
IDX_NAME = "KNOWLEDG.IDX"
CFG_NAME = "KNOWLEDG.CFG"
RECORD = struct.Struct("<QQ")  # (term hash, article offset), 16 bytes

# FNV-1a 64-bit parameters.  The kernel query side must use exactly
# these: for each byte of the lowercase term, hash ^= byte, then
# hash = hash * FNV_PRIME (mod 2**64).
FNV_OFFSET_BASIS = 14695981039346656037  # 0xcbf29ce484222325
FNV_PRIME = 1099511628211                # 0x100000001b3
MASK64 = (1 << 64) - 1

# Canonical stopword list.  The kernel must exclude exactly the same
# words when it tokenises a query, or it will search for hashes that
# were never indexed.  docs/KNOWLEDGE.md mirrors this list.
STOPWORDS = frozenset("""
about above after again against all also and any are because been before
being below between both but can could did does doing down during each few
for from further had has have having her here hers herself him himself his
how into its itself just more most not now off once only other our ours
out over own same she should some such than that the their theirs them
themselves then there these they this those through too under until very
was were what when where which while who whom why will with would you your
yours yourself
""".split())

TERM_RE = re.compile(r"[a-z0-9]+")


def fnv1a64(term):
    """FNV-1a 64-bit hash of a lowercase term (ASCII bytes)."""
    h = FNV_OFFSET_BASIS
    for byte in term.encode("ascii"):
        h ^= byte
        h = (h * FNV_PRIME) & MASK64
    return h


def article_terms(title, body):
    """Distinct indexable terms of one article (title + body).

    Tokenisation is deliberately ASCII-only and identical on the
    kernel side: lowercase, take maximal [a-z0-9] runs, keep runs of
    at least 3 characters that are not stopwords.  Pure numbers are
    kept (years are useful query terms).  Non-ASCII letters act as
    separators, so e.g. "Cymraeg" indexes whole but an accented word
    indexes as its ASCII fragments.
    """
    terms = set()
    for text in (title, body):
        for term in TERM_RE.findall(text.lower()):
            if len(term) >= 3 and term not in STOPWORDS:
                terms.add(term)
    return terms


def clean_line(text):
    """Collapse a title/source to one non-empty line."""
    return " ".join(text.split())


def clean_body(body):
    """Normalise a body for the LKB file.

    Trailing whitespace is stripped per line, leading/trailing blank
    lines are dropped, and any line that would be mistaken for LKB
    structure (a bare "@@" terminator or an "@title"/"@source" line)
    is indented by one space so the article round-trips.
    """
    lines = []
    for line in body.splitlines():
        line = line.rstrip()  # noqa: PLW2901 - intentional in-place transform
        if line == "@@" or line.startswith(("@title ", "@source ")):
            line = " " + line  # noqa: PLW2901 - intentional in-place transform
        lines.append(line)
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)


class Article:
    __slots__ = ("title", "source", "body")

    def __init__(self, title, source, body):
        self.title = clean_line(title) or "Untitled"
        self.source = clean_line(source) or "unknown"
        self.body = clean_body(body)

    def to_lkb(self):
        text = "@title %s\n@source %s\n" % (self.title, self.source)
        if self.body:
            text += self.body + "\n"
        return text + "@@\n"


def articles_from_lkb(path):
    """Yield Articles from an existing .lkb corpus, validating it."""
    title = source = None
    body_lines = []
    state = "between"  # between -> header -> body
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.rstrip("\n").rstrip("\r")
            if state == "between":
                if not line.strip():
                    continue
                if line.startswith("@title "):
                    title, source, body_lines = line[7:], None, []
                    state = "header"
                else:
                    raise ValueError(
                        "%s:%d: expected '@title ...', got %r"
                        % (path, lineno, line[:60]))
            elif state == "header" and line.startswith("@source "):
                source = line[8:]
                state = "body"
            elif line == "@@":
                yield Article(title, source or "unknown",
                              "\n".join(body_lines))
                title = source = None
                state = "between"
            else:
                # First body line (source line absent) or body line.
                state = "body"
                body_lines.append(line)
    if state != "between":
        raise ValueError("%s: last article (%r) has no '@@' terminator"
                         % (path, title))


def article_from_text_file(path, source):
    """One .txt/.md file -> Article.

    The first non-empty line is the title (a leading Markdown "# "
    or "## " is stripped) and the remainder is the body.  A file
    with no non-empty line takes its title from the filename.
    """
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        lines = fh.read().splitlines()
    title = None
    body_start = len(lines)
    for i, line in enumerate(lines):
        if line.strip():
            title = line.strip().lstrip("#").strip()
            body_start = i + 1
            break
    if not title:
        stem = os.path.splitext(os.path.basename(path))[0]
        title = stem.replace("_", " ").replace("-", " ")
        body_start = len(lines)
    return Article(title, source, "\n".join(lines[body_start:]))


def articles_from_directory(path, source, recursive):
    """Yield Articles from every .txt/.md file in a directory.

    Files are taken in sorted path order so builds are reproducible.
    Hidden files (leading dot) are skipped.
    """
    found = []
    if recursive:
        for root, dirs, names in os.walk(path):
            dirs[:] = sorted(d for d in dirs if not d.startswith("."))
            for name in names:
                if not name.startswith(".") and \
                        name.lower().endswith((".txt", ".md")):
                    found.append(os.path.join(root, name))
    else:
        for name in os.listdir(path):
            full = os.path.join(path, name)
            if not name.startswith(".") and os.path.isfile(full) and \
                    name.lower().endswith((".txt", ".md")):
                found.append(full)
    for full in sorted(found):
        yield article_from_text_file(full, source)


def iter_articles(input_path, source, recursive):
    if os.path.isdir(input_path):
        yield from articles_from_directory(input_path, source, recursive)
    elif input_path.lower().endswith(".lkb"):
        yield from articles_from_lkb(input_path)
    elif input_path.lower().endswith((".txt", ".md")):
        yield article_from_text_file(input_path, source)
    else:
        raise ValueError(
            "input must be a directory of .txt/.md articles, a single "
            ".txt/.md file, or an .lkb corpus: %s" % input_path)


def _read_records(fh, count):
    """Read up to `count` postings as combined (hash << 64 | offset)
    ints, so sorting ints sorts by (hash, offset)."""
    data = fh.read(count * RECORD.size)
    return [(h << 64) | off for h, off in RECORD.iter_unpack(data)]


def _record_stream(path):
    """Yield combined posting ints from a sorted chunk file, buffered."""
    with open(path, "rb") as fh:
        while True:
            block = _read_records(fh, 65536)
            if not block:
                return
            yield from block


def sort_postings(postings_path, record_count, idx_fh, chunk_records,
                  tmp_dir):
    """External-merge-sort the unsorted postings file into idx_fh.

    Returns the number of distinct term hashes.  Chunk files live in
    tmp_dir (the output directory, so they are on the same disk as
    the store being built, not in a small tmpfs) and are removed
    before returning.
    """
    chunk_paths = []
    try:
        with open(postings_path, "rb") as fh:
            remaining = record_count
            while remaining > 0:
                take = min(chunk_records, remaining)
                chunk = _read_records(fh, take)
                chunk.sort()
                remaining -= len(chunk)
                if remaining == 0 and not chunk_paths:
                    merged = iter(chunk)  # single chunk: no temp files
                    break
                fd, chunk_path = tempfile.mkstemp(
                    prefix=".knowledge-chunk-", dir=tmp_dir)
                chunk_paths.append(chunk_path)
                with os.fdopen(fd, "wb") as out:
                    out.write(b"".join(
                        RECORD.pack(v >> 64, v & MASK64) for v in chunk))
            else:
                merged = heapq.merge(
                    *(_record_stream(p) for p in chunk_paths))
        distinct = 0
        prev_hash = None
        buf = []
        for value in merged:
            term_hash = value >> 64
            if term_hash != prev_hash:
                distinct += 1
                prev_hash = term_hash
            buf.append(RECORD.pack(term_hash, value & MASK64))
            if len(buf) >= 65536:
                idx_fh.write(b"".join(buf))
                buf.clear()
        if buf:
            idx_fh.write(b"".join(buf))
        return distinct
    finally:
        for chunk_path in chunk_paths:
            try:
                os.unlink(chunk_path)
            except OSError:
                pass


def build(input_path, out_dir, source, recursive, chunk_records):
    os.makedirs(out_dir, exist_ok=True)
    temps = []

    def temp_file(prefix):
        fd, path = tempfile.mkstemp(prefix=prefix, dir=out_dir)
        temps.append(path)
        return fd, path

    try:
        # Pass 1: stream articles into the LKB, postings (unsorted)
        # into a scratch file.  Neither the corpus nor the index is
        # ever held in RAM whole.
        lkb_fd, lkb_tmp = temp_file(".knowledge-lkb-")
        post_fd, post_tmp = temp_file(".knowledge-postings-")
        articles = 0
        records = 0
        with os.fdopen(lkb_fd, "wb") as lkb, \
                os.fdopen(post_fd, "wb") as postings:
            offset = 0
            for article in iter_articles(input_path, source, recursive):
                encoded = article.to_lkb().encode("utf-8")
                lkb.write(encoded)
                for term in article_terms(article.title, article.body):
                    postings.write(RECORD.pack(fnv1a64(term), offset))
                    records += 1
                offset += len(encoded)
                articles += 1
        if articles == 0:
            raise ValueError("no articles found in %s" % input_path)
        lkb_bytes = offset

        # Pass 2: sort postings into the IDX.
        idx_fd, idx_tmp = temp_file(".knowledge-idx-")
        with os.fdopen(idx_fd, "wb") as idx:
            distinct = sort_postings(post_tmp, records, idx,
                                     chunk_records, out_dir)

        # Publish both files (same directory, so rename is atomic).
        # mkstemp creates 0600 files; a store meant to be copied to
        # the appliance should be plain readable.
        # KNOWLEDG.CFG carries the exact article count: IDF
        # scoring needs N, and the index alone cannot recover it.
        cfg_fd, cfg_tmp = temp_file(".knowledge-cfg-")
        with os.fdopen(cfg_fd, "w", encoding="utf-8") as cfg:
            cfg.write("# LenaOS knowledge store config (docs/KNOWLEDGE.md)\n")
            cfg.write("article_count=%d\n" % articles)
        os.chmod(lkb_tmp, 0o644)
        os.chmod(idx_tmp, 0o644)
        os.chmod(cfg_tmp, 0o644)
        lkb_path = os.path.join(out_dir, LKB_NAME)
        idx_path = os.path.join(out_dir, IDX_NAME)
        cfg_path = os.path.join(out_dir, CFG_NAME)
        os.replace(lkb_tmp, lkb_path)
        temps.remove(lkb_tmp)
        os.replace(idx_tmp, idx_path)
        temps.remove(idx_tmp)
        os.replace(cfg_tmp, cfg_path)
        temps.remove(cfg_tmp)
    finally:
        for path in temps:
            try:
                os.unlink(path)
            except OSError:
                pass

    return {
        "articles": articles,
        "records": records,
        "distinct_terms": distinct,
        "lkb_path": lkb_path,
        "lkb_bytes": lkb_bytes,
        "idx_path": idx_path,
        "idx_bytes": records * RECORD.size,
        "cfg_path": cfg_path,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Build KNOWLEDG.LKB + KNOWLEDG.IDX (LenaOS "
                    "knowledge store) from a directory of .txt/.md "
                    "articles or an existing .lkb corpus.",
        epilog="Article format (.lkb): '@title <title>', "
               "'@source <source>', body lines, '@@' terminator.  "
               "Index: 16-byte little-endian records (u64 FNV-1a64 "
               "hash of lowercase term, u64 article byte offset), "
               "sorted by (hash, offset), one posting per distinct "
               "term per article.  See docs/KNOWLEDGE.md.")
    parser.add_argument(
        "input",
        help="directory of .txt/.md articles (first non-empty line "
             "is the title, else the filename), a single .txt/.md "
             "file, or an existing .lkb corpus")
    parser.add_argument(
        "-o", "--out-dir", default=".",
        help="directory to write KNOWLEDG.LKB and KNOWLEDG.IDX "
             "into (default: current directory; created if needed)")
    parser.add_argument(
        "--source", default="local",
        help="@source label for articles built from .txt/.md files "
             "(default: 'local'; ignored for .lkb input, which "
             "keeps its own @source lines).  Use this for "
             "attribution, e.g. --source 'Wikipedia via Kiwix "
             "ZIM (CC BY-SA)'")
    parser.add_argument(
        "--recursive", action="store_true",
        help="recurse into subdirectories of a directory input")
    parser.add_argument(
        "--chunk-records", type=int, default=2000000, metavar="N",
        help="postings sorted in memory per chunk of the external "
             "merge sort (default: 2000000, about 32 MiB of raw "
             "records; lower it on small hosts)")
    args = parser.parse_args(argv)

    if args.chunk_records < 1:
        parser.error("--chunk-records must be at least 1")
    if not os.path.exists(args.input):
        parser.error("input does not exist: %s" % args.input)

    try:
        stats = build(args.input, args.out_dir, args.source,
                      args.recursive, args.chunk_records)
    except (OSError, ValueError) as exc:
        print("build-knowledge: error: %s" % exc, file=sys.stderr)
        return 1

    print("articles:       %d" % stats["articles"])
    print("distinct terms: %d" % stats["distinct_terms"])
    print("index records:  %d" % stats["records"])
    print("%s: %d bytes" % (stats["lkb_path"], stats["lkb_bytes"]))
    print("%s: %d bytes" % (stats["idx_path"], stats["idx_bytes"]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
