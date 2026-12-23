#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
node test-matchers.mjs ../../.github/renovate/nyl-helm-components.json5 fixtures
