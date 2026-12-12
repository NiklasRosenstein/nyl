"""Run any SDK's equivalent of command_fixture.py via NYL_COMMAND_FIXTURE (JSON argv)."""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

FIXTURE = Path(__file__).with_name("command_fixture.py")


@pytest.mark.parametrize(
    ("operation", "values", "status", "expected"),
    [
        ("reconcile", {"address": "a b"}, 0, {"recordId": "a b", "unit": "dns", "env": "dev"}),
        ("reconcile", {"result": None}, 0, {}),
        ("reconcile", {"result": ["invalid"]}, 1, None),
        ("detect-drift", {"drift": True}, 2, None),
        ("detect-drift", {"drift": False}, 0, None),
        ("detect-drift", {"drift": "false"}, 1, None),
        ("detect-drift", {"error": True}, 1, None),
        ("attest", {"checks": {"a": True, "b": False}}, 0, {"a": "pass", "b": "fail"}),
        ("attest", {"checks": {}}, 0, {}),
        ("attest", {"checks": {"a": 1}}, 1, None),
        ("attest", {"error": True}, 1, None),
        ("teardown", {"expected": "r1"}, 0, None),
        ("teardown", {"expected": "other"}, 1, None),
        ("fingerprint", {"version": "v1"}, 0, "v1"),
        ("fingerprint", {"version": 1}, 1, None),
        ("unknown", {}, 1, None),
    ],
)
def test_command_contract(
    tmp_path: Path,
    operation: str,
    values: dict[str, object],
    status: int,
    expected: dict[str, object] | str | None,
) -> None:
    argv = (
        json.loads(os.environ["NYL_COMMAND_FIXTURE"])
        if "NYL_COMMAND_FIXTURE" in os.environ
        else [sys.executable, str(FIXTURE)]
    )
    inputs = {"values": values}
    if operation == "teardown":
        inputs["outputs"] = {"recordId": "r1"}
    source = tmp_path / "inputs.json"
    source.write_text(json.dumps(inputs), encoding="utf-8")
    env = {
        "PATH": os.environ["PATH"],
        "HOME": str(tmp_path),
        "NYL_ENVIRONMENT": "dev",
        "NYL_OPERATION": operation,
        "NYL_INPUTS": str(source),
    }
    if operation != "fingerprint":
        env["NYL_UNIT"] = "dns"
    result = tmp_path / "result.json"
    if operation in ("attest", "reconcile"):
        result.touch()
        env["NYL_ATTESTATIONS" if operation == "attest" else "NYL_OUTPUTS"] = str(result)

    run = subprocess.run(argv, cwd=tmp_path, env=env, capture_output=True, text=True, timeout=30)
    assert run.returncode == status, run.stderr
    assert "private data" not in run.stderr + run.stdout
    if operation == "fingerprint":
        assert run.stdout == (expected or "")
        if "NYL_COMMAND_FIXTURE" not in os.environ:
            for origin in ("Python", "descriptor", "child"):
                assert f"{origin} diagnostic" in run.stderr
    if result.exists():
        raw = result.read_text(encoding="utf-8")
        if status:
            assert raw == ""
        else:
            assert json.loads(raw) == expected
