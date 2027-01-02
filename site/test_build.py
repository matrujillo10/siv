"""Tests for the site builder. Standard library and Git only: python3 site/test_build.py

Each build runs in a throwaway repository, made from this repository's committed files plus
synthetic ones. Nothing is written to this working tree and no local file is planted in it.
"""
import csv
import html
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tarfile
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
SITE = Path(__file__).resolve().parent
sys.path.insert(0, str(SITE))
from sivmd import Markdown  # noqa: E402

ENV = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")} | {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
MARK = "SYNTHETIC-MARKER"
FOLDER = "examples/no-io-in-tx/quickstart"


def git(root, *args):
    return subprocess.run(["git", "-C", str(root), *args], env=ENV, check=True, capture_output=True).stdout


class BuildTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.archive = git(SITE.parent, "archive", "--format=tar", "HEAD")

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="siv-site-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp)
        self.root, self.outside = self.tmp / "repo", self.tmp / "outside"
        self.root.mkdir()
        self.outside.mkdir()
        with tarfile.open(fileobj=BytesIO(self.archive)) as tar:
            tar.extractall(self.root)
        shutil.rmtree(self.root / "site", ignore_errors=True)
        shutil.copytree(SITE, self.root / "site", ignore=shutil.ignore_patterns("dist", ".dist-*", "__pycache__", "*.tar.gz"))
        git(self.root, "init", "-q")
        git(self.root, "add", "-A")
        self.dist = self.root / "site/dist"

    def put(self, path, text, track=False):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, "utf-8")
        if track:
            git(self.root, "add", "-f", path)

    def build(self, *args, env=None):
        return subprocess.run([sys.executable, str(self.root / "site/build.py"), *args], env=ENV | (env or {}), capture_output=True, text=True)

    def ok(self, *args, **kw):
        run = self.build(*args, **kw)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        return run

    def stopped(self, reason, **kw):
        """The build fails for this reason and leaves an earlier dist alone."""
        self.dist.mkdir(exist_ok=True)
        (self.dist / "earlier").write_text("kept")
        run = self.build(**kw)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn(reason, run.stderr)
        self.assertEqual([p.name for p in self.dist.iterdir()], ["earlier"])
        self.assertEqual((self.dist / "earlier").read_text(), "kept")

    def published(self, needle):
        return [p for p in self.dist.rglob("*") if needle in p.name or (p.is_file() and needle.encode() in p.read_bytes())]

    def test_only_tracked_planned_files_are_published(self):
        self.put(f"{FOLDER}/tracked_ok.py", f"# {MARK}-tracked\n", track=True)
        self.put(f"{FOLDER}/untracked_local.py", f"# {MARK}-untracked\n")
        self.put(f"{FOLDER}/untracked_dir/notes.md", f"# {MARK}-untracked\n")
        self.put(".gitignore", (self.root / ".gitignore").read_text() + "\n*.ignored.toml\n", track=True)
        self.put(f"{FOLDER}/local.ignored.toml", f"x = '{MARK}-ignored'\n")
        self.put(f"{FOLDER}/.env", f"X={MARK}-hidden\n", track=True)
        self.put(f"{FOLDER}/.local/config.toml", f"x = '{MARK}-hidden'\n", track=True)
        self.put(f"{FOLDER}/synthetic.pem", f"{MARK}-type\n", track=True)
        self.put(f"{FOLDER}/synthetic.csv", f"{MARK}-nonfield\n", track=True)
        self.put("private/plan.md", f"# {MARK}-place\n", track=True)
        self.put("site/assets/stray_synthetic.txt", f"{MARK}-asset\n", track=True)
        (self.outside / "target.py").write_text(f"# {MARK}-outside\n")
        os.symlink(self.outside / "target.py", self.root / FOLDER / "tracked_link.py")
        git(self.root, "add", f"{FOLDER}/tracked_link.py")
        os.symlink(self.outside, self.root / FOLDER / "untracked_link")
        self.ok("--check")
        self.assertTrue(self.published(f"{MARK}-tracked"))
        for hidden in ("untracked", "ignored", "hidden", "type", "nonfield", "place", "asset", "outside"):
            self.assertEqual(self.published(f"{MARK}-{hidden}"), [], hidden)
        for name in ("untracked_local", "untracked_dir", "local.ignored", "tracked_link", "untracked_link", "stray_synthetic"):
            self.assertEqual(self.published(name), [], name)

    def test_link_to_untracked_file_becomes_text(self):
        self.put(f"{FOLDER}/untracked_local.py", f"# {MARK}\n")
        self.put(f"{FOLDER}/README.md", "# Page\n\n[words](untracked_local.py)\n", track=True)
        self.assertIn("is not a tracked file: untracked_local.py", self.ok("--check").stdout)
        self.assertEqual(self.published("untracked_local"), [])

    def test_tracked_file_or_folder_replaced_by_a_link_stops_the_build(self):
        target = self.root / FOLDER / "app/checkout.py"
        shutil.copy(target, self.outside / "checkout.py")
        target.unlink()
        os.symlink(self.outside / "checkout.py", target)
        self.stopped("symbolic link")
        target.unlink()
        shutil.copy(self.outside / "checkout.py", target)
        shutil.move(self.root / FOLDER / "app", self.outside / "app")
        os.symlink(self.outside / "app", self.root / FOLDER / "app")
        self.stopped("symbolic link")

    def test_modified_file_stops_the_build_unless_allowed(self):
        self.put("docs/glossary.md", f"# Glossary\n\n{MARK}\n")
        self.stopped("differs from Git's index")
        self.ok("--allow-modified")
        self.assertTrue(self.published(MARK))

    def test_guides_references_and_search_from_clean_sources(self):
        self.put("site/pages/guides/local.html", MARK, track=True)
        self.ok("--check")
        self.assertFalse(self.published(MARK))
        docs = self.dist / "docs"
        home = (docs / "index.html").read_text()
        refs = sorted(docs.glob("*-reference.html"))
        self.assertEqual(len(refs), 17)
        self.assertIn('href="overview.html"', home)
        self.assertIn("System Invariant Verification", home)
        self.assertNotIn("Why does checkout reach S3?", home)
        trace = (docs / "rules-code.html").read_text()
        starters = ["rules-code", "rules-data", "rules-infra"]
        for page, suffix in ((home, ""), (home, "-reference"), (trace, "")):
            order = [page.index(f'href="{slug}{suffix}.html"') for slug in starters]
            self.assertEqual(order, sorted(order))
        for current, following in zip(["baselines", *starters], starters):
            guide = (docs / f"{current}.html").read_text()
            self.assertIn(f'href="{following}.html"', guide.split('class="reader-next"')[1])
        steps = ["queries", "extract", "map", "evaluate", "fix"]
        offsets = [trace.index(f'<h2 id="{step}">') for step in steps]
        self.assertEqual(offsets, sorted(offsets))
        self.assertIn('href="rules-code.html#queries"', home)
        for concept in ("py.Query", "Layers.Query", "query.layer", "app/users/service.py:5"):
            self.assertIn(concept, home)
            self.assertIn(concept, trace)
        for slug, rule, fix in (
            ("data", "data.tenant_column", "uuid NOT NULL REFERENCES organizations"),
            ("infra", "infra.serving_workloads_have_readiness_probe", "/readyz"),
        ):
            example = (docs / f"rules-{slug}.html").read_text()
            sections = ["example", "extract", "map", "evaluate", "fix", "project"]
            offsets = [example.index(f'<h2 id="{step}">') for step in sections]
            self.assertEqual(offsets, sorted(offsets))
            visible = re.sub(r"</?span[^>]*>", "", example)  # Syntax highlighting splits SQL tokens.
            for text in (rule, fix, "Before ·", "After ·", "siv --project"):
                self.assertIn(text, visible)
        overview = (docs / "overview.html").read_text()
        self.assertIn("How SIV works</h1>", overview)
        self.assertIn("siv run", overview)
        sections = ["invariants", "evaluation", "coverage", "fixture", "simulation", "shop"]
        positions = [overview.index(f'<h2 id="{anchor}">') for anchor in sections]
        self.assertEqual(positions, sorted(positions))
        self.assertIn("Transaction tutorial · S3, shipping, inventory and shop", home)
        for output in self.dist.rglob("*"):
            if output.is_file():
                self.assertNotIn(b"receipt", output.read_bytes().lower(), str(output))
        self.assertTrue((docs / "tutorial.html").is_file())
        self.assertFalse((docs / "tutorial-reference.html").exists())
        index = (self.dist / "assets/search-index.js").read_text()
        targets = {row[2] for row in json.loads(index.removeprefix("window.SIV_INDEX=").removesuffix(";"))}
        for ref in refs:
            guide = docs / ref.name.replace("-reference.html", ".html")
            self.assertIn(f'href="{ref.name}"', home)
            self.assertIn(f'href="{ref.name}"', guide.read_text())
            self.assertIn(f'href="{guide.name}"', ref.read_text())
            self.assertIn(f"docs/{ref.name}", targets)
            self.assertIn(f"docs/{guide.name}", targets)
            for page in (guide, ref):
                self.assertIn('id="main"', page.read_text())
            for anchor in re.findall(r'<h[1-6] id="([^"]+)"', ref.read_text()):
                self.assertIn(f'id="{anchor}"', guide.read_text())
        short = (docs / "language.html").read_text()
        apply = (docs / "apply-a-rule.html").read_text()
        commands = html.unescape(re.sub(r"</?span[^>]*>", "", apply))
        self.assertIn('export PATH="$PWD/target/debug:$PATH"\ncd examples/python-layers', commands)
        self.assertIn("Z3", apply)
        cli = (docs / "cli.html").read_text()
        baselines = (docs / "baselines.html").read_text()
        for page, dest in ((apply, "cli"), (cli, "baselines"), (baselines, "rules-code")):
            self.assertIn(f'href="{dest}.html"', page.split('class="reader-next"')[1])
        for text in ("siv facts --stats", "siv binder --resolved", "NO_EVIDENCE", "get_user()"):
            self.assertIn(text, cli)
        stages = ["workflow", "freeze", "new-query", "prune"]
        positions = [baselines.index(f'<h2 id="{stage}">') for stage in stages]
        self.assertEqual(positions, sorted(positions))
        for text in ("[BASELINED] arch.queries_in_db", "app/users/controller.py:5",
                     "siv baseline freeze", "siv baseline prune", "find_user()"):
            self.assertIn(text, baselines)
        for page in (overview, short, apply, cli, baselines):
            self.assertIn("arch.queries_in_db", page)
            self.assertIn("app/users/service.py:5", page)
        self.assertNotIn("tenant_id", overview)
        self.assertNotIn("no_io_in_tx", short + apply)
        self.assertIn('href="language.html"', overview.split('class="reader-next"')[1])
        self.assertIn('href="apply-a-rule.html"', short.split('class="reader-next"')[1])
        self.assertIn('href="rules-code.html#imports"', apply)
        self.assertIn("find_user(conn, user_id)", apply)
        self.assertIn("4 queries and 10 dependencies", apply)
        self.assertIn("3 queries and 11 dependencies", apply)
        full = (docs / "language-reference.html").read_text()
        grammar = "3-formal-grammar-ebnf"
        self.assertIn("Formal Grammar (EBNF)", full)
        self.assertNotIn("Formal Grammar (EBNF)", short)
        self.assertIn(f'href="language-reference.html#{grammar}"', short)
        self.assertIn(f"docs/language-reference.html#{grammar}", targets)
        self.assertIn("docs/overview.html#fixture", targets)
        self.assertIn("docs/overview.html#simulation", targets)
        self.assertIn("docs/overview.html#shop", targets)

        glossary = (docs / "glossary.html").read_text()
        for label in ("Extractor", "Fact", "Metamodel", "Binder", "Invariant", "Verdict", "Blind spot"):
            self.assertIn(f"<dt>{label}</dt>", glossary)
        for term in ("site_name", "app/users/service.py:5", "py.Dependency", "Layers.Query",
                     "arch.queries_in_db", "arch.module_imports", "BASELINED", "NO_EVIDENCE"):
            self.assertIn(term, glossary)
        reference = (docs / "glossary-reference.html").read_text()
        rows = re.findall(r"<tr>(<td.*?</td>)</tr>", reference)
        self.assertGreaterEqual(len(rows), 49)
        for row in rows:
            self.assertEqual(len(re.findall(r"<td[^>]*>.+?</td>", row)), 3)
        for term in ("Fingerprint", "app/users/service.py:Query:execute:1", "declarative_exact", "planned"):
            self.assertIn(term, reference)

        architecture = (docs / "architecture.html").read_text()
        for level in ("l0", "l1", "l2"):
            self.assertIn(f"docs/architecture.html#{level}", targets)
        visible = html.unescape(re.sub(r"</?span[^>]*>", "", architecture))
        for term in ("app/users/service.py:5", "arch.queries_in_db", "arch.module_imports",
                     "siv --project policy check --strict", "siv check --strict",
                     "siv run --profile", "siv test policy --rule arch.queries_in_db", "siv certify policy", "siv certify extractor",
                     "L2 CERTIFIED · policy", "L2 CERTIFIED · extractor", "L2 FAILED · extractor"):
            self.assertIn(term, visible)
        fixture = visible.split('data-lang="jsonl"', 1)[1].split("<code>", 1)[1].split("</code>", 1)[0]
        header, dependency, query = map(json.loads, fixture.splitlines())
        self.assertEqual(header, {"kind": "header", "schema_version": 1})
        self.assertEqual((dependency["type"], dependency["line"]), ("py.Dependency", 1))
        self.assertEqual((query["type"], query["line"], query["attrs"]["layer"]), ("py.Query", 5, "service"))

        # Both inputs must stay live, without reading the previous output.
        self.put("docs/glossary.md", "# Glossary\n\n## New section\n\n" + MARK, track=True)
        path = "site/pages/guides/glossary.html"
        self.put(path, (self.root / path).read_text() + "<p>Local guide change</p>")
        self.ok()
        self.assertIn(MARK, (docs / "glossary-reference.html").read_text())
        self.assertNotIn(MARK, (docs / "glossary.html").read_text())
        self.assertIn("Local guide change", (docs / "glossary.html").read_text())
        self.assertIn('href="glossary-reference.html#new-section"', (docs / "glossary.html").read_text())

    def test_pages_artifact_keeps_inventory_and_links(self):
        import build

        with patch.multiple(build, ROOT=self.root, SITE=self.root / "site", DIST=self.dist):
            site = build.Site().build()
            site.publish()

        # Model the Pages exclusions conservatively, including nested .github.
        artifact = self.tmp / "artifact"
        shutil.copytree(self.dist, artifact, ignore=shutil.ignore_patterns(".*"))
        self.assertEqual(build.check(site, artifact), [])
        workflow = "source/github/workflows/ci.yml.html"
        self.assertIn(f'href="../{workflow}"', (artifact / "docs/tutorial.html").read_text())
        self.assertIn(".github/workflows/ci.yml", (artifact / workflow).read_text())

        # Change only the packaged script, keeping the generator's index intact.
        index = artifact / "assets/search-index.js"
        script = index.read_bytes()
        target = b"docs/overview.html#fixture"
        self.assertEqual(script.count(target), 1)
        index.write_bytes(script.replace(target, b"docs/overview.html#missing-fixture"))
        self.assertIn("invalid search target: docs/overview.html#missing-fixture", build.check(site, artifact))
        index.write_bytes(b"window.SIV_INDEX=[];")
        self.assertIn("packaged search index differs from generated rows", build.check(site, artifact))
        index.write_bytes(b"window.SIV_INDEX=[;")
        self.assertIn("invalid packaged search index", build.check(site, artifact))

    def test_landing_matches_readme_and_python_example(self):
        self.ok("--docs-only", "--check")
        landing = (self.dist / "index.html").read_text()
        readme = (self.root / "README.md").read_text()
        headline = re.search(r'<h1 align="center">(.+?)</h1>', readme)[1]
        subtitle = re.search(r'<p align="center"><strong>([^<]+)</strong><br>\s*([^<]+)</p>', readme)
        intro = landing.split('<section class="intro"', 1)[1].split('</section>', 1)[0]
        self.assertIn(f'<h1 id="headline">{headline}</h1>', intro)
        self.assertIn(f'<p>{subtitle[1]} <span>{subtitle[2]}</span></p>', intro)
        quickstart = landing.split('id="quickstart"', 1)[1].split('id="agent-start"', 1)[0]
        commands = re.findall(r"```sh\n(.*?)\n```", readme.split("## Field studies", 1)[0], re.S)
        self.assertEqual(len(commands), 3)
        rendered = html.unescape(re.sub(r"<[^>]*>", "", quickstart))
        for command in commands:
            self.assertIn(command, rendered)
        self.assertIn('src="docs/assets/siv-logo.svg"', readme)
        banner = (self.root / "docs/assets/siv-logo.svg").read_text()
        strands = r'pathLength="1000" d="([^"]+)"'
        inputs = re.findall(strands, landing)
        self.assertEqual(len(inputs), 7)
        self.assertEqual(inputs, re.findall(strands, banner))
        mark = (self.root / "site/assets/icon.svg").read_text().split("</title>")[1].split("</svg>")[0]
        self.assertIn(mark, banner)
        self.assertIn("prefers-reduced-motion: no-preference", banner)
        example = self.root / "examples/python-layers"
        direct = (example / "app/users/service.py").read_text().splitlines()[4]
        self.assertIn("conn.execute(", direct)
        self.assertIn(direct.split("row = ", 1)[1], (example / "app/users/db/queries.py").read_text())
        self.assertIn("find_user(conn, user_id)", (example / "fixed/service.py").read_text())
        for term in ("app/users/service.py:5", "find_user()", "Extract", "Map", "Evaluate"):
            self.assertIn(term, (self.dist / "docs/index.html").read_text())
        shipping = self.root / "examples/no-io-in-tx/shipping"
        tutorial = (self.dist / "docs/tutorial.html").read_text()
        for version in ("app", "fixed"):
            source = (shipping / version / "checkout.py").read_text().splitlines()
            excerpt = "\n".join(source[7:])
            self.assertIn(excerpt, rendered)
            self.assertIn(excerpt, html.unescape(re.sub(r"<[^>]*>", "", tutorial)))
            if version == "app":
                self.assertIn(excerpt, readme)
        for term in ("app/checkout.py:8", "tx.reaches(io, via: calls, avoiding: AsyncBoundary)"):
            self.assertIn(term, rendered)
            self.assertIn(term, readme)
        for term in ("Extract", "Map", "Evaluate"):
            self.assertIn(term, landing)

    def test_landing_field_studies_match_recorded_runs(self):
        self.ok("--docs-only", "--check")
        landing = (self.dist / "index.html").read_text()
        examples = (self.dist / "examples/index.html").read_text()
        survey = self.root / "examples/field/survey"
        history = json.loads((survey / "history.json").read_text())
        self.assertEqual(len(history), 11)
        self.assertEqual(sum(not pair["change"]["findings"] for pair in history.values()), 9)
        with (survey / "measurements.csv").open(newline="") as rows:
            trials = list(csv.DictReader(rows))
        self.assertIn(f'{len(trials)} controlled edits', landing)
        self.assertIn(f'{len({row["repo"] for row in trials})} open source projects', landing)

        def panel(name):
            return landing.split(f'id="{name}-case"', 1)[1].split('</article>', 1)[0]

        for name, number in (("posthog", 111265), ("etcd", 17001), ("worker", 2228), ("dubbo", 10259)):
            pair = history[name]
            self.assertEqual(pair["change"]["findings"], [])
            self.assertIn(f'https://github.com/{pair["repo"]}/pull/{number}', panel(name))
            self.assertIn(f'python3 examples/field/survey/history.py {name}', examples)
        with (survey / "history-times.csv").open(newline="") as stream:
            times = list(csv.DictReader(stream))
        for key, case in history.items():
            section = examples.split(f'id="runs-{key}">', 1)[1].split("</article>", 1)[0]
            for side in ("parent", "change"):
                pin = case[side]
                href = f'https://github.com/{case["repo"]}/tree/{pin["rev"]}'
                sample = [r for r in times if r["case"] == key and r["side"] == side]
                elapsed = "".join(f"<td>{statistics.median(float(r[f]) for r in sample):,.0f} ms</td>"
                                  for f in ("first_ms", "repeat_ms"))
                color = "hit" if pin["findings"] else "clear"
                expected = (f'{href}">{pin["rev"][:7]}</a></th><td>{pin["files"]}</td>'
                            f'<td class="{color}">{len(pin["findings"])}</td>{elapsed}</tr>')
                self.assertIn(expected, section)
                if key in ("posthog", "etcd", "worker", "dubbo"):
                    self.assertIn(expected, panel(key))
        worker = history["worker"]["parent"]
        self.assertEqual(worker["subjects"], history["worker"]["change"]["subjects"])
        self.assertIn(f'{worker["files"]} Python files', panel("worker"))
        self.assertIn(f'{len(worker["findings"])} of {worker["subjects"]} tasks unreachable', panel("worker"))
        self.assertIn(f'{worker["subjects"]} of {worker["subjects"]} tasks reachable', panel("worker"))
        self.assertIn(f'save_sdk_sleep_task.py:{worker["findings"][0][1]}', examples)
        self.assertIn('root.reaches(owner, via: imports)', html.unescape(re.sub(r"<[^>]*>", "", panel("worker"))))
        dubbo = history["dubbo"]["parent"]
        self.assertIn(f'{len(dubbo["findings"])} declarations', panel("dubbo"))
        self.assertIn(f'{dubbo["files"]} Maven files', panel("dubbo"))
        python = history["cpython"]["parent"]
        self.assertIn(f'Line {python["findings"][0][1]} shadows', examples)
        self.assertIn(f'{python["subjects"]} definitions', examples)
        self.assertIn('test_functions.py#L691', examples)
        self.assertIn('test_functions.py#L1564', examples)
        [query] = [row for row in trials if row["repo"] == "TanStack/query"]
        self.assertIn(f'{query["planted"]} unchanged manifests', examples)
        self.assertIn(f'{query["observed"]} findings in {query["files"]} manifests', examples)
        self.assertIn('python3 examples/field/survey/run.py --repo TanStack/query', examples)
        self.assertEqual(panel("production").split("<ul>")[1].split("</ul>")[0],
                         examples.split('<figure class="pilot-times">')[1].split("<ul>")[1].split("</ul>")[0])

    def test_cli_excerpts_are_lines_of_the_complete_recorded_reports(self):
        self.ok("--docs-only", "--check")
        page = (self.dist / "index.html").read_text()
        reports = json.loads((self.root / "site/recordings.json").read_text())
        source = self.root / "examples/field/survey"
        history = json.loads((source / "history.json").read_text())
        self.assertEqual(page.count('class="terminal '), 12)
        for name in ("posthog", "etcd", "worker", "dubbo", "siv", "shipping"):
            start = 'class="boundary"' if name == "shipping" else f'id="{name}-case"'
            section = page.split(start, 1)[1].split('class="terminal ', 3)
            for block, side, ref, code in zip(section[1:3], ("before", "after"), ("parent", "change"),
                                                (1, 0), strict=True):
                raw = reports[name][side]
                self.assertIn(f'data-exit="{code}"', block.partition(">")[0])
                self.assertIn(html.escape(raw), block)
                excerpt = re.search(r'class="excerpt"[^>]*>(.*?)</pre>', block, re.S)[1]
                printed = html.unescape(re.sub(r"<[^>]*>", "", excerpt)).splitlines()
                self.assertEqual(len(printed), 3)
                self.assertIn("[FAIL]" if code else "[PASS]", printed[-1])
                for line in printed:
                    self.assertIn(line, raw.splitlines())
                hits = [s for s in raw.splitlines() if "(violating entity:" in s]
                if name == "siv":
                    self.assertEqual(len(hits), code)
                    if code:
                        self.assertIn("crates/siv-ir/Cargo.toml:1:", hits[0])
                        self.assertIn("(violating entity: siv-ir)", hits[0])
                if name in history:
                    expected = history[name][ref]
                    self.assertIn(f'{expected["files"]} matched files', raw)
                    self.assertEqual(len(hits), len(expected["findings"]))
                    for key, line in expected["findings"]:
                        path = expected.get("source_file") or key.split("#")[0]
                        self.assertTrue(any(f"{path}:{line}:" in s and f"(violating entity: {key})" in s
                                            for s in hits), (name, side, key, line))

    def test_measurements_stay_with_the_recorded_revision(self):
        self.ok("--docs-only", "--check")
        page = (self.dist / "index.html").read_text()
        table = page.split('aria-label="SIV workspace control"')[1].split("</table>")[0]
        readme = (self.root / "siv/README.md").read_text()
        reports = json.loads((self.root / "site/recordings.json").read_text())
        revision = reports["siv_revision"]
        survey = self.root / "examples/field/survey"
        with (survey / "history-times.csv").open(newline="") as stream:
            self.assertEqual({r["siv"] for r in csv.DictReader(stream)}, {revision})
        link = f"https://github.com/matrujillo10/siv/tree/{revision}"
        examples = (self.dist / "examples/index.html").read_text()
        self.assertIn(f'href="{link}">SIV {revision[:7]}</a>', examples)
        self.assertIn(f'SIV {revision[:7]}]({link})', (survey / "history.md").read_text())
        self.assertIn(f'href="{link}">{revision[:7]}</a>', table)
        self.assertIn(f'[{revision[:7]}]({link})', readme)
        files = re.search(r"SIV checked (\d+)\s+files", readme)[1]
        self.assertEqual(table.count(f"</th><td>{files}</td>"), 2)
        for side in ("before", "after"):
            self.assertIn(f"target . (required): {files} matched files", reports["siv"][side])

    def test_timing_data_is_bound_to_the_exact_commit(self):
        path = "examples/field/survey/history-times.csv"
        data = (self.root / path).read_text()
        rev = data.splitlines()[1].split(",")[2]
        self.put(path, data.replace(rev, "0" * 40, 1), track=True)
        self.stopped("Measurements do not match")

    def test_worked_examples_link_to_the_evidence(self):
        self.ok("--docs-only", "--check")
        home = (self.dist / "docs/index.html").read_text()
        for name, anchor, evidence in [
            ("rules-code", "list-queries", "v.renders(r) and r.follows(fk)"),
            ("rules-infra", "budget", "b.selects(j)"),
            ("rules-code", "worker-startup", "root.reaches(owner, via: imports)"),
            ("language", "go-signature", "var _ consumer = (*Router)(nil)"),
            ("language", "guide-change", "g.feature == a.feature"),
            ("rules-infra", "selector", "track: stable"),
            ("baselines", "complexity", "f.complexity <= previous.f.complexity"),
        ]:
            page = (self.dist / "docs" / (name + ".html")).read_text()
            section = page.split(f'<h2 id="{anchor}">', 1)[1].split("<h2 ", 1)[0]
            self.assertIn(evidence, html.unescape(re.sub(r"<[^>]*>", "", section)))
            self.assertIn('data-lang="bash"', section)
            self.assertIn(f'href="{name}.html#{anchor}"', home)
        cycle = (self.dist / "examples/index.html").read_text().split('id="hidden-cycle">', 1)[1].split("</article>", 1)[0]
        self.assertIn("history.one_head", cycle)
        self.assertIn("acyclic(parent)", html.unescape(re.sub(r"<[^>]*>", "", cycle)))
        self.assertIn("siv/integration/hidden-cycle.toml", cycle)

    def test_docs_only_links_and_scope(self):
        self.ok("--docs-only", "--check")
        self.assertFalse((self.dist / "source").exists())
        files = [p for p in self.dist.rglob("*") if p.is_file()]
        self.assertEqual(len(files), 44)
        self.assertEqual(len(list(self.dist.rglob("*.html"))), 38)
        self.assertTrue((self.dist / "assets/repo/docs/assets/inventory-sync.png").is_file())
        pages = "\n".join(p.read_text() for p in files if p.suffix == ".html")
        self.assertFalse(list(self.dist.rglob("adr-*.html")))
        self.assertNotRegex(pages, r"(?i)\badr[-/]\d+|design decisions")
        self.assertNotIn("docs/adr", (self.dist / "assets/search-index.js").read_text())
        for term in ("orderdesk.adapters.sql_repo", "arch.layer_isolation", "arch.forbidden_external_imports"):
            self.assertIn(term, (self.dist / "docs/rules-code.html").read_text())
        self.assertIn("arch.queries_in_db", pages)
        self.assertIn("app/users/service.py:5", pages)
        self.assertIn("arch.module_imports", pages)
        self.assertNotIn("The manifest declares", pages)
        self.assertNotIn("installs nothing", pages)
        self.assertNotIn("simulated flow", pages.lower())
        links = re.findall(r'href="https://github[.]com/matrujillo10/siv/(blob|tree)/main/([^"]+)"', pages)
        self.assertEqual((len(links), len(set(links))), (215, 151))
        self.assertIn(("blob", "examples/field/survey/history.md"), links)
        self.assertIn(("blob", "skills/discover-rules/SKILL.md"), links)
        self.assertIn(("blob", "siv/README.md"), links)
        self.assertIn("skills/discover-rules/SKILL.md", (self.dist / "index.html").read_text())
        self.assertIn("examples/field/python-complexity/README.md", (self.dist / "docs/baselines.html").read_text())
        self.assertIn(("blob", "examples/python-layers/siv/integration/inline-query.toml"), links)
        self.assertIn(("tree", "examples/python-layers/siv/integration"), links)
        for case in ("required-keyword", "deleted-module"):
            self.assertIn(("blob", f"examples/field/python-api/siv/integration/{case}.toml"), links)
        for folder in ("", "go/", "go-api/", "javascript/", "python/", "python-api/", "python-complexity/"):
            self.assertIn(("blob", f"examples/field/{folder}README.md"), links)
        home = (self.dist / "index.html").read_text()
        self.assertIn('href="examples/index.html#field"', home)
        studies = home.split('class="band field-studies"', 1)[1].split('</section>', 1)[0]
        self.assertIn("production monorepo", studies)
        self.assertIn("210 rules", studies)
        self.assertIn("public photo gallery", studies)
        self.assertNotIn("523", studies)
        self.assertIn("18 backend checks became 142 rules", studies)
        self.assertIn('href="examples/index.html#backend-setup"', studies)
        for path, rule, expression in (
            ("policy/rules/reads.siv", "release.batch_reads", "body.reaches(query, via: calls)"),
            ("policy/rules/deadlines.siv", "release.timeout", "j.timeout_s < p.limit_s"),
            ("policy/rules/albums.siv", "release.album_reference", "fk.covers(c)"),
            ("migrations/policy/rules/history.siv", "history.one_head", "count(r: Revision where is_head(r)) == 1"),
        ):
            source = f"examples/field/production/{path}"
            self.assertIn(("blob", source), links)
            self.assertIn(rule, studies)
            self.assertIn(expression, html.unescape(re.sub(r"<[^>]*>", "", studies)))
        for study, report in (("production", "measurements"), ("survey", "results")):
            self.assertIn(("blob", f"examples/field/{study}/{report}.md"), links)
            self.assertIn(f'href="examples/index.html#{study}"', (self.dist / "index.html").read_text())
            self.assertIn(f'href="../examples/index.html#{study}"', (self.dist / "docs/index.html").read_text())
        self.assertEqual(sum(kind == "tree" for kind, _ in links), 21)
        self.assertIn(("tree", "examples/governance"), links)
        self.assertIn('href="docs/cli.html#verifier-governance"', (self.dist / "index.html").read_text())
        self.assertIn("validation_exit_code", (self.dist / "docs/cli.html").read_text())
        examples = (self.dist / "examples/index.html").read_text()
        setup = examples.split('id="production">', 1)[1].split('</article>', 1)[0]
        for label in ('id="migration"', "The original inputs are private.", "existing gate", "Git index",
                      "Hosted CI skipped", "144.32 s", "135.47 s",
                      "4,669", "21</strong>extractors", "14</strong>rule packages", "210</strong>active rules",
                      "209 rules passed", "103 exceptions", "examples/field/production/workflow/run.py"):
            self.assertIn(label, setup)
        for page in ("README.md", "controls.md", "workflow/run.py"):
            self.assertIn(("blob", f"examples/field/production/{page}"), links)
        controls = re.findall(r'<summary>[^<]+ · (\d+) rules</summary>\s*<ul>(.*?)</ul>', setup, re.S)
        self.assertEqual([n for n, _ in controls], ["72", "70"])
        for count, group in controls:
            counts = re.findall(r'<b>(\d+)</b>', group)
            self.assertEqual(len(counts), 9)
            self.assertEqual(sum(map(int, counts)), int(count))
        backend = examples.split('id="backend-setup">', 1)[1].split('</article>', 1)[0]
        for phrase in ("[extractors.worker-inputs]", "bind jobs: py.Job as Release.Job",
                       "rule release.timeout on Release", "down_revision =", "migrations/run.py"):
            self.assertIn(phrase, html.unescape(re.sub(r"<[^>]*>", "", backend)))
        graph = examples.split('<figure class="pilot-times">', 1)[1].split('</figure>', 1)[0]
        self.assertEqual(graph.count("<li>"), 6)
        for label in ("175.72 s", "159.22 s", "96.28 s", "71.69 s", "31.64 s", "9.81 s"):
            self.assertIn(f"<span>{label}</span>", graph)
        trials = examples.split('id="observations"', 1)[1].split('</section>', 1)[0]
        self.assertEqual(trials.count("<details>"), 6)
        self.assertEqual(trials.count('<th scope="row">'), 51)
        self.assertEqual(trials.count('/<wbr>'), 51)
        trials = trials.replace('/<wbr>', '/')
        for lane in ("go", "python", "typescript", "rust", "rust-cycles", "java"):
            self.assertIn(("blob", f"examples/field/survey/{lane}/README.md"), links)
        labeled = re.findall(r'<th scope="row"><a href="https://github[.]com/([^"]+)/tree/([a-f0-9]{40})">'
                             r'\1 <code>([a-f0-9]{7})</code></a>', trials)
        pins = [(repo, rev) for repo, rev, short in labeled if rev.startswith(short)]
        trials = re.sub(r" <code>[a-f0-9]{7}</code>", "", trials)
        self.assertEqual((len(pins), len(set(pins))), (51, 49))
        self.assertIn('>kubernetes/kubernetes</a></th><td>32,129</td><td>13,904</td>', trials)
        self.assertEqual(trials.count('rust-lang/cargo</a></th>'), 2)
        self.assertIn('<td>15,465</td><td>0</td><td>1</td>', trials)
        self.assertIn("examples/governance/compare.py", examples)
        self.assertIn("packaged SIV 0.1.1", examples)
        field = examples.split('id="field"', 1)[1].split('</article>', 1)[0]
        self.assertLess(field.index("examples/field/README.md"), field.index("examples/field/go/README.md"))
        self.assertIn("./target/debug/siv --project examples/python-layers run",
                      re.sub(r"</?span[^>]*>", "", examples))
        self.assertIn("00b169201fac10c0a8cfafe3546e4729f9a58c81/examples/python-layers", examples)
        self.assertIn(("blob", ".github/workflows/ci.yml"), links)
        for kind, path in links:
            target = self.root / path
            self.assertTrue(target.is_dir() if kind == "tree" else target.is_file(), path)

    def test_docs_only_missing_target_preserves_dist(self):
        self.ok("--docs-only")
        old = (self.dist / "index.html").read_bytes()
        self.put("docs/tutorial.md", "[unknown](../examples/missing.py)", track=True)
        run = self.build("--docs-only")
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("unavailable repository link", run.stderr)
        self.assertEqual((self.dist / "index.html").read_bytes(), old)

    def test_transaction_tutorial_destinations(self):
        self.ok("--check")
        tutorial = (self.dist / "docs/tutorial.html").read_text()
        for anchor, heading in (
            ("defer-an-s3-upload-until-after-commit", "Defer an S3 upload until after commit"),
            ("3-defer-the-upload", "3. Defer the upload"),
            ("when-a-callback-argument-runs-before-commit", "When a callback argument runs before commit"),
            ("move-an-external-http-read-out-of-a-database-transaction", "Move an external HTTP read out of a database transaction"),
            ("try-the-three-case-shop", "Try the three-case shop"),
        ):
            self.assertIn(f'id="{anchor}">{heading}</h', tutorial)
        self.assertIn("Prove that the calls are still visible", tutorial)
        self.assertIn("Transaction tutorial", (self.dist / "docs/index.html").read_text())
        self.assertIn("Hands-on tutorial", tutorial)
        for page in ("index.html", "examples/index.html", "docs/overview.html"):
            self.assertIn("tutorial.html#try-the-three-case-shop", (self.dist / page).read_text(), page)
        examples = (self.dist / "examples/index.html").read_text()
        self.assertIn("tutorial.html#defer-an-s3-upload-until-after-commit", examples)
        self.assertIn("tutorial.html#move-an-external-http-read-out-of-a-database-transaction", examples)
        self.assertIn("two findings at <code>app/checkout.py:6</code>", examples)
        self.assertIn("one finding at <code>app/inventory.py:16</code>", examples)

    def test_transaction_search_topics_are_scoped_to_the_right_result(self):
        self.ok("--check")
        script = (self.dist / "assets/search-index.js").read_text()
        rows = json.loads(script.removeprefix("window.SIV_INDEX=").removesuffix(";"))
        page = "docs/tutorial.html"
        inventory = page + "#move-an-external-http-read-out-of-a-database-transaction"
        # Keywords belong only to their own result, never to every section
        # of the tutorial. In particular, "smt" is distinct from "smtp".
        for term, target in (("checkout", page), ("s3", page), ("smtp", page + "#try-the-three-case-shop"), ("inventory", inventory),
                             ("sync", inventory), ("simulation", "docs/overview.html#simulation")):
            with self.subTest(term=term):
                self.assertEqual([row[2] for row in rows if len(row) > 3 and term in row[3]], [target])
        self.assertFalse(any("smt" in row[3] for row in rows if len(row) > 3))
        self.assertEqual(len(rows), len({row[2] for row in rows}))

    def test_renamed_shop_heading_breaks_all_three_entry_points(self):
        path = "docs/tutorial.md"
        text = (self.root / path).read_text()
        self.put(path, text.replace("## Try the three-case shop", "## Other examples"), track=True)
        run = self.build("--check")
        self.assertNotEqual(run.returncode, 0)
        for page in ("index.html", "examples/index.html", "docs/overview.html"):
            self.assertRegex(
                run.stderr, rf"(?m)^{re.escape(page)}: missing anchor .*tutorial\.html#try-the-three-case-shop$"
            )

    def test_guide_inputs_fail_closed(self):
        path = "site/pages/guides/language.html"
        guide = self.root / path
        text = guide.read_text()
        guide.unlink()
        self.stopped("cannot read pages/guides/language.html")
        guide.symlink_to(self.outside / "local.html")
        self.stopped("symbolic link")
        guide.unlink()
        self.put(path, text.replace(":2-5|", ":2-9999|"))
        self.stopped("invalid line range")
        self.put(path, text + '<a href="repo:private/notes.md">Notes</a>')
        self.stopped("not a tracked path")

    def test_candidate_validation_precedes_replacement_even_without_check(self):
        path = "site/pages/guides/overview.html"
        text = (self.root / path).read_text()
        self.put(path, text + '<a href="missing.html">Broken</a><a href="cli.html#gone">Gone</a>')
        self.stopped("broken link missing.html")
        self.put(path, text + '<a href="cli.html#gone">Gone</a>')
        self.stopped("missing anchor cli.html#gone")
        self.put(path, text + '<p id="fixture">Duplicate</p>')
        self.stopped("duplicate id fixture")
        self.assertEqual(list((self.root / "site").glob(".dist-stage-*")), [])

    def test_bad_index_and_failed_install_preserve_previous_output(self):
        import build

        self.dist.mkdir()
        marker = self.dist / "earlier"
        marker.write_text("kept")
        original = Path.rename

        def fail_install(path, dest):
            if path.name == "output" and dest == self.dist:
                raise OSError("simulated rename failure")
            return original(path, dest)

        with patch.multiple(build, ROOT=self.root, SITE=self.root / "site", DIST=self.dist):
            site = build.Site().build()
            site.index.append(["Broken", "", "docs/cli.html#missing"])
            with self.assertRaisesRegex(build.BuildError, "invalid search target"):
                site.publish()
            self.assertEqual(marker.read_text(), "kept")
            site.index.pop()
            with patch.object(Path, "rename", fail_install):
                with self.assertRaisesRegex(OSError, "simulated rename failure"):
                    site.publish()
            self.assertEqual(marker.read_text(), "kept")
            previous = self.root / "site/.dist-previous"
            self.assertFalse(previous.exists())
            previous.mkdir()
            (previous / "saved").write_text("recoverable")
            with self.assertRaisesRegex(build.BuildError, "inspect the previous output"):
                site.publish()
            self.assertEqual((previous / "saved").read_text(), "recoverable")
            self.assertEqual(marker.read_text(), "kept")

    def test_missing_file_stops_the_build(self):
        (self.root / "docs/glossary.md").unlink()
        self.stopped("cannot read docs/glossary.md")

    def test_without_its_own_repository_nothing_is_published(self):
        shutil.rmtree(self.root / ".git")
        self.stopped("Git cannot list")
        git(self.tmp, "init", "-q")
        self.stopped("not the root")

    def test_git_environment_cannot_redirect_the_file_list(self):
        self.ok(env={"GIT_DIR": str(self.outside), "GIT_INDEX_FILE": str(self.outside / "index")})

    def test_linked_site_files_and_dist_stop_the_build(self):
        os.symlink(self.outside, self.dist)
        run = self.build()
        self.assertIn("site/dist is a symbolic link", run.stderr)
        self.assertEqual(list(self.outside.iterdir()), [])
        self.dist.unlink()
        css = self.root / "site/assets/site.css"
        shutil.move(css, self.outside / "site.css")
        os.symlink(self.outside / "site.css", css)
        self.stopped("symbolic link")

    def test_unknown_math_stops_the_build(self):
        self.put("docs/glossary.md", "# Glossary\n\n$\\frac{1}{2}$\n", track=True)
        self.stopped("unsupported math")


class MarkdownTest(unittest.TestCase):
    def test_math(self):
        md = Markdown()
        self.assertEqual(md.inline(r"$k = 4\text{–}8$"), "k = 4–8")
        self.assertEqual(md.inline(r"$k = 2..\min(5, \text{solver scope})$"), "k = 2..min(5, solver scope)")
        self.assertEqual(md.inline(r"$R_{old}$ $R_i$ $\neq 1$"), "R<sub>old</sub> R<sub>i</sub> ≠ 1")
        self.assertEqual(md.unknown_math, [])

    def test_headings_and_names(self):
        md = Markdown(shift=1)
        out = md.render("# Top\n\n### Skipped `x`\n\n```bash\nls\n```\n\n```bash\nls\n```\n\n| a |b|\n|---|---|\n| 1 |2|\n")
        self.assertIn('<h2 id="top">Top</h2>', out)
        self.assertIn('<h3 id="skipped-x">Skipped <code>x</code></h3><a class="hash"', out)
        for name in ("Code: Skipped x", "Code 2: Skipped x", "Table: Skipped x"):
            self.assertIn(f'role="group" aria-label="{name}"', out)


if __name__ == "__main__":
    unittest.main()
