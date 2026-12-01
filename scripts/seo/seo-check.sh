#!/usr/bin/env bash
# Static SEO and link checks for the GitHub Pages site in docs/. No dependencies beyond python3 and git.
#
#   scripts/seo/seo-check.sh                   validate; exit 0 when clean, 1 on any failure
#   scripts/seo/seo-check.sh --write-lastmod   first rewrite sitemap <lastmod> and JSON-LD dateModified from each
#                                              page's last git commit date, then validate
set -euo pipefail
# the repository root, wherever the script is run from
cd "$(dirname "$0")/../.."
exec python3 -I - "$@" <<'PY'
import json, re, subprocess, sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlparse, unquote

DOCS = Path("docs")
BASE = "https://dandxy89.github.io/lp_parser_rs/"
VOID = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"}
# assets copied into docs/ by the Pages workflow at deploy time
DEPLOY_COPIES = {"assets/demo.gif": Path("tui/assets/demo.gif")}
NOT_INDEXED = {"404.html"}
fails = []

def fail(page, msg):
    fails.append(f"{page}: {msg}")

def url_for(path):
    rel = path.relative_to(DOCS).as_posix()
    if rel == "index.html":
        return BASE
    if rel.endswith("/index.html"):
        return BASE + rel[: -len("index.html")]
    return BASE + rel

def git_date(path):
    out = subprocess.run(["git", "log", "-1", "--format=%cs", "--", str(path)],
                         capture_output=True, text=True, check=True).stdout.strip()
    return out

class Page(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack, self.errors = [], []
        self.title = None; self._in_title = False
        self.meta, self.links, self.refs, self.ids = {}, [], [], set()
        self.headings, self.jsonld, self._ld = [], [], None
        self.imgs_no_alt = []; self.lang = None; self.has_viewport = False
        self._h = None; self.noscript = 0

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "html": self.lang = a.get("lang")
        if tag not in VOID: self.stack.append(tag)
        if "id" in a: self.ids.add(a["id"])
        if tag == "title": self._in_title = True; self.title = ""
        if tag == "meta":
            k = a.get("name") or a.get("property")
            if k: self.meta[k] = a.get("content", "")
            if a.get("name") == "viewport": self.has_viewport = "width=device-width" in a.get("content", "")
        if tag == "noscript": self.noscript += 1
        if tag == "link" and not self.noscript: self.links.append(a)
        if tag == "script" and a.get("type") == "application/ld+json": self._ld = ""
        if tag in ("h1", "h2", "h3", "h4", "h5", "h6"): self._h = [int(tag[1]), ""]
        if tag == "img" and a.get("alt") is None: self.imgs_no_alt.append(a.get("src"))
        for k in ("href", "src", "poster"):
            if k in a and tag != "link": self.refs.append(a[k])
            elif k == "href" and tag == "link" and a.get("rel") != "canonical": self.refs.append(a[k])

    def handle_endtag(self, tag):
        if tag in VOID: return
        if tag == "title": self._in_title = False
        if tag == "noscript": self.noscript -= 1
        if tag == "script" and self._ld is not None:
            self.jsonld.append(self._ld); self._ld = None
        if tag in ("h1", "h2", "h3", "h4", "h5", "h6") and self._h:
            self.headings.append(tuple(self._h)); self._h = None
        if not self.stack or self.stack[-1] != tag:
            self.errors.append(f"unbalanced </{tag}> (open: {self.stack[-3:]})")
            if tag in self.stack:
                while self.stack and self.stack.pop() != tag: pass
        else:
            self.stack.pop()

    def handle_data(self, d):
        if self._in_title: self.title += d
        if self._ld is not None: self._ld += d
        if self._h is not None: self._h[1] += d

pages = sorted(p for p in DOCS.rglob("*.html"))
sm_text = (DOCS / "sitemap.xml").read_text()
sm = dict(re.findall(r"<loc>([^<]+)</loc>\s*<lastmod>([^<]+)</lastmod>", sm_text))

if "--write-lastmod" in sys.argv[1:]:
    for p in pages:
        if p.name in NOT_INDEXED: continue
        u, d = url_for(p), git_date(p)
        sm_text = re.sub(rf"(<loc>{re.escape(u)}</loc>\s*<lastmod>)[^<]+", rf"\g<1>{d}", sm_text)
        txt = p.read_text()
        new = re.sub(r'("dateModified":\s*")[^"]+', rf"\g<1>{d}", txt)
        if new != txt: p.write_text(new)
    (DOCS / "sitemap.xml").write_text(sm_text)
    sm = dict(re.findall(r"<loc>([^<]+)</loc>\s*<lastmod>([^<]+)</lastmod>", sm_text))

parsed, titles, descs, inbound = {}, {}, {}, {p: set() for p in pages}
for p in pages:
    pg = Page(); pg.feed(p.read_text()); pg.close()
    parsed[p] = pg
    n = p.relative_to(DOCS).as_posix()
    for e in pg.errors: fail(n, e)
    if pg.stack: fail(n, f"unclosed tags: {pg.stack}")

def resolve(src, ref):
    """Return the file a reference points at, or None when it is external or not a file link."""
    u = urlparse(ref)
    if u.scheme in ("http", "https", "mailto", "tel", "data") or ref.startswith("//"): return None
    path = unquote(u.path)
    if path.startswith("/lp_parser_rs/"): path = path[len("/lp_parser_rs"):]  # absolute site paths (404 page)
    t = src if not path else (DOCS / path.lstrip("/") if path.startswith("/") else (src.parent / path)).resolve()
    return t, u.fragment

root = DOCS.resolve()
for p, pg in parsed.items():
    n = p.relative_to(DOCS).as_posix()
    title = (pg.title or "").strip(); desc = pg.meta.get("description", "").strip()
    if not title: fail(n, "missing <title>")
    elif len(title) > 60: fail(n, f"title is {len(title)} chars (max 60)")
    if not desc: fail(n, "missing meta description")
    elif not 50 <= len(desc) <= 155: fail(n, f"description is {len(desc)} chars (50-155)")
    if title in titles: fail(n, f"title duplicates {titles[title]}")
    if desc in descs: fail(n, f"description duplicates {descs[desc]}")
    titles[title] = n; descs[desc] = n
    if "keywords" in pg.meta: fail(n, "meta keywords present (ignored by Google; remove)")
    if not pg.lang: fail(n, "html lang missing")
    if not pg.has_viewport: fail(n, "viewport meta missing")
    for src in pg.imgs_no_alt: fail(n, f"img without alt: {src}")
    # headings: exactly one h1, no skipped levels, nothing empty
    hs = pg.headings
    if sum(1 for l, _ in hs if l == 1) != 1: fail(n, "needs exactly one h1")
    prev = 0
    for lvl, text in hs:
        if not text.strip(): fail(n, f"empty h{lvl}")
        if prev and lvl > prev + 1: fail(n, f"heading jumps h{prev} -> h{lvl} at {text.strip()[:40]!r}")
        prev = lvl
    # page-type specifics
    if p.name in NOT_INDEXED:
        if pg.meta.get("robots", "").find("noindex") < 0: fail(n, "404 page must be noindex")
    else:
        canon = [l.get("href") for l in pg.links if l.get("rel") == "canonical"]
        want = url_for(p)
        if canon != [want]: fail(n, f"canonical {canon} != {want}")
        if want not in sm: fail(n, "not in sitemap.xml")
        for k in ("og:title", "og:description", "og:url", "og:type", "twitter:card", "twitter:title", "twitter:description"):
            if not pg.meta.get(k): fail(n, f"missing {k}")
        if pg.meta.get("og:url") != want: fail(n, "og:url != canonical")
        if pg.meta.get("og:image") and not pg.meta.get("og:image:alt"): fail(n, "og:image without og:image:alt")
        for k in ("og:image", "twitter:image"):
            v = pg.meta.get(k)
            if v:
                if not v.startswith(BASE): fail(n, f"{k} not on site")
                elif not (DOCS / v[len(BASE):]).exists(): fail(n, f"{k} file missing: {v}")
    # render-blocking third-party stylesheets and trackers
    for l in pg.links:
        if l.get("rel") == "stylesheet" and l.get("href", "").startswith("http") and l.get("media") != "print":
            fail(n, f"render-blocking external stylesheet: {l['href'][:60]}")
    raw = p.read_text()
    if re.search(r"google-analytics|googletagmanager|gtag\(|plausible|segment\.com|hotjar|facebook\.net|clarity\.ms", raw):
        fail(n, "analytics or tracking reference found")
    # JSON-LD
    ids, types = set(), []
    for block in pg.jsonld:
        try:
            data = json.loads(block)
        except json.JSONDecodeError as e:
            fail(n, f"JSON-LD does not parse: {e}"); continue
        for node in data.get("@graph", [data]):
            t = node.get("@type"); types.append(t)
            i = node.get("@id")
            if i:
                if i in ids: fail(n, f"duplicate JSON-LD @id {i}")
                ids.add(i)
            if t == "TechArticle":
                for k in ("headline", "description", "about", "dateModified", "author"):
                    if k not in node: fail(n, f"TechArticle missing {k}")
                if len(node.get("headline", "")) > 110: fail(n, "TechArticle headline over 110 chars")
                if node.get("dateModified") != sm.get(url_for(p)): fail(n, "dateModified != sitemap lastmod (run --write-lastmod)")
            if t == "BreadcrumbList":
                items = node["itemListElement"]
                if [x["position"] for x in items] != list(range(1, len(items) + 1)): fail(n, "breadcrumb positions not 1..n")
                if items[-1]["item"] != url_for(p): fail(n, "last breadcrumb is not this page")
                for x in items:
                    if not x["item"].startswith(BASE): fail(n, f"breadcrumb off-site: {x['item']}")
            for banned in ("FAQPage", "HowTo"):
                if t == banned: fail(n, f"{banned} markup is not used on this site")
    if p.name not in NOT_INDEXED and not types: fail(n, "no JSON-LD")
    # links and anchors
    for ref in pg.refs:
        r = resolve(p.resolve(), ref)
        if r is None: continue
        tgt, frag = r
        if tgt.is_dir(): tgt = tgt / "index.html"
        try: rel = tgt.relative_to(root).as_posix()
        except ValueError: fail(n, f"link leaves docs/: {ref}"); continue
        exists = tgt.exists() or (rel in DEPLOY_COPIES and DEPLOY_COPIES[rel].exists())
        if not exists: fail(n, f"broken link: {ref}"); continue
        if tgt in {q.resolve() for q in pages} and tgt != p.resolve():
            inbound[next(q for q in pages if q.resolve() == tgt)].add(n)
        if frag and tgt.suffix == ".html":
            tp = next((q for q in pages if q.resolve() == tgt), None)
            if tp is None or frag not in parsed[tp].ids: fail(n, f"missing anchor: {ref}")
        elif frag and tgt.resolve() == p.resolve() and frag not in pg.ids: fail(n, f"missing anchor: {ref}")

for p in pages:
    if p.name in NOT_INDEXED or p == DOCS / "index.html": continue
    if not inbound[p]: fail(p.relative_to(DOCS).as_posix(), "orphan: no other page links here")

# sitemap
for loc, last in sm.items():
    if not loc.startswith(BASE): fail("sitemap.xml", f"off-site loc {loc}"); continue
    rel = loc[len(BASE):] or "index.html"
    f = DOCS / (rel + "index.html" if rel.endswith("/") else rel)
    if not f.exists(): fail("sitemap.xml", f"loc has no file: {loc}")
    else:
        g = git_date(f)
        if g and g != last: fail("sitemap.xml", f"lastmod {last} != git date {g} for {loc} (run --write-lastmod)")
robots = (DOCS / "robots.txt").read_text()
if f"Sitemap: {BASE}sitemap.xml" not in robots: fail("robots.txt", "missing Sitemap line")
if re.search(r"(?mi)^disallow:\s*/\s*$", robots): fail("robots.txt", "disallows everything")

print(f"checked {len(pages)} pages, {len(sm)} sitemap urls")
for f in fails: print("FAIL", f)
print("OK" if not fails else f"{len(fails)} failure(s)")
sys.exit(1 if fails else 0)
PY
