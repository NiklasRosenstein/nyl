"""Implement Nyl Command hooks in Python. Each invocation runs exactly one handler."""

import json
import os
import sys
from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager, redirect_stdout
from dataclasses import dataclass
from pathlib import Path
from typing import Any, TypeVar


@dataclass(frozen=True)
class Context:
    """Resolved inputs. Only teardown receives receipt outputs. Fingerprints have no unit."""

    values: dict[str, Any]
    outputs: dict[str, Any]
    environment: str
    unit: str | None


_Result = TypeVar("_Result")


def _object(value: object) -> dict[str, Any]:
    if not isinstance(value, Mapping) or not all(isinstance(k, str) for k in value):
        raise TypeError("expected a mapping with string keys")
    return dict(value)


def _write(path: Path, data: dict[str, Any]) -> None:
    path.write_text(json.dumps(data, allow_nan=False), encoding="utf-8")


@contextmanager
def _fingerprint_diagnostics() -> Iterator[None]:
    """Keep Python prints and inherited child stdout out of the execution key."""
    sys.stdout.flush()
    # redirect_stdout alone leaves descriptor 1 pointing at Nyl's fingerprint pipe.
    with os.fdopen(os.dup(1), "wb") as original, redirect_stdout(sys.stderr):
        os.dup2(2, 1)
        try:
            yield
        finally:
            os.dup2(original.fileno(), 1)


class Command:
    """Register the hooks declared in a Command unit and dispatch via NYL_OPERATION."""

    def __init__(self) -> None:
        self._handlers: dict[str, Callable[[Context], object]] = {}

    def _register(
        self, operation: str, handler: Callable[[Context], _Result]
    ) -> Callable[[Context], _Result]:
        if operation in self._handlers:
            raise ValueError(f"duplicate handler for {operation}")
        self._handlers[operation] = handler
        return handler

    def reconcile(
        self, handler: Callable[[Context], Mapping[str, Any] | None]
    ) -> Callable[[Context], Mapping[str, Any] | None]:
        """Return declared outputs, or None for a unit without outputs."""
        return self._register("reconcile", handler)

    def detect_drift(self, handler: Callable[[Context], bool]) -> Callable[[Context], bool]:
        """Return True for drift, False for clean. Raise if unknown."""
        return self._register("detect-drift", handler)

    def attest(
        self, handler: Callable[[Context], Mapping[str, bool]]
    ) -> Callable[[Context], Mapping[str, bool]]:
        """Return pass/fail booleans. Omit pending checks."""
        return self._register("attest", handler)

    def teardown(self, handler: Callable[[Context], None]) -> Callable[[Context], None]:
        """Remove effects using the stored inputs and last receipt outputs."""
        return self._register("teardown", handler)

    def fingerprint(self, handler: Callable[[Context], str]) -> Callable[[Context], str]:
        """Return a deterministic string that contributes to the execution key."""
        return self._register("fingerprint", handler)

    def run(self) -> None:
        """Exit 2 only on confirmed drift. Even SystemExit from a handler is an error."""
        operation = os.environ.get("NYL_OPERATION", "")
        if operation not in self._handlers:
            sys.exit(f"nyl.command: no handler for NYL_OPERATION={operation!r}")
        try:
            status = self._dispatch(operation)
        except (Exception, SystemExit) as error:
            # Exception messages can include credentials or sensitive outputs.
            print(f"nyl.command: {operation} failed ({type(error).__name__})", file=sys.stderr)
            sys.exit(1)
        if status:
            sys.exit(status)

    def _dispatch(self, operation: str) -> int:
        inputs = json.loads(Path(os.environ["NYL_INPUTS"]).read_text(encoding="utf-8"))
        context = Context(
            values=_object(inputs["values"]),
            outputs=_object(inputs["outputs"]) if operation == "teardown" else {},
            environment=os.environ["NYL_ENVIRONMENT"],
            unit=None if operation == "fingerprint" else os.environ["NYL_UNIT"],
        )
        handler = self._handlers[operation]
        if operation == "fingerprint":
            with _fingerprint_diagnostics():
                result = handler(context)
            if not isinstance(result, str):
                raise TypeError("expected a fingerprint string")
            sys.stdout.write(result)
        elif operation == "reconcile":
            outputs = Path(os.environ["NYL_OUTPUTS"])
            result = handler(context)
            _write(outputs, {} if result is None else _object(result))
        elif operation == "detect-drift":
            result = handler(context)
            if not isinstance(result, bool):
                raise TypeError("expected a drift boolean")
            return 2 if result else 0
        elif operation == "attest":
            attestations = Path(os.environ["NYL_ATTESTATIONS"])
            checks = _object(handler(context))
            if not all(isinstance(value, bool) for value in checks.values()):
                raise TypeError("expected boolean attestation results")
            _write(attestations, {k: "pass" if v else "fail" for k, v in checks.items()})
        elif handler(context) is not None:
            raise TypeError("teardown must return None")
        return 0
