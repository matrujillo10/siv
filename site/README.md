# SIV site

Landing page, docs and examples for SIV. It needs Python 3.10 or newer and Git.

## Preview

Run these from the repository root, then open <http://localhost:4173>.

```bash
python3 site/build.py --check
python3 -m http.server 4173 --bind 127.0.0.1 -d site/dist
```

`site/dist` is generated and ignored by Git. All local links are relative, so the site also works from a subdirectory.

## Landing, docs and examples

Run `python3 site/build.py --docs-only --check` for the 44-file edition. Run
`node site/test_landing.cjs site/dist` and `node site/test_search.cjs` on its output.
The default build includes the source browser. Both builds replace the same `dist`.
The short edition keeps quoted code, the tutorial diagram and the docs index.
Repository links use `main` for preview. They require public access to the matching
revision. A release must pin them to a reviewed commit and verify anonymous access.

The home page pairs recorded results with excerpts from checked-in SIV files.
Keep the selector and the two versions of each example usable without JavaScript.
The [shipping check](../examples/no-io-in-tx/shipping/README.md) compares both
versions of the quickstart. The tutorial test runs it against the candidate CLI.
The optional Django and Celery checks exercise runtime behavior independently.
The [upstream replays](../examples/field/survey/history.md) compare the parent
and fix. The [survey](../examples/field/survey/results.md) records controlled
edits to pinned copies. The [production timings](../examples/field/production/measurements.md)
use a separate workload. Readers can run the commands from Examples to repeat
the public checks. The browser only switches between the recorded states.

Search maps `S3 before commit` and `checkout before commit` to the tutorial.
`Why timing matters` opens the upload edit. SMTP points to the shop. The aliases apply after
case and whitespace normalization. Individual words keep their usual behavior.

## Where things live

| Path | Contents |
| --- | --- |
| `pages/index.html`, `pages/examples.html`, `pages/docs.html` | Hand-written pages |
| `pages/guides/*.html` | Registered short guides |
| `pages/_shell.html` | Shared header, footer and metadata |
| `assets/` | Stylesheet, script and icon |
| `recordings.json` | Unedited standard output from the CLI for the landing page |
| `build.py` | Docs menu (`DOCS`), page generation and checks |
| `test_build.py` | Tests for the builder and renderer |
| `sivmd.py` | Markdown renderer for the subset this repository uses |

## Field study evidence

`{{runs:posthog}}` builds both commit links, counts and medians from the
[replay inputs](../examples/field/survey/history.json) and
[raw timings](../examples/field/survey/history-times.csv). Update them
together. The [method](../examples/field/survey/history.md#measurement-method)
covers all 11 pairs.

`{{terminal:posthog}}` shows three lines of an actual SIV report. The
expander preserves the full text. The CLI runs in a temporary project
containing the selected files and the example packages. The browser
only animates the captured text.

The shipping quickstart tracks the current checkout. CI runs both states
in fresh copies and compares exit codes and standard output byte for byte.
Run `python3 .github/scripts/check_examples.py target/debug/siv` after
building `siv` and `siv-extract-sql` to check it locally.

`siv_revision` pins the four upstream replays and the workspace control.
CI checks their published locations and counts offline. The workspace
table reads its file count from the two recordings. Adding another Cargo
manifest today leaves those measurements intact. [Workspace tests](../siv/check.py)
exercise the alias against the current checkout separately.

To reproduce the upstream reports, use the CLI at `siv_revision` with
the examples from this checkout.

```bash
python3 examples/field/survey/history.py posthog --cli
```

For `etcd`, `worker` and `dubbo`, substitute the case name. The etcd
replay needs Helm 3.19.0 and `siv-extract-k8s` on the path. For the
[workspace control](../siv/README.md#what-the-alias-example-costs),
run `siv run` in a fresh copy of `siv_revision` for each side, putting the
local edit first. For [shipping](../examples/no-io-in-tx/shipping/README.md),
run `siv --project examples/no-io-in-tx/shipping run` in two fresh copies of HEAD.
Use `fixed/checkout.py` in place of `app/checkout.py` for the second run.
Review each report for local paths and private data before updating the
JSON. The first state returns 1 and the second returns 0 for these six pairs.

## Editing Docs

The short guides live in `pages/guides/<slug>.html`. Edit those fragments and the
Docs landing page in `pages/docs.html`. The build never reads a previous `dist` to recover a guide.

- `DOCS` maps each slug to its full Markdown source. For a paired page, the guide
  keeps `docs/<slug>.html` and the complete article gets `docs/<slug>-reference.html`.
  The transaction tutorial keeps its URL. CLI, extractor and baseline references live in `docs/reference/`. Architecture decisions stay in the repository, outside the public Docs catalog.
  Keep the S3, upload edit, inventory and shop headings in `docs/tutorial.md`
  stable. The landing page, Examples and the S3 guide link to the shop fixes.
  The quickstart compares two versions of the shipping transaction from
  `examples/no-io-in-tx/shipping`. Its before and after results describe those fixtures.
  The separate checkout trace lets readers select a step to see its source line.
  Neither control runs SIV or makes database or storage requests.
  Keep the historical `simulation` ID on that walkthrough. The shop command
  checks a different upload.
- `SEARCH_TERMS` adds exact, lowercase keywords to individual search results.
  The optional fourth field in a search row holds those words. Keep them
  specific to the destination so a search for SMT does not match SMTP.
  The optional fifth field supplies context for compound queries. For example,
  `checkout upload` finds the upload step while `checkout` alone returns the tutorial.
- `GUIDE_GROUPS` lists each guide's slug, menu label, next guide and link label.
  Register each guide once. Its matching Markdown entry is required. The directory
  uses `{{references}}` to list the full articles in guide order.
- Start each fragment with a plain-text `<h1 id="…">` and a `<p class="lead">`.
  Use plain-text `<h2 id="…">` headings. Keep existing IDs stable. The builder
  indexes both versions and adds links for Markdown headings absent from the guide.
  An old fragment URL shows the link to that section even without JavaScript.
- Use `repo:path` for repository links. Quote code with `{{file:path}}` or
  `{{lines:path:5-9}}`. An optional label before the closing braces, as in
  `{{lines:path:5-9|Rule excerpt}}`, names the scrollable block. Review the
  range and surrounding explanation whenever the source changes.

## What can be published

Repository examples and Markdown must pass the Git checks below. Site templates and assets use a separate list of trusted files.

- The file is tracked, under `SOURCES`, with a type in `TYPES`. Directory rules exclude hidden paths. The CI file below is explicitly allowed.
- It isn't a symbolic link, and no folder above it is one.
- Its content matches Git's index. Stage an edit to publish it, or use `--allow-modified` for a local draft.
- Files of the site itself are listed in `PAGES` and `ASSETS`. The builder doesn't check whether those are tracked.

If a required file fails a test, or Git isn't available, the build stops and keeps the existing `dist`.
The builder trusts tracked content: it doesn't look for secrets inside it.

## Validation and replacement

Every build writes a temporary candidate under `site/` and checks it before
replacing `dist`. The `--check` flag also prints a summary. Both modes check the following items.

- internal links, search destinations, anchors and duplicate IDs
- image alt text, scrollable block names, heading order and exactly one `h1` per page
- the candidate file inventory and excerpts marked `<samp data-src>` against the README or tutorial

Missing required inputs, invalid guide references and validation errors leave
the previous output in place. The switch uses two directory renames. A reader
can briefly see no `dist` between them. If the second rename fails, the builder
attempts to restore the previous directory. After an interruption, inspect
`site/.dist-previous` and `site/dist` before retrying. A leftover backup blocks
replacement. Use one builder at a time.

External links, commands, claims, contrast and browser behavior need separate
review. A link to an unknown file in repository Markdown remains a note and
renders as text in the full build. The docs-only build rejects it. This exception does not apply to a guide's `repo:` links.

Run `python3 site/test_build.py` for isolated tests using temporary repositories.
After a build, optionally run `node site/test_search.cjs` to check the generated
index with the actual search handler. It uses Node's built-in modules and a
minimal DOM. Building the site still needs only Python and Git.

To check the terminal in a real browser, build the site, then serve its
parent directory with `python3 -m http.server 4174 --bind 127.0.0.1 -d site`.
Open <http://127.0.0.1:4174/test_terminal.html> in Chromium. This local test
pauses the HTML parser inside the first report control and forces layout.
Expect `PASS` at both widths. A missing header can leave the verdict visible
while hiding the command and the full report.

## Pages compatibility

In the full build, keep the Git path `.github/workflows/ci.yml` in Markdown. Pages excludes
`.github` directories, so the builder renders that file at
`source/github/workflows/ci.yml.html`. The isolated tests copy the site
without hidden paths and recheck the full inventory, links and anchors.
Passing these checks does not authorize publication of the rendered sources.

## Docs platform options

| Option | Fits because | Costs |
| --- | --- | --- |
| This builder | No dependencies. Reads the docs in place and renders linked source files. | We maintain the Markdown renderer. Search covers titles, headings and exact keywords. No versioned docs. |
| [Starlight](https://starlight.astro.build) (Astro) | The landing page and docs can share one design and build. | Adds Node and an npm lockfile. The docs need front matter or a custom loader, and their relative links need rewriting. |
| [mdBook](https://rust-lang.github.io/mdBook/) | Installs with Cargo, like SIV. | Needs a `SUMMARY.md` and docs under one source folder. The landing page stays a separate build. |
| [Material for MkDocs](https://squidfunk.github.io/mkdocs-material/) | Mature Markdown docs theme. | It is in maintenance mode; its team now works on [Zensical](https://github.com/zensical/zensical). |

Keep this builder for the first review. If the site needs full-text search, versions or many contributors, move the docs to
Starlight and reuse `pages/` and `assets/site.css`. That would mean installing `astro` and `@astrojs/starlight` from the npm registry.
Check the Node version Astro requires at that point.

Fonts come from the reader's system: Bahnschrift on Windows, DIN Alternate on macOS, and a generic sans-serif elsewhere.
To make headings look the same everywhere, self-host an open DIN-style family such as Barlow, for example with
`@fontsource/barlow` from npm.
