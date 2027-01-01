"""Check that Go test declarations are discoverable by filename."""
import os
from pathlib import Path
import shutil
import subprocess

RULE = "go.test_files"
FIXTURE = {"files": 2, "subjects": 1, "edited_subjects": 2, "edit": "helpers.go"}


def snapshot(rev, files, subjects, edit):
    return {"rev": rev, "files": files, "subjects": subjects,
            "edited_subjects": subjects + 1, "edit": edit}


PROJECTS = {
    "containerd/containerd": snapshot("304ee0bcce0dbba6dde8ac632e985b05bdd71a44", 1504, 1552,
                                     "pkg/testutil/helpers.go"),
    "etcd-io/etcd": snapshot("ebc79446e22b1771bc940bc5833cb7f5ecf01383", 1097, 1765,
                             "client/pkg/testutil/assert.go"),
    "gohugoio/hugo": snapshot("d423ec6a193aeee28215aeec1f475841c80a5318", 978, 2367,
                              "htesting/test_helpers.go"),
    "grafana/loki": snapshot("49cc52b0b7befa0cfe660dafc47edb05f843e831", 2733, 5668,
                             "pkg/util/test/poll.go"),
    "kubernetes/kubernetes": snapshot("3d1b70f3f7e760cedf88d855849d48dfcde72bcf", 13904, 15465,
                                      "pkg/registry/registrytest/shortNamesProvider.go"),
    "moby/moby": snapshot("21e3f5ed3f80b7a60086050a725a130227d4bffc", 2383, 2938,
                          "internal/testutil/helpers.go"),
    "opentofu/opentofu": snapshot("bccaba5683f568cbf3f821d05606c2e945e2be6d", 1948, 3460,
                                  "internal/backend/testing.go"),
    "prometheus/prometheus": snapshot("62fc2b1837608d83053f563e3159e87fc01ddba9", 794, 2600,
                                      "util/testutil/testing.go"),
}


def include(case, path):
    excluded = {"vendor", "_vendor", "node_modules", "third_party", "testdata"}
    return path.endswith(".go") and excluded.isdisjoint(path.split("/"))


def mutate(case, source):
    helper = source / case["edit"]
    prefix = helper.read_bytes() + b"\n"
    helper.write_bytes(prefix + b'func TestUnlisted(t *testing.T) { t.Fatal("regression") }\n')
    return f"source/{case['edit']}#TestUnlisted", prefix.count(b"\n") + 1


def prepare(case, project, env):
    env.update(GOPROXY="off", GOWORK="off", GOTOOLCHAIN="local")
    binary = project / "bin/siv-go-testing-functions"
    subprocess.run(["go", "build", "-o", binary, "extractor/main.go"],
                   cwd=project, env=env, check=True)
    env["PATH"] = str(binary.parent) + os.pathsep + env["PATH"]

    if case is FIXTURE:
        # Independently check Go's own discovery on our local two-file example.
        demo = shutil.copytree(Path(__file__).with_name("fixture"), project / "demo")
        mutate(case, demo)
        for helper in ("helpers.go", "helpers_test.go"):
            listing = subprocess.check_output(
                ["go", "test", "-list", "^Test", helper, "queue_test.go"],
                cwd=demo, env=env, text=True,
            ).splitlines()
            if "TestQueue" not in listing or ("TestUnlisted" in listing) != (helper == "helpers_test.go"):
                raise AssertionError(f"Unexpected Go test list for {helper}: {listing}")
            if helper == "helpers.go":
                (demo / helper).rename(demo / "helpers_test.go")
