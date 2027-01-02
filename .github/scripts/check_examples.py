"""Exercise the Markdown itself in disposable projects with the candidate CLI."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import textwrap

ROOT = Path(__file__).resolve().parents[2]


def blocks(path, language):
    source = (ROOT / path).read_text()
    pattern = rf"^([ ]*)```{language}\n(.*?)^\1```[ ]*$"
    return [textwrap.dedent(body) for _, body in re.findall(pattern, source, re.M | re.S)]


def run(root, *argv, code=0, stdin=None):
    p = subprocess.run(argv, cwd=root, input=stdin, text=True, capture_output=True, timeout=120)
    if p.returncode != code:
        raise RuntimeError(f"{root.name}: {argv} expected {code}, got {p.returncode}\n"
                           f"{p.stdout[-2500:]}\n{p.stderr[-2500:]}")
    return p.stdout


def shell(root, block):
    return run(root, "bash", "-euo", "pipefail", "-c", block)


def verify(output, *tokens):
    for token in tokens:
        if token not in output:
            raise ValueError(f"Missing {token!r} in {output[:1600]}")


def copy(name, dest):
    shutil.copytree(ROOT / name, dest, ignore=shutil.ignore_patterns(".siv", "__pycache__"))


def tutorial(root, binary):
    path = "docs/tutorial.md"
    copy("examples", root / "examples")
    copy("stdlib", root / "stdlib")
    (root / "target").mkdir()
    (root / "target/debug").symlink_to(binary.parent, target_is_directory=True)
    clone, build, *steps = blocks(path, "bash")
    # The workflow already checked out and built the requested revision.
    verify(clone, "git clone --depth 1 https://github.com/matrujillo10/siv.git\ncd siv")
    verify(build, "cargo build --locked -p siv-cli --target-dir target\n./target/debug/siv --version")
    sql = "cargo build --locked -p siv-cli -p siv-extract-sql --target-dir target\n"
    verify(steps[-1], sql)
    steps[-1] = steps[-1].removeprefix(sql)
    # These commands demonstrate intentional violations. Check each exit, even
    # when preceded by a successful command in the same block.
    failing = {
        './target/debug/siv --project "$project" run',
        './target/debug/siv --project examples/no-io-in-tx/quickstart run',
        './target/debug/siv --project examples/no-io-in-tx/shipping run',
        './target/debug/siv --project "$stock" run',
        './target/debug/siv --project "$shop" run',
    }
    script = ['expect_violation() { local rc=0; "$@" || rc=$?; test "$rc" = 1; }']
    for line in "\n".join(steps).splitlines():
        if line in failing:
            failing.remove(line)
            line = 'expect_violation ' + line
        script.append(line)
    if failing:
        raise ValueError(f"Missing expected violations: {failing}")
    if len(steps) != 16:
        raise ValueError("Review new tutorial steps and their expected outcomes")
    output = shell(root, "\n".join(script))
    failed, fixed, empty, solver, _diagram = blocks(path, "text")
    verify(output, failed.rstrip().removesuffix(" ..."), fixed.rstrip(), empty.rstrip(),
           solver.rstrip(), "[TEST PASS] ruleset='no-io-in-tx' rule='reliability.no_io_in_tx'",
           "entities=5 relations=4", "entities=6 relations=5",
           "app/checkout.py:8:", "Eager argument: FAIL · 2 transaction/I/O pairs · 2 findings",
           "Deferred purchase: PASS · 2 transaction/I/O pairs · 0 findings",
           "Control including deferred paths: FAIL · 2 transaction/I/O pairs · 2 findings",
           "Policy restored: PASS · 2 transaction/I/O pairs · 0 findings",
           "Original restored: FAIL · 2 transaction/I/O pairs · 2 findings",
           "app/inventory.py:16:", "entities=5 relations=5", "total=4 pass=4")
    if output.count("entities=5 relations=4") != 2:
        raise ValueError("Unexpected quickstart or repaired inventory graph")
    if output.count("(violating entity:") != 2 + 2 + 2 + 1 + 7:
        raise ValueError("Unexpected number of transaction findings")
    print("Tutorial passed")


def report(root, *flags, code=0):
    return json.loads(run(root, "siv", "--format", "json", "run", *flags, code=code))


def controllers(root):
    skill = "skills/discover-rules"
    example = skill + "/references/controller-imports.md"
    verify((ROOT / skill / "SKILL.md").read_text(), "(references/controller-imports.md)")
    for part in ["app", "extractor"]:
        copy("examples/python-layers/" + part, root / part)
    copy("skills/create-rule/assets/controller-imports", root / "policy")
    verify((ROOT / "skills/apply-rule/SKILL.md").read_text(), "`siv reference --format json`")
    inventory = json.loads(run(root, "siv", "reference", "--format", "json"))
    test, = (c for c in inventory["commands"] if c["path"] == "siv test")
    if not any(arg["long"] == "--integration" for arg in test["arguments"]):
        raise ValueError("Installed SIV lacks the integration test option")
    doctor = json.loads(run(root, "siv", "doctor", "--format", "json"))
    if "stdlib_recommendations" not in doctor:
        raise ValueError("Missing extractor recommendations from doctor")
    run(root, "siv", "init")
    certify, consumer = blocks(example, "bash")
    create, = blocks("skills/create-rule/SKILL.md", "bash")
    for commands in [certify, create]:
        verify(shell(root, commands), "TEST PASS", "rule='arch.controller_imports'", "L2 CERTIFIED")
    deps, runtime, fixture = blocks(example, "toml")
    binder, ruleset, empty = blocks(example, "text")
    config = root / "siv"
    (config / "deps.toml").write_text(deps)
    with (config / "runtime.toml").open("a") as out:
        out.write("\n" + runtime)
    (config / "ruleset.siv").write_text(ruleset)
    binding = config / "binder.siv"
    binding.write_text(binder)
    apply, = blocks("skills/apply-rule/SKILL.md", "bash")
    for commands in [consumer, apply]:
        verify(shell(root, commands), "[PASS] arch.controller_imports", "2 entities)",
               "entities=14", "py.Dependency: 10")
    for module in ["sites", "users"]:
        controller = root / "app" / module / "controller.py"
        original = controller.read_text()
        controller.write_text(original + "\nfrom app.sites.db.queries import find_site\n")
        verdict, = report(root, code=1)["verdicts"]
        verify(json.dumps(verdict["findings"]), str(controller.relative_to(root)))
        controller.write_text(original)
    put(config / "integration/controller.toml", fixture)
    verify(run(root, "siv", "test", "--integration"), "INTEGRATION PASS")
    binding.write_text(binder.replace("bind imports: py.Dependency as Layers.Dependency", empty.strip()))
    verify(run(root, "siv", "test", "--integration", code=1), "expected FAIL, observed PASS")
    verdict, = report(root)["verdicts"]
    if verdict["entities_evaluated"] != 0:
        raise ValueError("The empty binding should select zero subjects")
    binding.write_text(binder)
    report(root)
    print("Discovery, rule authoring and application passed")


def put(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def sdk(root, scip):
    root.mkdir(parents=True)
    for name in ("siv_extractor.py", "siv_scip.py"):
        shutil.copy(ROOT / "sdk/python" / name, root)
    guide = "sdk/python/README.md"
    script, = blocks(guide, "python")
    put(root / "inventory.py", script)
    per_target, per_file = blocks(guide, "json")
    for payload, names in [(per_target, ["001_init.sql", "002_add.sql"]), (per_file, ["001_init.sql"])]:
        output = run(root, "python3", "inventory.py", stdin=payload)
        expected = [{"kind": "header", "schema_version": 1}]
        for name in names:
            path = f"db/migrations/{name}"
            expected.append(dict(kind="entity", id=f"file:{path}", type="demo.File",
                                 attrs={"path": path}, source_file=path, line=1))
        if list(map(json.loads, output.splitlines())) != expected:
            raise ValueError(f"Unexpected SDK inventory: {output}")

    unsupported = dict(json.loads(per_file), options={"typo": True})
    if run(root, "python3", "inventory.py", stdin=json.dumps(unsupported), code=1):
        raise ValueError("An invalid option must fail without emitting facts")

    # Only the index named by the host belongs to this target.
    put(root / ".siv/index.scip", "stale")
    fixture = ROOT / "stdlib/scip/l2/fixtures/small/input"
    for name in ("selected.scip", "other.scip"):
        shutil.copy(fixture / "index.scip", root / name)
    shutil.copy(fixture / "main.py", root)
    put(root / "lookup.py", scip + """
from siv_extractor import read_payload
try:
    index = load_index(read_payload().targets[0])
except ValueError as error:
    print(error)
    raise SystemExit(1)
print(index.symbol_in_span("main.py", 1, 26, 39))
""")
    for count in (0, 1, 2):
        names = sorted(["main.py"] + ["selected.scip", "other.scip"][:count])
        payload = json.dumps(dict(project_root=str(root), cache_scope="per_target", options={},
                                  targets=[dict(scope_key="src", path=str(root),
                                                files=[str(root / name) for name in names])]))
        if count == 1:
            verify(run(root, "python3", "lookup.py", stdin=payload), "EmailNotifier#")
        else:
            verify(run(root, "python3", "lookup.py", stdin=payload, code=1),
                   f"src: expected one .scip file, got {count}")
    print("SDK inventory and target-scoped SCIP lookup passed")


def sample(root):
    skill = "skills/create-extractor/SKILL.md"
    schema, = blocks(skill, "siv")
    manifest, _template = blocks(skill, "toml")
    python, scip = blocks(skill, "python")
    sdk(root / "sdk", scip)
    package = root / "siv/extractors/sample"
    put(package / "schema.siv", schema)
    put(package / "siv.extractor.toml", manifest)
    put(package / "src/extract.py", python)
    shutil.copy(ROOT / "sdk/python/siv_extractor.py", package / "src")
    put(root / "siv/runtime.toml", "[extractors.sample]\ntargets=['src']\n")
    put(root / "siv/deps.toml", "[rulesets]\njobs={path='../pkg'}\n")
    put(root / "pkg/siv.ruleset.toml", """[package]
name='jobs'
version='1.0.0'
[ruleset]
metamodel='model.siv'
rules=['limit.siv']
""")
    put(root / "siv/ruleset.siv", "ruleset project { use jobs.limit }")
    put(root / "pkg/model.siv", """metamodel M {
  entity File { path: String }
  entity Job { name: String }
  relation File.defines(Job)
}""")
    put(root / "siv/binder.siv", """binder jobs {
  bind py.Module as M.File
  bind py.Function as M.Job
  bind relation py.Module.defines as M.File.defines
}""")
    put(root / "pkg/limit.siv", """rule jobs.limit on M {
  summary "No legacy definitions"
  docs "limit.md"
  invariant { for f: File, j: Job forbid f.defines(j) and j.name == "legacy" }
}""")
    return package


def extractor(root):
    package = sample(root)
    certify, consumer = blocks("skills/create-extractor/SKILL.md", "bash")
    header = '{"kind":"header","schema_version":1}\n'
    for size, files in [("small", ["a"]), ("medium", []), ("large", ["a", "b"])]:
        fixture = package / "l2/fixtures" / size
        facts = [header]
        put(fixture / "input/readme.txt", "ignored")
        for name in files:
            path = name + ".py"
            put(fixture / "input" / path, "async def work(): pass\n")
            module, fn = f"py:module:{path}", f"py:function:{path}:work:1"
            for row in [
                dict(kind="entity", type="py.Module", id=module, attrs={"path": path}),
                dict(kind="entity", type="py.Function", id=fn, attrs={"name": "work"}),
                {"kind": "relation", "name": "py.Module.defines", "from": module, "to": fn},
            ]:
                facts.append(json.dumps(dict(row, source_file=path, line=1)) + "\n")
        put(fixture / "expected.facts.jsonl", "".join(facts))
    verify(shell(root, certify), "TEST PASS", "L2 CERTIFIED")
    options = package / "l2/fixtures/small/options.json"
    put(options, '{"typo_option":true}')
    for action in ("test", "certify"):
        diagnostic = run(root, "siv", "--format", "json", action, str(package), code=3)
        verify(diagnostic, "a.py:1", "This extractor takes no options")
    options.unlink()
    src = root / "src/service.py"
    put(src, "def work():\n    def legacy(): pass\n    return legacy\n")
    verify(shell(root, consumer), "[PASS] jobs.limit", "entities=2 relations=1")
    def validate_reuse(result, hit, profile=None):
        verdict, = result["verdicts"]
        backend, = verdict["backends"]
        if result.pop("projection_skipped") != hit or backend.pop("cache_hit") != hit:
            raise ValueError(f"Expected projection and rule reuse = {hit}")
        if profile is not None:
            rule, = profile["rules"]
            if profile["projection_skipped"] != hit or rule["cache_hit"] != hit:
                raise ValueError(f"Inconsistent profile for reuse = {hit}")

    expected = report(root)
    validate_reuse(expected, True)
    expected["l1"].pop("cache_hit")
    for flags, hits in [
        ([], 1),
        (["--no-cache"], 0),
        ([], 1),
        (["--invalidate-cache"], 0),
        ([], 1),
        (["--invalidate-cache", "--no-cache"], 0),
        ([], 0),
    ]:
        result = report(root, "--profile", *flags)
        profile = result.pop("profile")
        stats, = profile["extractors"]
        if result["l1"].pop("cache_hit") != profile["l1_cache_hit"]:
            raise ValueError(f"Inconsistent L1 provenance with {flags}")
        if (stats["cache_hits"], stats["scopes_extracted"]) != (hits, 1 - hits):
            raise ValueError(f"Unexpected scope reuse with {flags}: {stats}")
        validate_reuse(result, bool(hits), profile)
        if result != expected:
            raise ValueError(f"Changed verification with {flags}")
    put(src, "async def legacy(): pass\n")
    verdict, = report(root, code=1)["verdicts"]
    if len(verdict["findings"]) != 1:
        raise ValueError("Expected one top-level violation")
    put(src, "def broken(:\n")
    if report(root, code=3)["phase"] != "extraction":
        raise ValueError("Expected extraction failure")
    print("Extractor authoring, certification and cache options passed")


def landing_reports(root, binary):
    """Compare complete CLI output from fresh projects, including all blind spots."""
    recordings = json.loads((ROOT / "site/recordings.json").read_text(encoding="utf-8"))
    alias, = blocks("siv/README.md", "toml")
    shipping = Path("examples/no-io-in-tx/shipping")
    for side, code in (("before", 1), ("after", 0)):
        # Each report was recorded without a warm cache. The sample Cargo
        # manifests in examples and siv also contribute to the matched file count.
        checkout = root / side
        for name in ("crates", "siv", "stdlib", "examples"):
            copy(name, checkout / name)
        shutil.copyfile(ROOT / "Cargo.toml", checkout / "Cargo.toml")
        if side == "before":
            manifest = checkout / "crates/siv-ir/Cargo.toml"
            manifest.write_text(manifest.read_text() + "\n" + alias)
        else:
            project = checkout / shipping
            shutil.copyfile(project / "fixed/checkout.py", project / "app/checkout.py")

        for case, args in (("siv", ()), ("shipping", ("--project", shipping))):
            result = subprocess.run([binary, *args, "run"], cwd=checkout,
                                    stdout=subprocess.PIPE, timeout=120)
            if result.returncode != code or result.stdout != recordings[case][side].encode():
                raise ValueError(f"CLI output or exit code changed for {case}/{side}. "
                                 "Compare site/recordings.json with the commands in site/README.md.")
    print("All four local landing reports match the CLI")


def survey(root):
    # The tutorial has already copied the examples. Use only the two local
    # blocks that exercise the CLI directly, leaving network replays opt-in.
    _, start, stage, *_ = blocks("examples/field/survey/README.md", "bash")
    setup, staged = stage.rstrip().rsplit("\n", 1)
    verify(staged, 'siv --project "$work" run --staged')
    result = shell(root, "\n".join((
        start, setup, "rc=0", staged + " || rc=$?", 'test "$rc" = 1',
        'git -C "$work" add source/test_cart.py', staged,
    )))
    verify(result, "tests.unique_names", "source/test_cart.py:8")
    print("The staged duplicate test failed until the repair was staged")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if binary.name != "siv":
        parser.error("Provide a binary named siv with siv-extract-sql alongside it")
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        os.environ.update(PATH=str(binary.parent) + os.pathsep + os.environ["PATH"],
                          TMPDIR=d, PYTHONDONTWRITEBYTECODE="1")
        tutorial(root, binary)
        survey(root)
        controllers(root / "imports")
        extractor(root / "functions")
        landing_reports(root / "reports", binary)


if __name__ == "__main__":
    main()
