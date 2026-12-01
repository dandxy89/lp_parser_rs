# SEO notes

Static site on GitHub Pages. Everything here is on-page; nothing is measured yet, so none of the rankings below are claims.
Run `scripts/seo/seo-check.sh` before committing page changes (`--write-lastmod` first if pages changed, to refresh the sitemap
`lastmod` and JSON-LD `dateModified` from git commit dates).

These files live outside `docs/` on purpose: the Pages workflow publishes `docs/` as it stands.

## Target queries by page

One primary intent per page. Wording is natural; there is no `meta keywords` (Google ignores it).

| Page | Primary intent | Secondary |
| --- | --- | --- |
| `/` | LP file format parser, MPS file parser (Rust), lp language server | diff two LP files, LP file diagnostics |
| `tui.html` | diff two LP files, LP/MPS diff viewer | HiGHS solve in terminal, presolve, conditioning |
| `tuning-mip.html` | mixed integer programming performance, unit commitment MILP slow | tighten big-M, root relaxation |
| `walkthroughs/` | hub for MIP performance tuning with lp_parser_rs | all walkthrough queries |
| `reading-the-findings.html` | LP file diagnostics, big-M constraint too loose | MIP census, weak aggregated link |
| `tightening-big-m.html` | tighten big-M, big-M constraint too loose | quick fix, off-switch form |
| `unbounded-big-m.html` | big-M unbounded, big-M integrality tolerance leak | |
| `root-probe.html` | HiGHS root relaxation, MIP root bound after cuts | incumbent, fractional columns |
| `comparing-versions.html` | compare two versions of a MIP model, did a change loosen the model | lp_diff --summary |
| `agents-and-ci.html` | check LP models in CI, JSON output and exit codes | jq |
| `sharing-settings.html` | .lp.toml diagnostic thresholds | solver limits |
| `showcase/` | brand and demo page; not targeted at a query | |

Honesty rules: the static findings say what is loose, not what is slow; the probe verdicts are heuristic; copy must
keep saying so.

## Structured data

- `/`: WebSite, SoftwareSourceCode and SoftwareApplication (featureList, keywords, author, screenshot) in one `@graph`.
- `tui.html`: SoftwareApplication (lp_diff) and BreadcrumbList.
- `tuning-mip.html` and each walkthrough: TechArticle (headline, description, about, dateModified, author) and BreadcrumbList.
- `walkthroughs/`: CollectionPage (hasPart lists the articles) and BreadcrumbList.
- `showcase/`: WebPage and BreadcrumbList.
- Deliberately no FAQPage (Google limited it to government and health sites) and no HowTo (rich results withdrawn).
- Nodes on non-home pages point at the WebSite `@id` defined on `/`; that is a cross-page reference by URL, not a duplicate entity.
- The home page has no BreadcrumbList: a one-item trail adds nothing.

## Decisions

- No analytics, tracking scripts, cookies or third-party embeds (owner decision). The check script fails on common tracker strings.
- Google Fonts are loaded with `media="print"` and an `onload` swap, plus a `<noscript>` fallback, so they do not block render.
- `404.html` is `noindex`, uses absolute `/lp_parser_rs/` paths so it works at any depth, and is not in the sitemap.
- `robots.txt` on a github.io project page is not read by crawlers (only the host root is); it stays correct for a custom domain.
- No hreflang: one language. The site uses `lang="en"` (showcase `en-GB`).
- `demo.gif` is copied from `tui/assets/` by the Pages workflow, so it is absent from `docs/` in a checkout; the check script allows for that.
- IndexNow reads `docs/sitemap.xml`, so a page in the sitemap is submitted automatically.

## Owner steps

1. Google Search Console. Add the URL-prefix property `https://dandxy89.github.io/lp_parser_rs/` and verify with either:
   - an HTML file: download the `google<code>.html` file Search Console gives you and commit it to `docs/`; or
   - a `<meta name="google-site-verification" content="...">` tag in the `<head>` of `docs/index.html`.
   (A DNS record is only possible on a custom domain.) Then submit `sitemap.xml`. Neither is added here because there is no code.
2. Bing Webmaster Tools: import from Search Console, or verify the same way. IndexNow already pings on deploy.
3. Optionally a dedicated 1200x630 social image; the pages currently reuse `assets/demo-poster.jpg`, and walkthroughs have no image.
