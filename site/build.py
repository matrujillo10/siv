#!/usr/bin/env python3
"""Build the SIV site into site/dist. Python 3.10+ standard library only.

    python3 site/build.py                   build with local source browser
    python3 site/build.py --docs-only       build landing, docs and examples with repository links
    python3 site/build.py --check           build and report validation counts (see README.md for its scope)
    python3 site/build.py --allow-modified  also accept tracked files with unstaged edits

What can be published is decided by an allowlist, and any doubt stops the build before dist changes:
a repository file must be in Git's index, be under SOURCES, have an allowed type, be a regular
file without symlink traversal, and match its indexed content. FIELD_TYPES only applies to field
examples. Files of the site itself are listed by name.

Technical references come from the repository. Short guides are explicit HTML templates. Pages under
site/pages are templates; `{{file:path}}` and `{{lines:path:a-b}}` quote real files, so a quoted
rule can never drift from the one SIV runs.
"""
import csv
import hashlib
import html
import json
import math
import os
import posixpath
import re
import shutil
import stat
import statistics
import subprocess
import sys
import tempfile
from html.parser import HTMLParser
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).parent))
from sivmd import Markdown, code_block, esc  # noqa: E402

SITE = Path(__file__).resolve().parent
ROOT = SITE.parent
DIST = SITE / "dist"
REPO = "https://github.com/matrujillo10/siv"

# (group, [(slug, menu title, source)])
DOCS = [
    ("Start", [
        ("tutorial", "Transaction tutorial", "docs/tutorial.md"),
        ("overview", "Overview", "docs/overview.md"),
        ("glossary", "Glossary", "docs/glossary.md"),
    ]),
    ("Use SIV", [
        ("apply-a-rule", "Transaction rule", "examples/no-io-in-tx/README.md"),
        ("cli", "Commands and exit codes", "docs/reference/cli.md"),
        ("baselines", "Baselines", "docs/reference/baselines.md"),
    ]),
    ("Starter rules", [
        ("rules-code", "Code structure", "stdlib/rulesets/code/README.md"),
        ("rules-data", "SQL schemas", "stdlib/rulesets/data/README.md"),
        ("rules-infra", "Kubernetes manifests", "stdlib/rulesets/infra/README.md"),
    ]),
    ("Write rules and extractors", [
        ("language", "The .siv language", "docs/spec/siv-language.md"),
        ("python-sdk", "Python extractor SDK", "sdk/python/README.md"),
        ("extractor-contract", "Extractor contract", "docs/reference/extractor-contract.md"),
        ("extract-python", "Python transactions extractor", "examples/no-io-in-tx/extractors/python-transactions/README.md"),
        ("extract-sql", "SQL extractor", "stdlib/sql/README.md"),
        ("extract-k8s", "Kubernetes extractor", "stdlib/k8s/README.md"),
        ("extract-scip", "SCIP extractor", "stdlib/scip/README.md"),
    ]),
    ("Design", [
        ("architecture", "Architecture", "docs/architecture.md"),
        ("roadmap", "Roadmap", "docs/roadmap.md"),
    ]),
]
# Each guide has a short menu label, a next guide and a link label. DOCS remains
# the canonical list of Markdown inputs, including the standalone tutorial.
GUIDE_GROUPS = [
    ("Start here", [
        ("overview", "How SIV works", "language", "Rule syntax"),
        ("language", "Rule syntax", "apply-a-rule", "Apply this rule"),
        ("apply-a-rule", "Apply the rule", "cli", "Interpret the exit code"),
        ("cli", "Commands and exits", "baselines", "Handle existing violations"),
        ("baselines", "Baselines", "rules-code", "Explore the Python architecture example"),
        ("glossary", "Glossary", "architecture", "Understand L0, L1 and L2"),
    ]),
    ("Starter rules", [
        ("rules-code", "Python architecture", "rules-data", "Check a SQL schema"),
        ("rules-data", "SQL schemas", "rules-infra", "Check Kubernetes manifests"),
        ("rules-infra", "Kubernetes", "extract-k8s", "Check the extractor inputs"),
    ]),
    ("Extractors", [
        ("extract-python", "Python transactions", "apply-a-rule", "Configure the rule"),
        ("extract-sql", "SQL", "rules-data", "Check the final schema"),
        ("extract-k8s", "Kubernetes", "rules-infra", "Check the storefront"),
        ("extract-scip", "SCIP", "rules-code", "Inspect layer boundaries"),
        ("python-sdk", "Python SDK", "extractor-contract", "Package the extractor"),
        ("extractor-contract", "Package contract", "python-sdk", "Use the Python SDK"),
    ]),
    ("Project", [
        ("architecture", "Architecture", "roadmap", "Check what’s available"),
        ("roadmap", "Roadmap", "architecture", "Explore the architecture"),
    ]),
]
TITLES = {slug: title for _, pages in DOCS for slug, title, _ in pages}
GUIDES = {slug: (dest, label) for _, group in GUIDE_GROUPS for slug, _, dest, label in group}
MENU = [(name, [(slug, label) for slug, label, _, _ in items]) for name, items in GUIDE_GROUPS]
MENU[-1][1].append(("tutorial", TITLES["tutorial"]))
CURATED = {src: f"docs/{slug}.html" for _, pages in DOCS for slug, _, src in pages}
LANG = {".siv": "siv", ".py": "python", ".rs": "rust", ".toml": "toml", ".json": "json", ".jsonl": "json",
        ".go": "go", ".xml": "xml", ".tsx": "tsx", ".csv": "csv",
        ".sql": "sql", ".yml": "yaml", ".yaml": "yaml", ".sh": "bash"}
IMAGES = {".png", ".gif", ".svg", ".webp"}
FIELD_TYPES = {".go", ".xml", ".tsx", ".csv"}
TYPES = (set(LANG) - FIELD_TYPES) | IMAGES | {".md", ".txt", ".lock", ".ts"}
SOURCES = (
    "README.md", "Cargo.toml", "rust-toolchain.toml", ".github/workflows/ci.yml", "crates/siv-cli/tests/cli_tests.rs",
    "docs/", "examples/", "sdk/python/",
    "skills/discover-rules/SKILL.md", "skills/discover-rules/references/controller-imports.md",
    "skills/apply-rule/SKILL.md", "skills/create-rule/SKILL.md", "skills/create-extractor/SKILL.md",
    "siv/README.md", "siv/architecture/contracts.siv",
    "stdlib/examples/", "stdlib/presets/", "stdlib/rulesets/", "stdlib/k8s/", "stdlib/scip/", "stdlib/sql/",
)
PAGES = ("_shell.html", "index.html", "examples.html", "docs.html")
PAGES += tuple(f"guides/{slug}.html" for slug in GUIDES)
ASSETS = ("site.css", "site.js", "icon.svg", "siv-logo.svg")
MAX_SOURCE = 400_000


# Exact search terms for individual destinations. Keep stable headings and
# avoid matching "smt" (solver) against "smtp" (email).
SEARCH_TERMS = {
    "examples/index.html#production": ["production", "pre-commit", "workflow", "case study", "monorepo", "benchmark", "cost", "gallery", "migration", "pilot"],
    "examples/index.html#backend-setup": [
        "database", "queries", "loops", "n+1", "worker", "deadlines", "foreign", "keys",
        "migration", "heads", "binder", "setup",
    ],
    "examples/index.html#survey": ["open source", "survey", "python", "kubernetes", "cargo", "maven", "tanstack", "go", "typescript", "dubbo", "build cycles", "cpython"],
    "examples/index.html#upstream": ["timings", "measurements", "commits", "violations", "fixes"],
    "examples/index.html#already-present": ["pytorch", "rerun", "existing", "duplicate"],
    "examples/index.html#posthog": ["n+1", "sql", "django", "serializer", "batch_relations"],
    "examples/index.html#etcd": ["kubernetes", "budget", "helm", "pdb", "cronjob", "bitnami"],
    "examples/index.html#worker": ["open wearables", "celery", "task", "registration", "worker.task_imported"],
    "examples/index.html#shipping": ["django", "rollback", "carrier", "label", "on_commit"],
    "examples/index.html#hidden-cycle": ["migration", "head", "cycle", "acyclic", "history.valid_chain"],
    "examples/index.html#dubbo": ["maven", "dependency", "java"],
    "examples/index.html#cpython": ["duplicate", "test", "names", "python"],
    "examples/index.html#tanstack": ["workspace", "npm", "typescript", "private"],
    "docs/architecture.html#l0": ["python", "intrinsic", "consistency", "policy", "check"],
    "docs/architecture.html#l1": ["python", "composed", "consistency", "binder", "scope", "check"],
    "docs/architecture.html#l2": ["python", "fidelity", "certification", "test", "certify", "fixture", "declarative_exact"],
    "docs/glossary.html": ["no_evidence", "fail"],
    "docs/glossary.html#extract": ["extractor", "fact", "entity", "attribute", "py.query", "py.dependency"],
    "docs/glossary.html#map": ["metamodel", "binder", "layers.query"],
    "docs/glossary.html#evaluate": ["invariant", "rule", "ruleset", "finding", "verdict"],
    "docs/glossary.html#report": ["guarantee", "exit", "code", "baseline", "baselined", "stale", "entry"],
    "docs/glossary.html#limits": ["coverage", "blind", "spot", "spots"],
    "docs/glossary-reference.html#foundation": ["siv-ir", "system", "invariant", "rule", "ruleset"],
    "docs/glossary-reference.html#1-the-laws-rules-metamodels--templates": [
        "entity", "attribute", "relation", "subset", "opaque", "front-end", "back-end", "system"],
    "docs/glossary-reference.html#2-the-plug-binders": [
        "intensional", "binding", "preset", "mandatory", "coverage", "unclassified"],
    "docs/glossary-reference.html#3-consistency--fidelity-l0-l1--l2": [
        "intrinsic", "composed", "model", "merger", "solver", "semantic", "diff"],
    "docs/glossary-reference.html#4-observation--evaluation": [
        "extractor", "fact", "ir", "event", "dynamic", "live", "probe", "coverage", "obligation", "store",
        "back-end", "runner", "finding", "verdict", "aggregator", "skipped", "baseline", "baselined",
        "fingerprint", "stale", "entry", "tolerance", "regime", "blind", "spot", "tcb", "trusted", "computing", "base"],
    "docs/glossary-reference.html#5-outputs--governance": [
        "rules.siv.md", "projection", "guarantee", "report", "exit", "code", "soundiness", "meta-rules", "reward", "hacking"],
    "docs/cli-reference.html#verdicts-and-coverage": ["no_evidence", "fail"],
    "docs/overview.html#evaluation": ["python", "extract", "map", "evaluate", "py.query"],
    "docs/language.html#go-signature": ["go", "httprouter", "signature", "handlerfunc", "api.compatible", "staged"],
    "docs/language.html#guide-change": ["staged", "temporal", "modified", "changes.guide", "whitespace"],
    "docs/baselines.html#complexity": ["complexity", "regression", "code.progress", "temporal", "ceiling"],
    "docs/rules-code.html#list-queries": ["django", "foreign key", "posthog", "n+1", "serializer", "queryset"],
    "docs/rules-infra.html#budget": ["bitnami", "etcd", "disruption", "budget", "selector", "pdb"],
    "docs/rules-code.html#worker-startup": ["celery", "imports", "worker", "shared_task", "startup"],
    "docs/rules-infra.html#selector": ["kubernetes", "selector", "canary", "readiness"],
    "docs/tutorial.html#when-a-callback-argument-runs-before-commit": ["django", "rollback", "on_commit", "partial", "shipping"],
    "docs/language.html#1-core-examples": ["python", "arch.queries_in_db", "assert"],
    "docs/apply-a-rule.html#tests": ["python", "arch.queries_in_db", "coverage"],
    "docs/cli.html#3-semantic-exit-codes": ["python", "exit", "coverage"],
    "docs/cli.html#inspect": ["facts", "stats", "binder", "resolved"],
    "docs/cli.html#verifier-governance": ["governance", "siv govern", "governance.siv", "verifier", "approval", "exceptions"],
    "docs/cli.html#governance-review": ["govern", "evaluate", "authorize", "approvals", "pending_approval", "validation_exit_code"],
    "docs/baselines.html#freeze": ["python", "baseline", "freeze", "baselined", "arch.queries_in_db"],
    "docs/baselines.html#new-query": ["python", "controller", "service", "baseline"],
    "docs/baselines.html#prune": ["baseline", "stale", "prune"],
    "docs/rules-code.html#queries": ["queries", "db", "execute", "arch.queries_in_db"],
    "docs/rules-code.html#imports": ["service", "controller", "db", "arch.module_imports"],
    "docs/rules-code.html#controller": ["controller", "db", "database"],
    "docs/rules-code.html#service-imports": ["requests", "service", "imports", "arch.forbidden_external_imports"],
    "docs/rules-code.html#example": ["arch.layer_isolation", "sql_repo"],
    "docs/overview.html#fixture": ["put_object"],
    "docs/overview.html#shop": ["put_object"],
    "docs/tutorial.html": ["checkout", "s3"],
    "docs/tutorial.html#try-the-three-case-shop": ["smtp"],
    "docs/tutorial.html#move-an-external-http-read-out-of-a-database-transaction": ["inventory", "sync"],
    "docs/overview.html#simulation": ["simulation"],  # Historical section name.
}


# Qualify tutorial headings without pulling the inventory exercise into checkout searches.
CHECKOUT_SECTIONS = {
    "1-build-the-cli", "2-find-the-bug", "3-defer-the-upload", "4-check-the-evidence",
    "experiment-with-an-empty-check", "5-check-the-rule-with-z3", "try-the-three-case-shop",
    "explore-the-golden-set", "where-to-go-next",
}


class BuildError(Exception):
    """The build cannot show that its input is safe to publish."""


def read_regular(base, path):
    """Bytes of base/path, refusing symbolic links in every component below base."""
    current = base
    for part in Path(path).parts:
        current = current / part
        try:
            mode = current.lstat().st_mode
        except OSError as e:
            raise BuildError(f"cannot read {path}: {e.strerror}") from e
        if part == ".." or stat.S_ISLNK(mode):
            raise BuildError(f"refusing to follow a symbolic link: {path}")
    if not stat.S_ISREG(mode):
        raise BuildError(f"not a regular file: {path}")
    with open(os.open(current, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)), "rb") as f:
        return f.read()


class Sources:
    """The repository files this site may use. Names come from Git's index, never from the disk."""

    def __init__(self, root, allow_modified=False):
        self.root, self.allow_modified = root, allow_modified
        self.blobs, self.cache = {}, {}
        top = self.git("rev-parse", "--show-toplevel").decode().rstrip("\n")
        if Path(top).resolve() != root:
            raise BuildError(f"{root} is not the root of a Git working tree")
        for entry in self.git("ls-files", "--stage", "-z").decode("utf-8", "surrogateescape").split("\0"):
            if entry:
                meta, path = entry.split("\t", 1)
                mode, blob, stage = meta.split()
                if stage != "0":
                    raise BuildError(f"unresolved merge conflict: {path}")
                if mode in ("100644", "100755"):  # no symbolic links, no submodules
                    self.blobs[path] = blob
        self.folders = {parent.as_posix() for path in self.blobs for parent in Path(path).parents} - {"."}

    def git(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        try:
            return subprocess.run(["git", "-c", "core.fsmonitor=false", "-C", str(self.root), *args], env=env, check=True, capture_output=True).stdout
        except (OSError, subprocess.CalledProcessError) as e:
            raise BuildError("Git cannot list the tracked files, so nothing can be published") from e

    def known(self, path):
        return path in self.blobs or path in self.folders

    def allowed(self, path):
        if path in self.folders:
            hidden = any(part.startswith(".") for part in path.split("/"))
            return not hidden and any(s.endswith("/") and f"{path}/".startswith(s) for s in SOURCES)
        if path in SOURCES:
            return path in self.blobs
        kind = posixpath.splitext(path)[1].lower()
        return (
            path in self.blobs
            and not any(part.startswith(".") for part in path.split("/"))
            and any(s.endswith("/") and path.startswith(s) for s in SOURCES)
            and (kind in TYPES or (path.startswith("examples/field/") and kind in FIELD_TYPES))
        )

    def children(self, folder):
        names = {path[len(folder) + 1 :].split("/", 1)[0] for path in self.blobs if path.startswith(f"{folder}/")}
        paths = [f"{folder}/{name}" for name in names]
        return sorted(paths, key=lambda p: (p not in self.folders, p))

    def read(self, path):
        if path not in self.blobs or not self.allowed(path):
            raise BuildError(f"not a tracked file this site may publish: {path}")
        if path not in self.cache:
            data, blob = read_regular(self.root, path), self.blobs[path]
            algorithm = hashlib.sha1 if len(blob) == 40 else hashlib.sha256
            if not self.allow_modified and algorithm(b"blob %d\0" % len(data) + data).hexdigest() != blob:
                raise BuildError(f"{path} differs from Git's index. Stage it, or pass --allow-modified for a local draft")
            self.cache[path] = data
        return self.cache[path]

    def text(self, path):
        return self.read(path).decode("utf-8")


class Site:
    def __init__(self, allow_modified=False, docs_only=False):
        self.docs_only = docs_only
        if len(GUIDES) != sum(len(group) for _, group in GUIDE_GROUPS) or any(
            not re.fullmatch("[a-z0-9-]+", s) or s not in TITLES or dest not in GUIDES
            for s, (dest, _) in GUIDES.items()
        ):
            raise BuildError("invalid guide registry")
        self.sources = Sources(ROOT, allow_modified)
        self.own = {f"pages/{n}": read_regular(SITE, f"pages/{n}").decode("utf-8") for n in PAGES}
        self.own |= {f"assets/{n}": read_regular(SITE, f"assets/{n}") for n in ASSETS}
        self.quotable = "\n".join(map(self.sources.text, ("README.md", "docs/tutorial.md")))
        self.outputs = {}
        self.queue, self.pages, self.assets, self.problems, self.notes, self.index = [], {}, {}, [], [], []

    # ---- addresses ----------------------------------------------------------------------------
    def address(self, path):
        """Site address of a repository path; queues the page that shows it."""
        if path in CURATED:
            return CURATED[path]
        if not self.viewable(path):
            raise BuildError(f"not a tracked file this site may publish: {path}")
        if path in self.sources.folders:
            out = f"source/{path}/index.html"
        elif posixpath.splitext(path)[1].lower() in IMAGES:
            out = f"assets/repo/{path}"
            self.assets[out] = path
            return out
        elif path == ".github/workflows/ci.yml":
            # Pages excludes .github directories. Keep the Git path for reads and labels.
            out = "source/github/workflows/ci.yml.html"
        else:
            out = f"source/{path}.html"
        if out not in self.pages and (path, out) not in self.queue:
            self.queue.append((path, out))
        return out

    def viewable(self, path):
        if not self.sources.allowed(path):
            return False
        if path in self.sources.folders or posixpath.splitext(path)[1].lower() in IMAGES:
            return True
        data = self.sources.read(path)
        if len(data) > MAX_SOURCE:
            return False
        try:
            data.decode("utf-8")
        except UnicodeDecodeError:
            return False
        return True

    def destination(self, page, path, anchor):
        # Callers check the index and the read policy before routing links.
        if self.docs_only and path not in CURATED and posixpath.splitext(path)[1].lower() not in IMAGES:
            if anchor or not re.fullmatch(r"[A-Za-z0-9_./-]+", path):
                raise BuildError(f"review repository link: {path}#{anchor}")
            kind = "tree" if path in self.sources.folders else "blob"
            if kind == "tree":
                current = ROOT
                for part in Path(path).parts:
                    current /= part
                    if not stat.S_ISDIR(current.lstat().st_mode):
                        raise BuildError(f"expected directory: {path}")
            return f"{REPO}/{kind}/main/{path}"
        return relative(page, self.address(path)) + (f"#{anchor}" if anchor else "")

    def linker(self, source, page):
        here = posixpath.dirname(source)

        def link(url):
            if re.match(r"[a-z][a-z0-9+.-]*:", url, re.I) or url.startswith("#"):
                return url
            path, _, anchor = url.partition("#")
            path = posixpath.normpath(posixpath.join(here, path))
            if self.docs_only and not self.viewable(path):
                raise BuildError(f"{source}: unavailable repository link: {url}")
            if not self.sources.known(path):
                self.notes.append(f"{source}: link target is not a tracked file: {url}")
                return None
            if not self.viewable(path):
                return f"{REPO}/blob/HEAD/{path}"
            return self.destination(page, path, anchor)

        return link

    # ---- pages --------------------------------------------------------------------------------
    def shell(self, page, title, body, description="", active="", cls=""):
        text = self.own["pages/_shell.html"]
        current = lambda name: ' aria-current="page"' if active == name else ""  # noqa: E731
        values = {
            "title": esc(title), "description": esc(description), "class": cls, "body": body,
            "root": relative(page, "") or "./", "repo": REPO,
            "docs_current": current("docs"), "examples_current": current("examples"),
        }
        if page in self.pages:
            raise BuildError(f"duplicate page: {page}")
        self.pages[page] = re.sub(r"\{\{(\w+)\}\}", lambda m: values[m[1]], text)

    def sidebar(self, page):
        out = []
        for n, (group, items) in enumerate(MENU):
            links = "".join(
                f'<li><a href="{slug}.html"'
                + (' aria-current="page"' if page == f"docs/{slug}.html" else "")
                + f">{esc(title)}</a></li>"
                for slug, title in items
            )
            listing = f'<ul aria-labelledby="nav-{n}">{links}</ul>'
            if n == 0:
                out.append(f'<p class="nav-title" id="nav-{n}">{esc(group)}</p>{listing}')
            else:
                opened = " open" if any(page == f"docs/{slug}.html" for slug, _ in items) else ""
                out.append(f'<details{opened}><summary id="nav-{n}">{esc(group)}</summary>{listing}</details>')
        return (
            '<div class="side reader-side"><details class="menu"><summary>Docs menu</summary>'
            '<div class="search">\n'
            '      <label for="q">Search docs</label>\n'
            '      <input id="q" type="search" autocomplete="off" placeholder="Try “binder”" disabled>\n'
            '      <p id="q-status" class="sr" role="status"></p>\n'
            '      <ul id="q-results" hidden></ul>\n'
            '    </div><nav aria-label="Docs">' + "\n".join(out) + '</nav></details></div>'
        )

    def guide(self, slug, toc):
        page, ref = f"docs/{slug}.html", f"{slug}-reference.html"
        article = self.fragment(f"guides/{slug}.html", page).strip()
        # Remove layout whitespace between blocks, preserving code line breaks.
        article = re.sub(r"(?<=>)\n(?=</?(?:h2|p|dl|dt|div)\b)", "", article)
        heading = re.match(r'<h1 id="[^"]+">([^<]+)</h1><p class="lead">(.+?)</p>', article, re.S)
        if not heading or not heading[1].strip() or not heading[2].strip():
            raise BuildError(f"{page}: expected a guide title and lead")
        title = html.unescape(heading[1])
        description = html.unescape(re.sub(r"<[^>]+>", "", heading[2]))
        parsed = Refs()
        parsed.feed(article)
        # Keep old fragment URLs usable even with JavaScript disabled.
        aliases = "\n".join(
            f'<a class="section-link" id="{esc(anchor)}" href="{ref}#{esc(anchor)}">'
            'Open this section in the full reference →</a>'
            for _, _, anchor in toc if anchor not in parsed.ids
        )
        label = {"language": "Full specification", "apply-a-rule": "Transaction rule reference"}.get(slug, "Full reference")
        dest, next_label = GUIDES[slug]
        body = (
            f'<div class="docs reading">{self.sidebar(page)}<main id="main" class="prose reader" tabindex="-1">'
            f'{aliases}<div class="reader-bar"><span>Guide</span><a href="{ref}">{label} →</a></div>'
            f'{article}<nav class="reader-next" aria-label="Continue"><a href="index.html">← All guides</a>'
            f'<a href="{dest}.html">{esc(next_label)} →</a></nav></main></div>'
        )
        self.shell(page, f"{title} | SIV docs", body, description, "docs", "is-docs")
        # The transaction reference covers a separate example from the Python layers guide.
        short = title if slug == "apply-a-rule" else TITLES[slug]
        self.index.append([title if title.lower() == short.lower() else f"{short} · {title}", "", page])
        headings = re.findall(r'<h2 id="([^"]+)">([^<]+)</h2>', article)
        if len(headings) != parsed.levels.count(2):
            raise BuildError(f"{page}: expected plain h2 headings with explicit ids")
        for anchor, text in headings:
            self.index.append([short, html.unescape(text), f"{page}#{anchor}"])

    def docs_layout(self, page, title, article, toc, source, slug):
        entries = "".join(
            f'<li class="l{level}"><a href="#{esc(anchor)}">{esc(html.unescape(text))}</a></li>'
            for level, text, anchor in toc if level in (2, 3)
        )
        aside = f'<nav class="toc" aria-label="On this page"><p class="nav-title">On this page</p><ul>{entries}</ul></nav>' if entries else ""
        inline = f'<details class="inline-contents"><summary>On this page</summary><ul>{entries}</ul></details>' if entries else ""
        if slug in GUIDES:
            label, dest, action = "Technical reference", f"{slug}.html", "Short guide"
        else:
            label = "Hands-on tutorial"
            dest, action = "index.html", "All guides"
        body = (
            f'<div class="docs">{self.sidebar(page)}<main id="main" class="prose technical" tabindex="-1">'
            f'<div class="reader-bar"><span>{label}</span><a href="{dest}">{action} →</a></div>'
            f'{inline}{article}<p class="origin">Rendered from <code>{esc(source)}</code></p>'
            f'</main>{aside}</div>\n'
        )
        self.shell(page, f"{title} | SIV docs", body, f"{title} — SIV documentation.", "docs", "is-docs")

    def markdown(self, source, page, shift=0):
        link = self.linker(source, page)
        md = Markdown(link, link, shift)
        article = md.render(self.sources.text(source))
        self.problems += [f"{source}: unsupported math: {m}" for m in md.unknown_math]
        return article, md.toc

    def docs(self):
        outlines, references = {}, []
        for _, items in DOCS:
            for slug, title, source in items:
                if slug in GUIDES:
                    title += " · Reference"
                    page = f"docs/{slug}-reference.html"
                else:
                    page = f"docs/{slug}.html"
                article, toc = self.markdown(source, page)
                self.docs_layout(page, title, article, toc, source, slug)
                outlines[slug] = toc
                references.append([title, "", page])
                references.extend([title, html.unescape(text), f"{page}#{a}"] for level, text, a in toc if level > 1)
        for slug in GUIDES:
            self.guide(slug, outlines[slug])
        self.index.extend(references)

    def crumbs(self, path, page):
        parts, out = path.split("/"), []
        for n in range(1, len(parts)):
            out.append(f"<!--crumb:{'/'.join(parts[:n])}-->")
        return '<nav class="crumbs" aria-label="File path">' + "/".join(out + [f'<span aria-current="page">{esc(parts[-1])}</span>']) + "</nav>"

    def source(self, path, page):
        name, kind = posixpath.basename(path), posixpath.splitext(path)[1].lower()
        body = [self.crumbs(path, page)]
        if path in self.sources.folders:
            body.append(f"<h1>{esc(name)}</h1>")
            rows = []
            for rel in self.sources.children(path):
                label = esc(posixpath.basename(rel) + ("/" if rel in self.sources.folders else ""))
                rows.append(f'<li><a href="{relative(page, self.address(rel))}">{label}</a></li>' if self.viewable(rel) else f"<li>{label} <small>not shown here</small></li>")
            body.append(f'<ul class="files">{"".join(rows)}</ul>')
            if f"{path}/README.md" in self.sources.blobs:
                article, _ = self.markdown(f"{path}/README.md", page, shift=1)
                body.append(f'<section class="readme">{article}</section>')
        elif kind == ".md":
            article, _ = self.markdown(path, page)
            body.append(article if "<h1" in article else f"<h1>{esc(name)}</h1>{article}")
        else:
            text = self.sources.text(path).rstrip("\n")
            lines = "\n".join(str(n) for n in range(1, text.count("\n") + 2))
            body.append(f"<h1>{esc(name)}</h1>")
            body.append(f'<div class="numbered"><pre class="gutter" aria-hidden="true">{lines}</pre>{code_block(text, LANG.get(kind, ""), f"Contents of {name}")}</div>')
        example = path.startswith(("examples", "stdlib/examples"))
        self.shell(page, f"{path} | SIV", f'<main id="main" class="prose wide" tabindex="-1">{"".join(body)}</main>', f"{path} in the SIV repository.", "examples" if example else "docs", "is-source")

    def pilot_times(self):
        """Compare the six primary trials. Restorations and uncached controls have their own rows."""
        names = ("Invalidate cache", "Both files", "One Python file", "One TSX file",
                 "Tighten one rule", "No change")
        rows = list(csv.DictReader(self.sources.text("examples/field/production/timings.csv").splitlines()))
        medians = {}
        for name in names:
            trials = [r for r in rows if r["condition"] == name and r["round"] != "bypass"]
            if sorted(r["round"] for r in trials) != ["1", "2", "3"]:
                raise BuildError(f"Expected three observations for {name}")
            times = [float(r["wall_s"]) for r in trials]
            if any(not math.isfinite(t) or t <= 0 for t in times):
                raise BuildError(f"Invalid elapsed time for {name}")
            medians[name] = statistics.median(times)
        longest = max(medians.values())
        return "".join(
            f'<li><span>{name}</span>'
            f'<svg width="100%" height="10" aria-hidden="true"><rect width="{100 * seconds / longest:.2f}%" height="10"/></svg>'
            f'<span>{seconds:.2f} s</span></li>' for name, seconds in medians.items()
        )

    def terminals(self, name, recordings):
        """Animate literal lines from the reports. The full text is available without JS."""
        if name not in {"posthog", "etcd", "worker", "dubbo", "shipping", "siv"}:
            raise BuildError(f"Unknown terminal {name}")
        command = "siv --project examples/no-io-in-tx/shipping run" if name == "shipping" else "siv run"
        parts = []
        for side, status, rc in (("before", "FAIL", 1), ("after", "PASS", 0)):
            raw = recordings[name][side]
            lines = raw.splitlines()
            verdict = f"[{status}] " + ("core.ir_is_a_leaf " if name == "siv" else "")
            selection = []
            for match in ("L1 consistency:", "target ", verdict):
                line, = [line for line in lines if line.lstrip().startswith(match)]
                selection.append(html.escape(line))
            selection[-1] = selection[-1].replace(f"[{status}]", f"<b>[{status}]</b>", 1)
            excerpt = "\n".join(f"<span>{line}</span>" for line in selection)
            state = ("eager" if rc else "deferred") if name == "shipping" else side
            parts.append(
                f'<div class="terminal {state}" data-exit="{rc}">'
                '<div class="term-title"><span>CLI excerpt</span><span>CLI output</span>'
                f'<b>exit {rc}</b><button type="button" hidden>↻ Replay</button></div>'
                f'<div class="term-command"><span aria-hidden="true">$ </span><code>{command}</code></div>'
                '<details><summary><span>Full report</span><span>Show excerpt</span></summary>'
                f'<pre role="region" tabindex="0" aria-label="Full SIV report">{html.escape(raw)}</pre></details>'
                f'<pre class="excerpt" role="group" aria-label="Selected lines from the SIV report">{excerpt}</pre></div>')
        return "".join(parts)

    def replay_tables(self):
        """Use the observations for the same selection and revision as the replay."""
        root = "examples/field/survey/"
        cases = json.loads(self.sources.text(root + "history.json"))
        samples = list(csv.DictReader(self.sources.text(root + "history-times.csv").splitlines()))
        if len(samples) != 10 * len(cases) or len({s["siv"] for s in samples}) != 1:
            raise BuildError("Expected five trials per snapshot from a single SIV revision")

        tables = {}
        for key, case in cases.items():
            repo = case["repo"]
            if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", repo):
                raise BuildError(f"Invalid repository in {key}")
            rows = []
            for side, label in (("parent", "Before"), ("change", "After")):
                pin = case[side]
                rev = pin["rev"]
                files, count = int(pin["files"]), len(pin["findings"])
                trials = [s for s in samples if (s["case"], s["side"]) == (key, side)]
                if (not re.fullmatch(r"[0-9a-f]{40}", rev)
                        or sorted(r["trial"] for r in trials) != ["1", "2", "3", "4", "5"]
                        or any((r["rev"], int(r["files"]), int(r["subjects"]), int(r["findings"]))
                               != (rev, files, pin["subjects"], count) for r in trials)):
                    raise BuildError(f"Measurements do not match {key} {side}")
                times = []
                for field in ("first_ms", "repeat_ms"):
                    values = [float(s[field]) for s in trials]
                    if not all(math.isfinite(t) and t > 0 for t in values):
                        raise BuildError(f"Invalid {field} for {key} {side}")
                    times.append(f"<td>{statistics.median(values):,.0f} ms</td>")
                color = "hit" if count else "clear"
                rows.append(
                    f'<tr><th scope="row"><span>{label}</span> '
                    f'<a href="https://github.com/{repo}/tree/{rev}">{rev[:7]}</a></th>'
                    f'<td>{files:,}</td><td class="{color}">{count:,}</td>{"".join(times)}</tr>')
            tables[key] = (
                f'<table class="run-data" aria-label="{repo} {key} on the upstream commits">'
                '<thead><tr><th scope="col">Commit</th><th scope="col">Files</th>'
                '<th scope="col">Violations</th><th scope="col">First run</th>'
                '<th scope="col">Repeat</th></tr></thead><tbody>' + "".join(rows) + '</tbody></table>')
        return tables

    def survey_tables(self):
        """Show the recorded inputs and times, with no downloads at build time."""
        labels = {
            "go": ("Go test filenames", "Catch tests in ordinary Go files"),
            "python": ("Python test names", "Catch a definition that replaces an earlier test"),
            "rust": ("Rust workspace lints", "Check which crates declare a lint policy"),
            "typescript": ("JS and TS package releases", "Trace a workspace dependency to its provider"),
            "java": ("Maven build order", "Find a dependency that closes a cycle"),
            "rust-cycles": ("Cargo build order", "Reuse the cycle rule for required path dependencies"),
        }
        trials = list(csv.DictReader(self.sources.text("examples/field/survey/measurements.csv").splitlines()))
        if {row["lane"] for row in trials} != set(labels):
            raise BuildError("Unknown or missing project group in field measurements")
        tables = []
        for lane, (title, guide) in labels.items():
            rows = [r for r in trials if r["lane"] == lane]
            tables.append(f'<details><summary>{title} <span>{len(rows)} projects</span></summary>'
                          f'<p><a href="repo:examples/field/survey/{lane}/README.md">{guide} →</a></p>'
                          f'<div class="table" role="region" aria-label="{title} measurements" tabindex="0">'
                          '<table><thead><tr><th scope="col">Repository</th>'
                          + "".join(f'<th scope="col">{col}</th>' for col in
                                    ("Repo files", "Analyzed", "Subjects", "Existing", "Added", "First (ms)", "Repeat (ms)", "Edit (ms)"))
                          + '</tr></thead><tbody>')
            for row in rows:
                repo, rev = row["repo"], row["rev"]
                if not (re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", repo)
                        and re.fullmatch(r"[0-9a-f]{40}", rev)):
                    raise BuildError(f"Invalid repository snapshot for {title}")
                label = repo.replace("/", "/<wbr>")
                pin = f'<a href="https://github.com/{repo}/tree/{rev}">{label} <code>{rev[:7]}</code></a>'
                cells = "".join(f"<td>{int(row[k]):,}</td>" for k in
                                ("archive_files", "files", "subjects", "observed", "planted"))
                times = "".join(f"<td>{float(row[k]):,.0f}</td>" for k in ("cold_ms", "warm_ms", "edit_ms"))
                tables.append(f'<tr><th scope="row">{pin}</th>{cells}{times}</tr>')
            tables.append("</tbody></table></div></details>")
        return "".join(tables)

    def fragment(self, name, page):
        text = self.own[f"pages/{name}"]

        def quote(m):
            kind, path, span = m[1], m[2], m[3]
            body = self.sources.text(path).rstrip("\n")
            if kind == "lines":
                if not re.fullmatch(r"[0-9]+-[0-9]+", span or ""):
                    raise BuildError(f"{name}: invalid line range for {path}")
                a, b = map(int, span.split("-"))
                if not 1 <= a <= b <= len(body.split("\n")):
                    raise BuildError(f"{name}: invalid line range for {path}")
                body = "\n".join(body.split("\n")[a - 1 : b])
                if not body.strip():
                    raise BuildError(f"{name}: empty excerpt from {path}")
                pad = min(len(l) - len(l.lstrip()) for l in body.split("\n") if l.strip())
                body = "\n".join(l[pad:] for l in body.split("\n"))
            where = f", lines {span.replace('-', ' to ')}" if kind == "lines" else ""
            return code_block(body, LANG.get(Path(path).suffix, ""), m[4] or posixpath.basename(path) + where)

        def shell_block(m):
            heading = re.findall(r"<h[1-4][^>]*>(.*?)</h[1-4]>", m.string[: m.start()], re.S)[-1]
            return code_block(html.unescape(m[2]), m[1], f"Commands: {html.unescape(re.sub(r'<[^>]+>', '', heading))}")

        text = re.sub(r"\{\{(file|lines):([^:}|]+)(?::([\d-]+))?(?:\|([^}\n]+))?\}\}", quote, text)
        text = re.sub(r"\{\{code:(\w+)\}\}\n(.*?)\n\{\{/code\}\}", shell_block, text, flags=re.S)

        def link(m):
            path, _, anchor = m[1].partition("#")
            if not self.sources.known(path) or not self.viewable(path):
                self.problems.append(f"{name}: not a tracked path this site may publish: {path}")
                return "#"
            return self.destination(page, path, anchor)

        if "{{runs:" in text:
            tables = self.replay_tables()
            for key in re.findall(r"\{\{runs:([^}]+)\}\}", text):
                if key not in tables:
                    raise BuildError(f"{name}: unknown replay {key}")
                text = text.replace("{{runs:" + key + "}}", tables[key])
        if name in ("index.html", "examples.html"):
            if text.count("{{pilot_times}}") != 1:
                raise BuildError(f"{name}: expected one production timing chart")
            text = text.replace("{{pilot_times}}", self.pilot_times())
        if name == "examples.html":
            if text.count("{{survey}}") != 1:
                raise BuildError("examples.html: expected one survey table placeholder")
            text = text.replace("{{survey}}", self.survey_tables())
        text = re.sub(r"repo:([^\"\s]+)", link, text)
        if name == "index.html":
            recordings = json.loads(read_regular(SITE, "recordings.json"))
            counts = [re.findall(r"^ +target \. \(required\): (\d+) matched files$",
                                 recordings["siv"][side], re.M) for side in ("before", "after")]
            if len(counts[0]) != 1 or counts[0] != counts[1]:
                raise BuildError("Workspace reports must agree on a single file count")
            text = text.replace("{{workspace-files}}", counts[0][0])
            text = re.sub(r"\{\{terminal:(\w+)\}\}", lambda m: self.terminals(m[1], recordings), text)
        if name == "docs.html":
            if text.count("{{references}}") != 1:
                raise BuildError("docs.html: expected one reference directory")
            refs = "".join(f'<a href="{s}-reference.html">{esc(TITLES[s])}</a>' for s in GUIDES)
            text = text.replace("{{references}}", refs)
        if (name.startswith("guides/") or name == "docs.html") and "{{" in text:
            raise BuildError(f"{name}: unresolved directive")
        return text

    def template(self, name, page, title, description, active=""):
        self.shell(page, title, self.fragment(name, page), description, active, "is-" + Path(name).stem)

    def build(self):
        self.template("index.html", "index.html", "SIV — Build better systems. Faster.",
                      "Write code review rules your team, AI agents and CI can run. Try a Python example, replay real fixes and see what it costs to run 210 rules on a production repo.")
        self.template("examples.html", "examples/index.html", "Examples | SIV", "Runnable SIV examples and the result to expect from each.", "examples")
        self.index.extend([
            ["Production case study", "210 rules in a production monorepo", "examples/index.html#production"],
            ["Production case study", "Running backend checks", "examples/index.html#backend-setup"],
            ["Field studies", "11 upstream fixes, commits and timings", "examples/index.html#upstream"],
            ["Field studies", "PyTorch and Rerun before any edits", "examples/index.html#already-present"],
            ["Upstream fix", "PostHog N+1 queries on a Django list endpoint", "examples/index.html#posthog"],
            ["Upstream fix", "Bitnami etcd disruption budget and backup pods", "examples/index.html#etcd"],
            ["Upstream fix", "Open Wearables worker imports", "examples/index.html#worker"],
            ["Transaction example", "Django shipping label on rollback", "examples/index.html#shipping"],
            ["Migration example", "One head and a hidden cycle", "examples/index.html#hidden-cycle"],
            ["Upstream fix", "Apache Dubbo build cycles", "examples/index.html#dubbo"],
            ["Upstream fix", "CPython shadowed tests", "examples/index.html#cpython"],
            ["Controlled edit", "TanStack Query package dependencies", "examples/index.html#tanstack"],
            ["Open source survey", "Five rules on 49 repositories", "examples/index.html#survey"],
        ])
        self.template("docs.html", "docs/index.html", "Documentation | SIV", "Learn how SIV checks invariants, configure a project and interpret findings.", "docs")
        self.docs()
        if self.docs_only:
            if self.queue:
                raise BuildError("unexpected source pages in docs-only build")
        else:
            for folder in ("examples/no-io-in-tx", "examples/golden-set", "stdlib/examples"):
                self.address(folder)
            while self.queue:
                self.source(*self.queue.pop())
        for page, text in self.pages.items():
            def crumb(m, page=page):
                path = m[1]
                known = "examples/index.html" if path == "examples" else (f"source/{path}/index.html" if f"source/{path}/index.html" in self.pages else None)
                label = esc(path.rsplit("/", 1)[-1])
                return f'<a href="{relative(page, known)}">{label}</a>' if known else f"<span>{label}</span>"

            self.outputs[page] = re.sub(r"<!--crumb:(.+?)-->", crumb, text).encode()
        for out, path in self.assets.items():
            self.outputs[out] = self.sources.read(path)
        for name in ASSETS:
            self.outputs[f"assets/{name}"] = self.own[f"assets/{name}"]
        rows = self.search_rows()
        self.outputs["assets/search-index.js"] = ("window.SIV_INDEX=" + json.dumps(rows, ensure_ascii=False, separators=(",", ":")) + ";").encode()
        if self.problems:
            raise BuildError("\n".join(self.problems))
        return self

    def search_rows(self):
        rows = []
        for row in self.index:
            url = row[2]
            page, _, anchor = url.partition("#")
            if page == "docs/tutorial.html" and anchor in CHECKOUT_SECTIONS:
                rows.append([*row, SEARCH_TERMS.get(url, []), ["checkout"]])
            else:
                rows.append([*row, SEARCH_TERMS[url]] if url in SEARCH_TERMS else row)
        return rows

    def publish(self, verbose=False):
        """Check a complete sibling tree before moving the previous output."""
        previous = SITE / ".dist-previous"
        with tempfile.TemporaryDirectory(dir=SITE, prefix=".dist-stage-") as temp:
            candidate = Path(temp) / "output"
            for out, data in self.outputs.items():
                if Path(out).is_absolute() or ".." in Path(out).parts:
                    raise BuildError(f"invalid output path: {out}")
                write(candidate / out, data)
            problems = check(self, candidate, verbose)
            if problems:
                raise BuildError("\n".join(problems))
            if DIST.is_symlink():
                raise BuildError("site/dist is a symbolic link")
            if previous.exists() or previous.is_symlink():
                raise BuildError(f"inspect the previous output before rebuilding: {previous}")
            if DIST.exists() and not DIST.is_dir():
                raise BuildError("site/dist is not a directory")
            had_output = DIST.exists()
            if had_output:
                DIST.rename(previous)
            try:
                candidate.rename(DIST)
            except BaseException:
                if had_output:
                    previous.rename(DIST)
                raise
            if had_output:
                shutil.rmtree(previous)


def relative(page, target):
    rel = posixpath.relpath(target or ".", posixpath.dirname(page) or ".")
    return rel + "/" if not target else rel


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


# ---- checks -----------------------------------------------------------------------------------
class Refs(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids, self.refs, self.dupes, self.noalt = set(), [], [], 0
        self.levels, self.unnamed = [], 0

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if "id" in a:
            (self.dupes.append(a["id"]) if a["id"] in self.ids else self.ids.add(a["id"]))
        if re.fullmatch(r"h[1-6]", tag):
            self.levels.append(int(tag[1]))
        self.unnamed += a.get("tabindex") == "0" and not (a.get("role") and a.get("aria-label"))
        self.noalt += tag == "img" and not a.get("alt")
        for key in ("href", "src"):
            if a.get(key):
                self.refs.append(a[key])


def check(site, root, verbose=False):
    problems, parsed = [], {}
    present = {f.relative_to(root).as_posix() for f in root.rglob("*") if not f.is_dir()}
    problems += [f"unexpected or missing output: {f}" for f in sorted(present ^ set(site.outputs))]
    for f in root.rglob("*.html"):
        p = Refs()
        p.feed(f.read_text("utf-8"))
        parsed[f] = p
    # Check the script in the staged or packaged tree without executing it.
    targets = {url for _, _, url in site.index}
    try:
        script = read_regular(root, "assets/search-index.js").decode("utf-8")
        prefix = "window.SIV_INDEX="
        if not script.startswith(prefix) or not script.endswith(";"):
            raise ValueError
        rows = json.loads(script[len(prefix):-1])
        if not isinstance(rows, list) or not all(
            isinstance(row, list) and len(row) >= 3 and isinstance(row[2], str) for row in rows
        ):
            raise ValueError
    except (BuildError, OSError, ValueError):
        problems.append("invalid packaged search index")
    else:
        if rows != site.search_rows():
            problems.append("packaged search index differs from generated rows")
        targets.update(row[2] for row in rows)
    # Search uses root-relative addresses, even when opened from a nested page.
    for url in sorted(targets):
        path, _, anchor = url.partition("#")
        target = root / path
        if target not in parsed or (anchor and anchor not in parsed[target].ids):
            problems.append(f"invalid search target: {url}")
    count = 0
    for f, p in parsed.items():
        name = f.relative_to(root).as_posix()
        problems += [f"{name}: duplicate id {d}" for d in p.dupes]
        if p.noalt:
            problems.append(f"{name}: image without alt text")
        if p.levels.count(1) != 1:
            problems.append(f"{name}: {p.levels.count(1)} h1 elements")
        problems += [f"{name}: heading jumps from h{a} to h{b}" for a, b in zip(p.levels, p.levels[1:]) if b > a + 1]
        if p.unnamed:
            problems.append(f"{name}: {p.unnamed} scrollable blocks without a role and name")
        for ref in p.refs:
            if re.match(r"[a-z][a-z0-9+.-]*:", ref):
                continue
            count += 1
            path, _, anchor = ref.partition("#")
            target = (f.parent / path).resolve() if path else f
            if target.is_dir():
                target /= "index.html"
            if not target.is_relative_to(root) or not target.is_file():
                problems.append(f"{name}: broken link {ref}")
            elif anchor and target in parsed and html.unescape(anchor) not in parsed[target].ids:
                problems.append(f"{name}: missing anchor {ref}")
    # Only text marked <samp data-src> is compared with the documentation.
    for t in PAGES:
        for quoted in re.findall(r"<samp data-src>(.*?)</samp>", site.own[f"pages/{t}"], re.S):
            if html.unescape(quoted).strip() not in site.quotable:
                problems.append(f"{t}: not in README or tutorial: {quoted.strip()}")
    if verbose:
        print(f"checked {len(parsed)} pages, {count} internal references, {len(site.index)} search targets")
        print("not checked: external links, shell commands, claims in the text, contrast, browsers, assistive technology")
    return problems


def main(args):
    unknown = set(args) - {"--check", "--allow-modified", "--docs-only"}
    if unknown:
        raise BuildError(f"unknown option: {' '.join(sorted(unknown))}")
    built = Site("--allow-modified" in args, docs_only="--docs-only" in args).build()
    built.publish(verbose="--check" in args)
    print(f"built {len(built.pages)} pages in {DIST}")
    for note in sorted(set(built.notes)):
        print("note, link in the repository's own docs shown as text:", note)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except BuildError as error:
        sys.exit(f"build stopped, dist not changed:\n{error}")
