#!/usr/bin/env bash
set -euo pipefail

# Integration test: Kind Filtering + Append-Release
#
# This test validates the phased deployment workflow:
# 1. Apply CRDs only with --only-kind
# 2. Wait for CRDs to be established
# 3. Preview with diff --append-release
# 4. Apply remaining resources with --append-release
# 5. Verify CRD was not pruned
# 6. Verify all resources exist

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_NAME="kind-filtering-append-release"
cd "${SCRIPT_DIR}"
# Use the same context as config/clusters/minikube.yaml for every operation.
kube() { kubectl --context minikube "$@"; }

echo "==================================="
echo "Integration Test: ${TEST_NAME}"
echo "==================================="

# Check prerequisites
if ! command -v nyl &> /dev/null; then
    echo "ERROR: nyl binary not found in PATH"
    exit 1
fi

if ! command -v kubectl &> /dev/null; then
    echo "ERROR: kubectl not found in PATH"
    exit 1
fi

# Verify cluster is accessible
if ! kube cluster-info &> /dev/null; then
    echo "ERROR: Cannot connect to Kubernetes cluster"
    exit 1
fi

echo "✓ Prerequisites verified"
echo ""

# Never adopt a pre-existing namespace or cluster-scoped CRD.
TEST_DIR=$(mktemp -d "${SCRIPT_DIR}/kind-filter-XXXXXXXX")
MANIFEST="${TEST_DIR}/test.yaml"
RUN_ID=$(basename "${TEST_DIR}" | tr '[:upper:]' '[:lower:]')
NAMESPACE="test-${RUN_ID}"
CRD="testresources.${RUN_ID}.example.com"
namespace_created=false
cleanup() {
    local status=$?
    if "$namespace_created"; then
        kube delete crd -l "nyl-test-run=${RUN_ID}" --ignore-not-found=true || status=1
        kube delete namespace "${NAMESPACE}" --ignore-not-found=true || status=1
    fi
    rm -f "${MANIFEST}" && rmdir "${TEST_DIR}" || status=1
    exit "$status"
}
trap cleanup EXIT

existing=$(kube get crd "${CRD}" --ignore-not-found -o name)
if [[ -n "$existing" ]]; then
    echo "Refusing to modify existing CRD ${CRD}" >&2
    exit 1
fi

# Create test namespace
echo "Creating test namespace: ${NAMESPACE}"
kube create namespace "${NAMESPACE}"
namespace_created=true
echo "✓ Namespace created"
echo ""

# Create test manifest
echo "Creating test manifest..."
cat > "${MANIFEST}" <<EOF
apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: test-filter
  namespace: ${NAMESPACE}
---
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata:
  name: ${CRD}
  labels:
    nyl-test-run: ${RUN_ID}
spec:
  group: ${RUN_ID}.example.com
  names:
    kind: TestResource
    plural: testresources
  scope: Namespaced
  versions:
    - name: v1
      served: true
      storage: true
      schema:
        openAPIV3Schema:
          type: object
          properties:
            spec:
              type: object
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: test-config
  namespace: ${NAMESPACE}
data:
  key: value
  test: "kind-filtering"
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: test-deployment
  namespace: ${NAMESPACE}
spec:
  replicas: 1
  selector:
    matchLabels:
      app: test-filter
  template:
    metadata:
      labels:
        app: test-filter
    spec:
      containers:
      - name: nginx
        image: nginx:alpine
        resources:
          requests:
            memory: "64Mi"
            cpu: "50m"
          limits:
            memory: "128Mi"
            cpu: "100m"
EOF
echo "✓ Test manifest created"
echo ""

# Phase 1: Apply only CRDs
echo "======================================="
echo "Phase 1: Applying CRDs only"
echo "======================================="
nyl apply --target minikube "${MANIFEST}" --only-kind=CustomResourceDefinition

# Verify CRD exists
if ! kube get crd "${CRD}" &> /dev/null; then
    echo "ERROR: CRD not created"
    exit 1
fi
echo "✓ CRD created"

# Wait for CRD to be established
echo "Waiting for CRD to be established..."
if ! kube wait --for condition=established "crd/${CRD}" --timeout=30s; then
    echo "ERROR: CRD did not become established"
    kube describe crd "${CRD}"
    exit 1
fi
echo "✓ CRD established"
echo ""

# Preview Phase 2 with diff
echo "======================================="
echo "Previewing Phase 2 with diff"
echo "======================================="
nyl diff --target minikube "${MANIFEST}" \
    --exclude-kind=CustomResourceDefinition \
    --append-release
echo ""

# Phase 2: Apply everything else with append-release
echo "======================================="
echo "Phase 2: Applying remaining resources"
echo "======================================="
nyl apply --target minikube "${MANIFEST}" \
    --exclude-kind=CustomResourceDefinition \
    --append-release

# Verify CRD still exists (not pruned)
if ! kube get crd "${CRD}" &> /dev/null; then
    echo "ERROR: CRD was pruned (should have been preserved by --append-release)"
    exit 1
fi
echo "✓ CRD still exists (not pruned)"

# Verify ConfigMap exists
if ! kube get configmap test-config -n "${NAMESPACE}" &> /dev/null; then
    echo "ERROR: ConfigMap not created"
    exit 1
fi
echo "✓ ConfigMap created"

# Verify Deployment exists
if ! kube get deployment test-deployment -n "${NAMESPACE}" &> /dev/null; then
    echo "ERROR: Deployment not created"
    exit 1
fi
echo "✓ Deployment created"

# Verify deployment has correct labels
LABELS=$(kube get deployment test-deployment -n "${NAMESPACE}" -o jsonpath='{.spec.template.metadata.labels.app}')
if [ "${LABELS}" != "test-filter" ]; then
    echo "ERROR: Deployment has incorrect labels: ${LABELS}"
    exit 1
fi
echo "✓ Deployment has correct labels"

# Additional validation: Check nyl release state
echo ""
echo "Validating nyl release state..."
RELEASE_NAME="test-filter"
RELEASE_SECRETS=$(kube get secrets -n "${NAMESPACE}" -l "k8s.nyl/release=${RELEASE_NAME}" -o name)
if [ -z "${RELEASE_SECRETS}" ]; then
    echo "ERROR: No release Secret found for ${RELEASE_NAME}"
    exit 1
fi

echo ""
echo "==================================="
echo "✅ TEST PASSED: ${TEST_NAME}"
echo "==================================="
echo "Summary:"
echo "  - CRDs applied in Phase 1"
echo "  - CRDs preserved with --append-release in Phase 2"
echo "  - All resources created successfully"
echo "  - No pruning occurred"
echo ""
