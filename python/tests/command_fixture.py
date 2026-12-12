"""Reference implementation of the shared Command SDK conformance fixture."""

import os
import subprocess
import sys

from nyl.command import Command, Context

app = Command()


@app.reconcile
def reconcile(ctx: Context):
    if "result" in ctx.values:
        return ctx.values["result"]
    return {"recordId": ctx.values["address"], "unit": ctx.unit, "env": ctx.environment}


@app.detect_drift
def detect_drift(ctx: Context):
    if ctx.values.get("error"):
        sys.exit(2)  # A tool or argument parser failed. This must not indicate drift.
    return ctx.values["drift"]


@app.attest
def attest(ctx: Context):
    if ctx.values.get("error"):
        raise RuntimeError("private data")
    return ctx.values["checks"]


@app.teardown
def teardown(ctx: Context):
    if ctx.outputs["recordId"] != ctx.values["expected"]:
        raise ValueError("wrong record")


@app.fingerprint
def fingerprint(ctx: Context):
    assert ctx.unit is None
    # None of these diagnostics should contribute to the execution key.
    print("Python diagnostic")
    os.write(1, b"descriptor diagnostic\n")
    subprocess.run([sys.executable, "-c", "print('child diagnostic')"], check=True)
    return ctx.values["version"]


if __name__ == "__main__":
    app.run()
