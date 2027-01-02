"""Render three inputs with the chart's own common library and no cluster access."""
import re
from pathlib import Path
import shutil
import subprocess
import tempfile

RULE = "availability.etcd_only"


def include(case, path):
    return path.startswith(("bitnami/etcd/", "bitnami/common/"))


def render(source, *, backups=True):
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
        rendered = subprocess.check_output(args, cwd=root)
    source.mkdir()
    # Split Helm's output at document boundaries. Keep the original YAML and line numbers.
    for document in re.split(rb"(?m)(?=^---\n)", rendered):
        if not document:
            continue
        match = re.match(rb"---\n# Source: etcd/templates/(\w+)\.yaml\n", document)
        if not match or match[1].decode() not in templates:
            raise ValueError("unexpected Helm document")
        with (source / (match[1].decode() + ".yaml")).open("xb") as stream:
            stream.write(document)
    if sorted(p.stem for p in source.iterdir()) != sorted(templates):
        raise ValueError("expected exactly one rendered manifest for each selected template")
