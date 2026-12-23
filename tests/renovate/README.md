# Renovate matcher tests

Run `mise run test-renovate-matchers` from the repository root with Node.js
and a running Docker daemon. The suite runs Renovate against a temporary
repository and checks what the [Nyl preset](../../.github/renovate/nyl-helm-components.json5)
extracts.

Add matching inputs to [positive](fixtures/positive/) and inputs that should
be ignored to [negative](fixtures/negative/). Record the expected dependencies
for each fixture in [expected.json](fixtures/expected.json).
