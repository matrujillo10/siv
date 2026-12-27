"""Manual, one-version handoff of already tested bytes. Never execute the payload."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent
REPO = "matrujillo10/siv"
TAG = "v0.1.1"
SOURCE = "b328635b152078f00b2fac2e66df2c4ad7580e1a"
TREE = "c9d9185fd758c9893eaf05d0861ba703bfbf5dbc"
MANIFEST = "e49f297c99467c402a0e90b5eb93831b1b93fc66da2f31c6e0cac887aae5f838"
NOTES = "7ea1cb4d2a9f58cd9881d8ff0ba96aaa3a19b8522d5ca0100df768335763d28b"
CHECKS = [(52029354475, 466009532, "ci.yml"), (52029354451, 466009536, "site-ci.yml")]
BASE = "/repos/" + REPO
API = "api.github.com"
TITLE = "SIV 0.1.1"


class Stop(Exception):
    pass


def require(ok, reason):
    if not ok:
        raise Stop(reason)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def dispatch(env, inputs, phase):
    require(env["GITHUB_REPOSITORY"] == REPO and env["GITHUB_EVENT_NAME"] == "workflow_dispatch"
            and env["GITHUB_REF"] == "refs/heads/main" and env["GITHUB_RUN_ATTEMPT"] == "1"
            and env["GITHUB_WORKFLOW_REF"] == REPO + "/.github/workflows/release.yml@refs/heads/main"
            and re.fullmatch("[a-f0-9]{40}", env["GITHUB_SHA"]), "dispatch identity")
    require(inputs.get("tag") == TAG, "unexpected tag")
    mode = inputs.get("operation")
    require((mode == "verify" and not inputs.get("confirm")) or
            (mode == "publish" and inputs.get("confirm") == "PUBLISH " + TAG), "confirmation")
    require(phase == "verify" or phase == mode == "publish", "phase")
    receipt = inputs.get("draft") or ""
    if mode == "publish":
        require(re.fullmatch(r"[1-9][0-9]{0,18}:[a-f0-9]{64}", receipt), "draft receipt")
    else:
        require(not receipt, "unexpected draft receipt")
    return mode


def request(host, method, path, headers, body, limit, allowed):
    conn = http.client.HTTPSConnection(host, timeout=90)
    try:
        conn.request(method, path, body=body, headers=headers)
        response = conn.getresponse()
        require(response.status in allowed, f"unexpected HTTP {response.status}")
        data = response.read(limit + 1)
        require(len(data) <= limit, "response too large")
        return response.status, data
    finally:
        conn.close()


def github(path, method="GET", payload=None, expected=200, absent=False):
    require((method == "GET" and payload is None) or
            (method == "PATCH" and re.fullmatch(r"/releases/[1-9][0-9]*", path)
             and payload == {"draft": False, "make_latest": "true"}), "unexpected API operation")
    headers = {"User-Agent": "siv-release-011", "Accept": "application/vnd.github+json",
               "Authorization": "Bearer " + os.environ["GH_TOKEN"]}
    if payload is not None:
        headers["Content-Type"] = "application/json"
        payload = json.dumps(payload).encode()
    status, data = request(API, method, BASE + path, headers, payload, 4_000_000,
                           (expected, 404) if absent else (expected,))
    if status == 404:
        return None
    obj = json.loads(data)
    require(isinstance(obj, (dict, list)), "malformed response")
    return obj


def check_state(head, publishing):
    require(github("/git/ref/heads/main")["object"]["sha"] == head, "main moved")
    require(github("/git/commits/" + SOURCE)["tree"]["sha"] == TREE, "wrong source")
    for run, workflow, filename in CHECKS:
        check = github(f"/actions/runs/{run}")
        require(check["id"] == run and check["workflow_id"] == workflow
                and check["path"] == ".github/workflows/" + filename
                and check["head_sha"] == SOURCE and check["head_branch"] == "main"
                and check["event"] == "push" and check["status"] == "completed"
                and check["conclusion"] == "success", "required CI is not green: " + filename)
    check_tag(publishing)


def check_public():
    # A read-only workflow token cannot be relied on to see drafts.
    require(github("/releases/tags/" + TAG, absent=True) is None, "release exists")


def check_tag(publishing):
    ref = github("/git/ref/tags/" + TAG, absent=True)
    if ref is None:
        require(not publishing, "create the approved tag separately before publication")
        print("Verification only. Tag still pending.")
        return
    obj = ref["object"]
    if obj["type"] == "tag":
        obj = github("/git/tags/" + obj["sha"])["object"]
    require(obj["type"] == "commit" and obj["sha"] == SOURCE, "tag target")
    print("Verified tag", TAG, SOURCE)


def metadata():
    raw = (ROOT / "manifest.json").read_bytes()
    notes = (ROOT / "notes.md").read_bytes()
    require(sha(raw) == MANIFEST and sha(notes) == NOTES, "release metadata")
    spec = json.loads(raw)
    require(len(spec["assets"]) == 9 and spec["assets"].keys() == spec["sizes"].keys(),
            "manifest inventory")
    return spec, notes.decode()


def check_release(obj, rid, notes, draft):
    require(type(rid) is int and rid > 0 and obj["id"] == rid
            and obj["url"] == f"https://{API}{BASE}/releases/{rid}"
            and obj["draft"] is draft and obj["prerelease"] is False
            and obj["tag_name"] == TAG and obj["target_commitish"] == SOURCE
            and obj["name"] == TITLE and obj["body"] == notes, "release identity or notes")


def check_asset(a, name, spec):
    require(type(a["id"]) is int and a["id"] > 0 and a["name"] == name
            and a["state"] == "uploaded" and not a.get("label")
            and a["size"] == spec["sizes"][name]
            and a["digest"] == "sha256:" + spec["assets"][name], "remote asset integrity")


def receipt(rid, assets, spec):
    require(isinstance(assets, list) and sorted(a["name"] for a in assets) == sorted(spec["assets"])
            and len({a["id"] for a in assets}) == 9, "remote inventory")
    rows = []
    for a in sorted(assets, key=lambda x: x["name"]):
        check_asset(a, a["name"], spec)
        rows.append([a["id"], a["name"], a["size"], a["digest"]])
    return f"{rid}:" + sha(json.dumps([REPO, TAG, SOURCE, rid, MANIFEST, NOTES, rows],
                                      separators=(",", ":")).encode())


def inspect_release(rid, spec, notes, draft):
    matches = github("/releases?per_page=100")
    require(isinstance(matches, list) and len(matches) < 100 and
            [r["id"] for r in matches if r["tag_name"] == TAG] == [rid], "release conflict")
    path = f"/releases/{rid}"
    obj = github(path)
    check_release(obj, rid, notes, draft)
    result = receipt(rid, github(path + "/assets?per_page=100"), spec)
    require(receipt(rid, obj["assets"], spec) == result, "asset list changed")
    return result


def publish(pin, spec, notes, head):
    rid = int(pin.split(":")[0])
    require(inspect_release(rid, spec, notes, True) == pin, "draft receipt mismatch")
    check_state(head, True)
    require(inspect_release(rid, spec, notes, True) == pin, "draft changed")
    check_tag(True)
    require(github("/git/ref/heads/main")["object"]["sha"] == head, "main moved")
    print("Publishing verified draft", rid, "once. Inspect GitHub after any interruption.", flush=True)
    result = github(f"/releases/{rid}", "PATCH", {"draft": False, "make_latest": "true"})
    check_release(result, rid, notes, False)
    check_tag(True)
    require(inspect_release(rid, spec, notes, False) == pin, "published assets changed")
    check_release(github("/releases/tags/" + TAG), rid, notes, False)
    print("Published https://github.com/" + REPO + "/releases/tag/" + TAG)


def local_receipt():
    """Read authenticated GitHub JSON on stdin without a workflow token or network calls."""
    spec, notes = metadata()
    obj = json.load(sys.stdin)
    rid = obj["id"]
    check_release(obj, rid, notes, True)
    print(receipt(rid, obj["assets"], spec))


def main(phase):
    inputs = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())["inputs"]
    mode = dispatch(os.environ, inputs, phase)
    head = os.environ["GITHUB_SHA"]
    spec, notes = metadata()
    check_state(head, mode == "publish")
    if phase == "verify":
        check_public()
        print("Source, CI and public state checked. Private assets require separate verification.")
    else:
        publish(inputs["draft"], spec, notes, head)


if __name__ == "__main__":
    try:
        if sys.argv[1:] == ["receipt"]:
            local_receipt()
        else:
            main(sys.argv[1])
    except Stop as exc:
        raise SystemExit("STOP " + str(exc)) from None
    except Exception as exc:
        raise SystemExit("STOP " + type(exc).__name__ + ". Inspect release state before proceeding.") from None
