"""Manual, one-version handoff of already tested bytes. Never execute the payload."""
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import re
import sys
from urllib.parse import urlsplit
import zipfile

ROOT = Path(__file__).resolve().parent
REPO = "matrujillo10/siv"
TAG = "v0.1.1"
SOURCE = "b328635b152078f00b2fac2e66df2c4ad7580e1a"
TREE = "c9d9185fd758c9893eaf05d0861ba703bfbf5dbc"
MANIFEST = "86000bfdaa840b0433b86f1d68f443d02d7444c6d97323acb727b4f54acbcd02"
NOTES = "7ea1cb4d2a9f58cd9881d8ff0ba96aaa3a19b8522d5ca0100df768335763d28b"
CHECKS = [(52029354475, 466009532, "ci.yml"), (52029354451, 466009536, "site-ci.yml")]
BASE = "/repos/" + REPO
API = "api.github.com"
UPLOAD = "uploads.github.com"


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
    binary = isinstance(payload, bytes)
    host = UPLOAD if binary else API
    headers = {"User-Agent": "siv-release-011", "Accept": "application/vnd.github+json",
               "Authorization": "Bearer " + os.environ["GH_TOKEN"]}
    if payload is not None:
        headers["Content-Type"] = "application/octet-stream" if binary else "application/json"
        if not binary:
            payload = json.dumps(payload).encode()
    status, data = request(host, method, BASE + path, headers, payload, 4_000_000,
                           (expected, 404) if absent else (expected,))
    if status == 404:
        return None
    obj = json.loads(data)
    require(isinstance(obj, (dict, list)), "malformed response")
    return obj


def download(url, size):
    u = urlsplit(url)
    require(u.scheme == "https" and u.hostname == u.netloc and u.path.startswith("/")
            and u.query and not u.fragment and re.fullmatch(
                r"(?:[a-z0-9-]+\.s3\.[a-z0-9-]+\.amazonaws\.com|"
                r"[a-z0-9]+\.blob\.core\.windows\.net|storage\.googleapis\.com)",
                u.netloc), "private input URL missing or unsupported")
    # No GitHub credentials, redirects, retries or URL output.
    return request(u.netloc, "GET", u.path + "?" + u.query, {}, None, size, (200,))[1]


def unpack(data, spec):
    require(len(data) == spec["size"] and sha(data) == spec["bundle_sha256"], "input SHA-256")
    expected = spec["assets"]
    files = {}
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        require(len(expected) == 9 and sorted(z.namelist()) == sorted(expected), "inventory")
        for item in z.infolist():
            name = item.filename
            require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]+", name)
                    and item.external_attr >> 16 == 0o100644
                    and item.compress_type == zipfile.ZIP_STORED
                    and 0 < item.file_size <= len(data), "unsafe entry")
            b = z.read(item)
            require(sha(b) == expected[name], "asset SHA-256")
            files[name] = b
    return files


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
    require(github("/releases/tags/" + TAG, absent=True) is None, "release exists")
    releases = github("/releases?per_page=100")
    require(isinstance(releases, list) and len(releases) < 100
            and not any(r["tag_name"] == TAG for r in releases), "release or draft conflict")
    check_tag(publishing)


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


def verify_asset(obj, name, data):
    require(obj["state"] == "uploaded" and obj["name"] == name and obj["size"] == len(data)
            and obj["digest"] == "sha256:" + sha(data), "remote asset integrity")


def publish(files, notes, head):
    print("Creating a PUBLIC release. Stop and inspect GitHub after any interruption.", flush=True)
    release = github("/releases", "POST", {
        "tag_name": TAG, "target_commitish": SOURCE, "name": "SIV 0.1.1 · uploading",
        "draft": False, "prerelease": False, "make_latest": "false",
        "body": "Upload in progress. Do not install until the nine files have been verified."
    }, 201)
    rid = release["id"]
    require(type(rid) is int and rid > 0 and release["tag_name"] == TAG
            and release["draft"] is False and release["immutable"] is False, "release identity")
    check_tag(True)
    path = f"/releases/{rid}"
    require(release["upload_url"] == "https://" + UPLOAD + BASE + path + "/assets{?name,label}",
            "unexpected upload URL")
    # Upload the software last. Never overwrite an existing asset.
    for name in sorted(files, key=lambda n: (n.endswith((".zip", ".deb")), n)):
        asset = github(path + "/assets?name=" + name, "POST", files[name], 201)
        verify_asset(asset, name, files[name])
        print("Verified", name, flush=True)
    assets = github(path + "/assets?per_page=100")
    require(sorted(a["name"] for a in assets) == sorted(files), "remote inventory")
    for asset in assets:
        verify_asset(asset, asset["name"], files[asset["name"]])
    require(github("/git/ref/heads/main")["object"]["sha"] == head, "main changed during upload")
    check_tag(True)
    result = github(path, "PATCH", {"name": "SIV 0.1.1", "body": notes, "make_latest": "true"})
    require(result["id"] == rid and result["tag_name"] == TAG and result["draft"] is False
            and result["prerelease"] is False and result["name"] == "SIV 0.1.1", "final metadata")
    print("Published https://github.com/" + REPO + "/releases/tag/" + TAG)


def main(phase):
    inputs = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())["inputs"]
    mode = dispatch(os.environ, inputs, phase)
    head = os.environ["GITHUB_SHA"]
    raw = (ROOT / "manifest.json").read_bytes()
    notes = (ROOT / "notes.md").read_bytes()
    require(sha(raw) == MANIFEST and sha(notes) == NOTES, "release metadata")
    spec = json.loads(raw)
    check_state(head, mode == "publish")
    data = download(os.environ["INPUT_URL"], spec["size"])
    files = unpack(data, spec)
    print("Verified the sealed bundle and all nine assets.")
    if phase == "publish":
        check_state(head, True)
        publish(files, notes.decode(), head)


if __name__ == "__main__":
    try:
        main(sys.argv[1])
    except Stop as exc:
        raise SystemExit("STOP " + str(exc)) from None
    except Exception as exc:
        raise SystemExit("STOP " + type(exc).__name__ + ". Inspect release state before proceeding.") from None
