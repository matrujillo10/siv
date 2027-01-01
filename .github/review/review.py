#!/usr/bin/env python3
"""Deterministic parts of the Claude pull request review. Models only return JSON; this script posts it."""
import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONTEXT = Path("review-context")
LEVELS = ["low", "medium", "high"]
LOW_RISK_LENSES = ["logic", "contracts"]
ALL_LENSES = ["logic", "contracts", "soundness", "security"]
MARKER = "<!-- claude-review -->"
# Around each verified finding, so that later runs can tell it from the rest of what was posted.
FINDING_START, FINDING_END = "<!-- claude-review-finding -->", "<!-- /claude-review-finding -->"
FINDING_BLOCK = re.compile(rf"(?:`[^`\n]+`\n\n)?{FINDING_START}.*?{FINDING_END}", re.DOTALL)
MAX_BODY = 60_000  # GitHub rejects bodies over 65536 characters

DOC_PATH = re.compile(r"(^docs/|\.(md|svg|png|gif|webp)$)")
HIGH_PATH = re.compile(
    r"^(crates/siv-(solver|l2|lang|ir|runner|store|process|governance|governance-eval)/src/"
    r"|\.github/)"
)


def obj(**properties):
    return {"type": "object", "properties": properties, "required": list(properties), "additionalProperties": False}


def array(items, limit):
    return {"type": "array", "items": items, "maxItems": limit}


def enum(*values):
    return {"type": "string", "enum": list(values)}


TEXT = {"type": "string"}
FINDINGS = array(
    obj(title=TEXT, file=TEXT, line={"type": "integer"}, severity=enum("important", "nit"),
        scenario=TEXT, explanation=TEXT), 8)
BUGS = obj(findings=FINDINGS)

# name -> (model, effort, prompt files, output schema)
AGENTS = {
    "risk": ("haiku", "low", ["risk"], obj(level=enum(*LEVELS), reasons=array(TEXT, 3))),
    **{lens: ("sonnet", "medium", [lens, "finding-rules"], BUGS) for lens in ALL_LENSES},
    "architecture": ("opus", "high", ["architecture", "finding-rules"], obj(assessment=TEXT, findings=FINDINGS)),
    "product": ("opus", "medium", ["product"], obj(
        verdict=enum("justified", "unclear", "not_justified"), problem=TEXT,
        evidence=array(TEXT, 5), scope=TEXT, questions=array(TEXT, 3))),
    "verify": ("opus", "high", ["verify"], obj(verdicts=array(
        obj(id=TEXT, verdict=enum("confirmed", "rejected", "duplicate", "already_posted"),
            severity=enum("important", "nit", "pre_existing"), reason=TEXT), 64))),
}


def run(*command, stdin=None):
    return subprocess.run(command, input=stdin, check=True, capture_output=True, text=True).stdout


def api(path):
    return json.loads(run("gh", "api", path))


def api_list(path):
    """Every item of a list endpoint, across all pages."""
    return [item for page in json.loads(run("gh", "api", "--paginate", "--slurp", path)) for item in page]


def output(**values):
    """Write step outputs. The random delimiter keeps a value from defining other outputs."""
    with open(os.environ.get("GITHUB_OUTPUT", "/dev/stdout"), "a") as handle:
        for name, value in values.items():
            end = "end_" + os.urandom(16).hex()
            handle.write(f"{name}<<{end}\n{value}\n{end}\n")


def load(path):
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return None


# --- resolve and context -------------------------------------------------------------------------

def resolve(repo, number):
    pr = api(f"repos/{repo}/pulls/{int(number)}")
    head = pr["head"]["repo"]
    if not head or head["full_name"] != repo:
        sys.exit("Pull requests from forks are not reviewed.")
    output(number=pr["number"], head_sha=pr["head"]["sha"], base_sha=pr["base"]["sha"])


def linked_issues(repo, number, text):
    """Same-repository issues mentioned in the text, without pull requests."""
    found = []
    for issue in dict.fromkeys(int(n) for n in re.findall(r"(?<![\w/])#(\d{1,7})\b", text)):
        if issue == number or len(found) == 5:
            continue
        try:
            data = api(f"repos/{repo}/issues/{issue}")
        except subprocess.CalledProcessError:
            continue
        if "pull_request" not in data:
            found.append(data)
    return found


def previous_findings(repo, number):
    """The verified findings that earlier runs of this review posted, newest first."""
    def ours(path):
        return [item for item in api_list(f"repos/{repo}/pulls/{number}/{path}")
                if item["user"] and item["user"]["login"] == "github-actions[bot]"]
    found = [f"## {c['path']}:{c['line'] or c['original_line']}\n\n{c['body']}"
             for c in ours("comments?per_page=100&sort=created&direction=desc") if FINDING_START in c["body"]]
    for posted in reversed(ours("reviews?per_page=100")):
        found += [f"## In a review body\n\n{block}" for block in FINDING_BLOCK.findall(posted["body"])]
    return "\n\n".join(found)


def changed_files(git, base, head):
    """Yield (status, old path, new path)."""
    fields = run(*git, "diff", "-M", "--name-status", "-z", base, head).split("\0")
    while len(fields) > 1:
        status = fields.pop(0)[0]
        old = fields.pop(0)
        yield status, old, fields.pop(0) if status in "RC" else old


def commentable_lines(patch):
    """New-side line numbers that GitHub accepts for an inline comment."""
    lines, current = [], None
    for text in patch.split("\n"):
        hunk = re.match(r"@@ -\d+(?:,\d+)? \+(\d+)", text)
        if hunk:
            current = int(hunk.group(1))
        elif current is not None and text[:1] in ("+", " "):
            lines.append(current)
            current += 1
    return lines


def risk_floor(paths):
    if any(HIGH_PATH.search(path) for path in paths):
        return "high"
    return "low" if all(DOC_PATH.search(path) for path in paths) else "medium"


def context(repo, number, base, head, tree):
    git = ["git", "-C", tree, "-c", "core.quotePath=false"]
    base = run(*git, "merge-base", base, head).strip()
    pr = api(f"repos/{repo}/pulls/{number}")
    commits = run(*git, "log", "--format=- %s%n%w(0,2,2)%b", f"{base}..{head}")
    body = pr["body"] or "(no description)"
    parts = [f"# {pr['title']}", f"Author: {pr['user']['login']}", "## Description", body, "## Commits", commits]
    for issue in linked_issues(repo, number, f"{pr['title']}\n{body}\n{commits}"):
        parts += [f"## Issue #{issue['number']} ({issue['state']}): {issue['title']}", issue["body"] or "(empty)"]
    CONTEXT.mkdir(exist_ok=True)
    (CONTEXT / "pr.md").write_text("\n\n".join(parts) + "\n")

    (CONTEXT / "previous.md").write_text(previous_findings(repo, number) or "No earlier review.\n")

    rows, lines = ["status\tadded\tdeleted\tpath"], {}
    for status, old, new in changed_files(git, base, head):
        patch = run(*git, "diff", "-M", "--no-ext-diff", "--no-textconv", base, head, "--", *{old, new})
        added = sum(1 for text in patch.split("\n") if text.startswith("+") and not text.startswith("+++ "))
        deleted = sum(1 for text in patch.split("\n") if text.startswith("-") and not text.startswith("--- "))
        rows.append(f"{status}\t{added}\t{deleted}\t{new}")
        lines[new] = commentable_lines(patch)
        target = CONTEXT / "diff" / f"{new}.patch"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(patch)
    (CONTEXT / "files.tsv").write_text("\n".join(rows) + "\n")
    (CONTEXT / "meta.json").write_text(json.dumps(
        {"number": number, "head_sha": head, "floor": risk_floor(list(lines)), "lines": lines}))


# --- agents --------------------------------------------------------------------------------------

def agent(name):
    model, effort, prompts, schema = AGENTS[name]
    text = "\n".join((HERE / "prompts" / f"{part}.md").read_text() for part in ["common", *prompts])
    # Only reading and searching, only inside the workspace. The default permission mode refuses everything else;
    # the action would otherwise choose auto mode, where the tool list is not a limit.
    arguments = (f"--model {model} --effort {effort} --tools Read,Grep,Glob --permission-mode default "
                 f"--strict-mcp-config --disallowedTools 'Read(./.git/**)' --json-schema '{json.dumps(schema)}'")
    output(prompt=text, args=arguments)


def plan(results):
    """Combine the classifier with the path floor. Without a classification, assume the worst."""
    risk = load(Path(results) / "risk.json")
    floor = load(CONTEXT / "meta.json")["floor"]
    if risk:
        level = max(risk["level"], floor, key=LEVELS.index)
        reasons = risk["reasons"]
        if level != risk["level"]:
            reasons = [*reasons, f"Raised from {risk['level']} because of the paths it changes."]
    else:
        level, reasons = "high", ["The risk classifier failed, so every reviewer ran."]
    lenses = LOW_RISK_LENSES if level == "low" else ALL_LENSES
    decided = {"level": level, "reasons": reasons, "lenses": lenses, "architecture": level != "low"}
    (Path(results) / "plan.json").write_text(json.dumps(decided))
    output(lenses=json.dumps(lenses), architecture=json.dumps(decided["architecture"]))


def candidates(results):
    decided = load(Path(results) / "plan.json")
    found = []
    for name in [*decided["lenses"], "architecture"]:
        for index, finding in enumerate((load(Path(results) / f"{name}.json") or {}).get("findings", []), 1):
            path = finding["file"].removeprefix("./").removeprefix("pr/")
            found.append({"id": f"{name}-{index}", "reviewer": name, **finding, "file": path})
    return found


def collect(results):
    found = candidates(results)
    (CONTEXT / "candidates.json").write_text(json.dumps(found, indent=2))
    output(count=len(found))


# --- publish -------------------------------------------------------------------------------------

def clean(text):
    """Model text may echo untrusted input: outside code, allow no mentions, images or HTML."""
    parts = re.split(r"(```.*?```|`[^`]*`)", text, flags=re.DOTALL)
    for index in range(0, len(parts), 2):
        part = parts[index].replace("![", "[").replace("<", "&lt;")
        parts[index] = re.sub(r"@(?=\w)", "@\u200b", part)
    return "".join(parts)


ICONS = {"important": "🔴 Important", "nit": "🟡 Nit", "pre_existing": "🟣 Pre-existing"}


def finding_text(finding):
    text = f"{FINDING_START}\n**{ICONS[finding['severity']]} · {clean(finding['title'])}**\n\n{clean(finding['explanation'])}\n\n" \
           f"**When it happens:** {clean(finding['scenario'])}"
    if finding.get("reason"):
        text += f"\n\n**Verified:** {clean(finding['reason'])}"
    return text + f"\n\n<sub>{finding['reviewer']} reviewer</sub>\n{FINDING_END}"


def build_review(results, meta):
    """Return (review payload, names of reviewers that did not finish)."""
    results = Path(results)
    decided = load(results / "plan.json")
    if not decided:
        return None, ["risk"]
    found = candidates(results)
    expected = [*decided["lenses"], "product"] + ["architecture"] * decided["architecture"] + ["verify"] * bool(found)
    missing = [name for name in expected if load(results / f"{name}.json") is None]

    verdicts = {v["id"]: v for v in (load(results / "verify.json") or {"verdicts": []})["verdicts"]}
    confirmed, unverified, posted = [], [], []
    for finding in found:
        verdict = verdicts.get(finding["id"])
        if verdict is None:
            unverified.append(finding)
        elif verdict["verdict"] == "confirmed":
            confirmed.append({**finding, "severity": verdict["severity"], "reason": verdict["reason"]})
        elif verdict["verdict"] == "already_posted":
            posted.append(finding)
    confirmed.sort(key=lambda f: list(ICONS).index(f["severity"]))

    comments, loose = [], []
    for finding in confirmed:
        if finding["line"] in meta["lines"].get(finding["file"], []):
            comments.append({"path": finding["file"], "line": finding["line"], "side": "RIGHT",
                             "body": finding_text(finding)})
        else:
            loose.append(finding)

    counts = ", ".join(f"{sum(f['severity'] == s for f in confirmed)} {s.replace('_', '-')}" for s in ICONS)
    body = [MARKER, "## Claude review"]
    if missing:
        body.append(f"> ⚠️ **Incomplete review.** These reviewers did not finish: {', '.join(missing)}.")
    body.append(f"**Risk: {decided['level']}**\n" + "\n".join(f"- {clean(r)}" for r in decided["reasons"]))

    product = load(results / "product.json")
    if product:
        label = {"justified": "✅ Justified", "unclear": "❔ Unclear", "not_justified": "⛔ Not justified"}
        text = [f"### Product: {label[product['verdict']]}", clean(product["problem"]),
                f"**Scope:** {clean(product['scope'])}"]
        if product["evidence"]:
            text.append("**Evidence**\n" + "\n".join(f"- {clean(e)}" for e in product["evidence"]))
        if product["questions"]:
            text.append("**Questions for the author**\n" + "\n".join(f"- {clean(q)}" for q in product["questions"]))
        body += text
    architecture = load(results / "architecture.json")
    if architecture:
        body += ["### Architecture", clean(architecture["assessment"])]
    elif not decided["architecture"]:
        body += ["### Architecture", "Skipped because the change is low risk."]

    body += ["### Findings", f"{counts}. {len(found)} reported by the reviewers before verification."]
    if posted:
        body.append("**Already posted by an earlier review and still open**\n" + "\n".join(
            f"- `{f['file']}:{f['line']}` {clean(f['title'])}" for f in posted))
    for finding in loose:
        body.append(f"`{finding['file']}:{finding['line']}`\n\n{finding_text(finding)}")
    if unverified:
        body.append("**Not verified, treat with caution**\n" + "\n".join(
            f"- `{f['file']}:{f['line']}` {clean(f['title'])}" for f in unverified))
    body.append("<sub>Automated review. It read the code but did not build or run it, and it does not approve or "
                "block the pull request.</sub>")
    return {"commit_id": meta["head_sha"], "event": "COMMENT", "body": shorten("\n\n".join(body)),
            "comments": comments}, missing


def shorten(text):
    return text if len(text) <= MAX_BODY else text[:MAX_BODY] + "\n\n(Cut because of its length.)"


def inline_fallback(review):
    """Move inline comments into the body, for when GitHub rejects a position."""
    extra = [f"`{c['path']}:{c['line']}`\n\n{c['body']}" for c in review["comments"]]
    return {**review, "comments": [], "body": shorten("\n\n".join([review["body"], *extra]))}


def publish(repo, results, dry_run):
    meta = load(CONTEXT / "meta.json")
    review, missing = build_review(results, meta)
    if review and dry_run:
        print(json.dumps(review, indent=2, ensure_ascii=False))
    elif review:
        post = ["gh", "api", f"repos/{repo}/pulls/{meta['number']}/reviews", "--input", "-"]
        try:
            run(*post, stdin=json.dumps(review))
        except subprocess.CalledProcessError as error:
            if not review["comments"] or "HTTP 422" not in error.stderr:
                sys.exit(f"Could not post the review: {error.stderr}")
            run(*post, stdin=json.dumps(inline_fallback(review)))
    if missing:
        sys.exit("Incomplete review. Did not finish: " + ", ".join(missing))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("resolve", "context", "agent", "plan", "collect", "publish"):
        commands.add_parser(name)
    for name in ("resolve", "context", "publish"):
        commands.choices[name].add_argument("--repo", required=True)
    for name in ("resolve", "context"):
        commands.choices[name].add_argument("--pr", type=int, required=True)
    for name in ("base", "head", "tree"):
        commands.choices["context"].add_argument(f"--{name}", required=True)
    commands.choices["agent"].add_argument("name", choices=AGENTS)
    for name in ("plan", "collect", "publish"):
        commands.choices[name].add_argument("--results", default="results")
    commands.choices["publish"].add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    if args.command == "resolve":
        resolve(args.repo, args.pr)
    elif args.command == "context":
        context(args.repo, args.pr, args.base, args.head, args.tree)
    elif args.command == "agent":
        agent(args.name)
    elif args.command == "publish":
        publish(args.repo, args.results, args.dry_run)
    else:
        {"plan": plan, "collect": collect}[args.command](args.results)


if __name__ == "__main__":
    main()
