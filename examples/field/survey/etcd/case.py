"""Render three inputs with the chart's own common library and no cluster access."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

RULE = "availability.etcd_only"


def include(case, path):
    return path.startswith(("bitnami/etcd/", "bitnami/common/"))


def render(source, *, backups=True):
    import yaml  # Only the optional upstream Helm replay needs PyYAML.
    with tempfile.TemporaryDirectory(dir=source.parent) as temp:
        charts = source.rename(Path(temp) / "charts")
        root = charts / "bitnami"
        (root / "etcd/charts").mkdir()
        shutil.move(root / "common", root / "etcd/charts/common")
        templates = ["pdb", "statefulset"] + (["cronjob"] if backups else [])
        args = ["helm", "template", "sample", "./etcd", "--namespace", "data",
                "--kube-version", "1.27.0", "--set", "replicaCount=3,auth.rbac.existingSecret=preexisting",
                # Existing references keep Helm from generating a different checksum on every run.
                "--set", "auth.token.privateKey.existingSecret=preexisting",
                "--set", "disasterRecovery.enabled=" + str(backups).lower()]
        for name in templates:
            args.extend(["--show-only", f"templates/{name}.yaml"])
        rendered = subprocess.check_output(args, cwd=root, text=True)
    source.mkdir()
    for resource in yaml.safe_load_all(rendered):
        kind = resource["kind"]
        name = {"PodDisruptionBudget": "pdb", "StatefulSet": "statefulset", "CronJob": "cronjob"}[kind]
        with (source / (name + ".json")).open("x", encoding="utf-8") as stream:
            stream.write(json.dumps(resource, sort_keys=True, indent=2) + "\n")
    if sorted(p.stem for p in source.iterdir()) != sorted(templates):
        raise ValueError("expected exactly one rendered manifest for each selected template")
