"""Reference implementation of the shared Command SDK conformance fixture."""

import os
import subprocess
import sys
from typing import cast

from nyl.command import Command, Context

app = Command()

# Some cases deliberately supply invalid results. Casts preserve those values
# so the SDK itself checks them instead of the fixture coercing them.


@app.reconcile
def reconcile(ctx: Context) -> dict[str, object] | None:
    if "result" in ctx.values:
        return cast(dict[str, object] | None, ctx.values["result"])
    return {"recordId": ctx.values["address"], "unit": ctx.unit, "env": ctx.environment}


@app.detect_drift
def detect_drift(ctx: Context) -> bool:
    if ctx.values.get("error"):
        sys.exit(2)  # A tool or argument parser failed. This must not indicate drift.
    return cast(bool, ctx.values["drift"])


@app.attest
def attest(ctx: Context) -> dict[str, bool]:
    if ctx.values.get("error"):
        raise RuntimeError("private data")
    return cast(dict[str, bool], ctx.values["checks"])


@app.teardown
def teardown(ctx: Context) -> None:
    if ctx.outputs["recordId"] != ctx.values["expected"]:
        raise ValueError("wrong record")


@app.fingerprint
def fingerprint(ctx: Context) -> str:
    assert ctx.unit is None
    # None of these diagnostics should contribute to the execution key.
    print("Python diagnostic")
    os.write(1, b"descriptor diagnostic\n")
    subprocess.run([sys.executable, "-c", "print('child diagnostic')"], check=True)
    return cast(str, ctx.values["version"])


if __name__ == "__main__":
    app.run()
