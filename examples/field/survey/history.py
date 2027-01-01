"""Check a real upstream change and its parent with one unmodified SIV policy."""
import argparse
import json
import shutil
import tempfile

import run


PAIRS = json.loads((run.ROOT / "history.json").read_text(encoding="utf-8"))


def compare(project, module, case, siv):
    source = project / "source"
    results = []
    for side in ("parent", "change"):
        expected = case[side]
        if source.exists():
            shutil.rmtree(source)

        def include(path):
            if "path" in case:
                return path == case["path"]
            return module.include(case, path)

        # Replace the entire selection, so renames and deletions survive the replay.
        run.fetch(case["repo"], expected, include, source, None)
        observed = run.inputs(source, run.inventory(source))
        if any(expected[k] != value for k, value in observed.items()):
            raise ValueError(f"{side}: selected inputs differ from the recorded snapshot")
        hits = expected["findings"]
        checks = []
        full = run.full_scopes(project, expected["files"])
        # The second snapshot may reuse unchanged inputs from the first one.
        initial = full if side == "parent" else None
        for flags, required in (((), initial), ((), 0), (("--no-cache",), full)):
            report = siv("run", "--profile", *flags, code=1 if hits else 0)
            scopes = run.check_verdict(report, side, module.RULE,
                                       expected["files"], expected["subjects"], hits)
            if required is not None and scopes != required:
                raise AssertionError(f"{side}: extracted {scopes} scopes, expected {required}")
            checks.append(run.outcome(report))
        if not checks[0] == checks[1] == checks[2]:
            raise AssertionError(f"{side}: cached and fresh findings differ")
        results.append((checks[0][0], checks[0][1], len(checks[0][2])))
    return results


def replay(case):
    module = run.load(case["lane"])
    with tempfile.TemporaryDirectory() as temp:
        project, env = run.prepare(temp, case["lane"], module, case)
        siv = run.certify(project, module, env)
        return compare(project, module, case, siv)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("name", nargs="?", choices=PAIRS)
    choice.add_argument("--all", action="store_true", help="download all revision pairs")
    args = parser.parse_args()
    for name in PAIRS if args.all else [args.name]:
        case = PAIRS[name]
        print(f"{case['repo']} · {run.load(case['lane']).RULE}", flush=True)
        for side, (status, count, found) in zip(("parent", "change"), replay(case), strict=True):
            print(f"  {side} {case[side]['rev'][:12]} · {status} · "
                  f"subjects {count} · findings {found}")
            for key, line in case[side]["findings"]:
                print(f"    {key}, line {line}")


if __name__ == "__main__":
    main()
