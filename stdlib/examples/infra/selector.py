"""Change only a Service. Both selectors match, but the wider one exposes a second workload."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVICE = """apiVersion: v1
kind: Service
metadata: {name: checkout}
spec:
  ports: [{port: 80, targetPort: 8080}]
  selector:
    app: checkout
    track: stable
"""


def deployment(track, probe):
    return f"""apiVersion: apps/v1
kind: Deployment
metadata: {{name: {track}}}
spec:
  selector:
    matchLabels: {{app: checkout, track: {track}}}
  template:
    metadata:
      labels: {{app: checkout, track: {track}}}
    spec:
      containers:
        - name: api
          image: example.invalid/checkout:{track}
          {probe}
"""


def compare(root):
    # Use the example's bindings, extractor and two Service rules in a fresh project.
    for path in ("k8s", "rulesets/infra", "presets/infra"):
        shutil.copytree(HERE.parents[1] / path, root / path, ignore=shutil.ignore_patterns(".siv", "target"))
    project = root / "examples/infra"
    config = project / "siv"
    config.mkdir(parents=True)
    for name in ("binder.siv", "deps.toml", "runtime.toml"):
        shutil.copyfile(HERE / "siv" / name, config / name)
    (config / "ruleset.siv").write_text("""ruleset shop {
  use infra.services_select_workloads
  use infra.serving_workloads_have_readiness_probe
}
""")
    target = project / "deploy/k8s"
    target.mkdir(parents=True)
    http = "{httpGet: {path: /healthz, port: 8080}}"
    (target / "stable.yaml").write_text(deployment("stable", "readinessProbe: " + http))
    (target / "canary.yaml").write_text(deployment("canary", "livenessProbe: " + http))

    def check(label, service, fail, *flags):
        (target / "service.yaml").write_text(service)
        run = subprocess.run(["siv", "run", "--static", "--format", "json", *flags],
                             cwd=project, text=True, stdout=subprocess.PIPE)
        if run.returncode != int(fail):
            raise AssertionError((label, run.returncode, run.stdout))
        rules = {v["rule"]: v for v in json.loads(run.stdout)["verdicts"]}
        selects = rules["infra.services_select_workloads"]
        probes = rules["infra.serving_workloads_have_readiness_probe"]
        failed = [(f["tuple"], f["source_file"]) for f in probes["findings"]]
        canary = "k8s:default/Deployment/canary"
        expected = [([canary, canary + "/container/api"], "deploy/k8s/canary.yaml")] if fail else []
        if (selects["status"] != "PASS" or selects["entities_evaluated"] != 1
                or probes["status"] != ("FAIL" if fail else "PASS")
                or probes["entities_evaluated"] != (2 if fail else 1) or failed != expected):
            raise AssertionError(rules)
        print(f"{label}: selector PASS · readiness {probes['status']} · {probes['entities_evaluated']} checked"
              + (" · canary/api" if fail else ""))

    wide = SERVICE.replace("    track: stable\n", "")
    check("Stable only", SERVICE, False)
    check("Both tracks", wide, True)
    check("Both without cache", wide, True, "--no-cache")
    check("Stable only again", SERVICE, False)


if __name__ == "__main__":
    with TemporaryDirectory() as temp:
        compare(Path(temp))
