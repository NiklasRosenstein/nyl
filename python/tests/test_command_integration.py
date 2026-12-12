"""Run a Python Command through all five operations with a local Git state store."""

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


def test_shared_hooks_and_equivalent_explicit_steps(cli: Path, tmp_path: Path) -> None:
    env = {**os.environ, "PATH": str(Path(sys.executable).parent) + os.pathsep + os.environ["PATH"]}

    def run(*args: str | Path) -> str:
        return subprocess.run(
            args, cwd=tmp_path, env=env, check=True, capture_output=True, text=True, timeout=30
        ).stdout

    def unit(operation: str, *args: str) -> dict[str, object]:
        report = json.loads(run(cli, operation, "-e", "dev", "-o", "json", *args))
        result: dict[str, object] = report["environments"][0]["units"]["dns"]
        return result

    run("git", "init", "-q", "-b", "main")
    run("git", "config", "user.name", "Command test")
    run("git", "config", "user.email", "command@example.org")
    (tmp_path / "nyl.toml").write_text("[project]\n")
    shutil.copy(Path(__file__).with_name("command_fixture.py"), tmp_path)
    declaration = tmp_path / "units.yaml"
    hooks = "  hooks: [detectDrift, attest, teardown, fingerprint]"
    shared = """apiVersion: gitops.nyl/v1
kind: Environment
metadata: {name: dev}
spec:
  unitSelector: {matchLabels: {dev: 'true'}}
  allowUnprotectedSource: true
---
apiVersion: units.gitops.nyl/v1
kind: Command
metadata: {name: dns, labels: {dev: 'true'}}
spec:
  files: [command_fixture.py]
  values: {address: r1, drift: false, checks: {ready: true}, version: v1, expected: r1}
  command: [python, command_fixture.py]
  outputs: {recordId: {type: string}, unit: {type: string}, env: {type: string}}
  attestations: [{name: ready}]
"""
    # A trailing colon turns the name into a map with a null value.
    declaration.write_text(shared + "  hooks:\n    - teardown:\n")
    invalid = subprocess.run(
        [cli, "validate", "--offline"],
        cwd=tmp_path,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert invalid.returncode == 1
    assert "spec.hooks" in invalid.stderr

    declaration.write_text(shared + hooks + "\n")
    run("git", "add", ".")
    run("git", "commit", "-qm", "Shared hooks")
    run(cli, "state", "init", "-e", "dev")
    assert unit("reconcile")["result"] == "executed"
    assert unit("detect-drift")["check"] == "clean"
    assert unit("attest")["attestations"] == {"ready": "pass"}

    # Reordering and spelling out equivalent arguments must preserve the execution key.
    explicit = "".join(
        f"  {name}: [python, command_fixture.py]\n"
        for name in ("fingerprint", "teardown", "detectDrift", "attest")
    )
    declaration.write_text(shared + explicit)
    run("git", "commit", "-qam", "Explicit hooks")
    assert unit("reconcile")["result"] == "current"

    declaration.write_text(shared + hooks + "\n")
    run("git", "commit", "-qam", "Reuse the command again")
    assert unit("reconcile")["result"] == "current"

    declaration.write_text(shared + hooks + "\n  enabled: false\n")
    run("git", "commit", "-qam", "Disable the unit")
    assert unit("reconcile", "--allow-teardown")["result"] == "removed"
