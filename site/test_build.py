"""Tests for the site builder. Standard library and Git only: python3 site/test_build.py

Each build runs in a throwaway repository, made from this repository's committed files plus
synthetic ones. Nothing is written to this working tree and no local file is planted in it.
"""
import json
import os
import re
import shutil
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
        self.put("private/plan.md", f"# {MARK}-place\n", track=True)
        self.put("site/assets/stray_synthetic.txt", f"{MARK}-asset\n", track=True)
        (self.outside / "target.py").write_text(f"# {MARK}-outside\n")
        os.symlink(self.outside / "target.py", self.root / FOLDER / "tracked_link.py")
        git(self.root, "add", f"{FOLDER}/tracked_link.py")
        os.symlink(self.outside, self.root / FOLDER / "untracked_link")
        self.ok("--check")
        self.assertTrue(self.published(f"{MARK}-tracked"))
        for hidden in ("untracked", "ignored", "hidden", "type", "place", "asset", "outside"):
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
        self.assertIn("Transaction tutorial · S3, inventory and shop", home)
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
        full = (docs / "language-reference.html").read_text()
        grammar = "3-formal-grammar-ebnf"
        self.assertIn("Formal Grammar (EBNF)", full)
        self.assertNotIn("Formal Grammar (EBNF)", short)
        self.assertIn(f'href="language-reference.html#{grammar}"', short)
        self.assertIn(f"docs/language-reference.html#{grammar}", targets)
        self.assertIn("docs/overview.html#fixture", targets)
        self.assertIn("docs/overview.html#simulation", targets)
        self.assertIn("docs/overview.html#shop", targets)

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

    def test_docs_only_links_and_scope(self):
        self.ok("--docs-only", "--check")
        self.assertFalse((self.dist / "source").exists())
        files = [p for p in self.dist.rglob("*") if p.is_file()]
        self.assertEqual(len(files), 54)
        self.assertEqual(len(list(self.dist.rglob("*.html"))), 48)
        self.assertTrue((self.dist / "assets/repo/docs/assets/inventory-sync.png").is_file())
        pages = "\n".join(p.read_text() for p in files if p.suffix == ".html")
        self.assertNotIn("The manifest declares", pages)
        self.assertNotIn("installs nothing", pages)
        self.assertNotIn("simulated flow", pages.lower())
        links = re.findall(r'href="https://github[.]com/matrujillo10/siv/(blob|tree)/main/([^"]+)"', pages)
        self.assertEqual((len(links), len(set(links))), (108, 78))
        self.assertEqual(sum(kind == "tree" for kind, _ in links), 17)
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
            ("move-an-external-http-read-out-of-a-database-transaction", "Move an external HTTP read out of a database transaction"),
            ("try-the-three-case-shop", "Try the three-case shop"),
        ):
            self.assertIn(f'id="{anchor}">{heading}</h', tutorial)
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
        self.put(path, text.replace(":5-9|", ":5-9999|"))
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
