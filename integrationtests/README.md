# Minikube integration tests

Use a dedicated cluster. Nyl targets the [minikube Cluster](config/clusters/minikube.yaml)
and the test scripts use the same `minikube` kubectl context. The account must be
able to create namespaces, CRDs and namespaced workloads.

From the repository root, with Cargo, kubectl and Minikube installed, run

```bash
cargo build --release -p nyl
export PATH="$PWD/target/release:$PATH"
minikube start --kubernetes-version=v1.29.0
kubectl --context minikube get nodes
cd integrationtests
./run-all.sh
```

`./run-all.sh --recreate` deletes and recreates the default Minikube cluster
before each test. Only use it with a disposable cluster.

## Kind filtering and append-release

Run `./test-kind-filtering-append-release.sh` to apply a CRD with `--only-kind`,
wait for establishment, then diff and apply the remaining resources with
`--append-release`. The test checks the CRD survived, verifies the ConfigMap and
Deployment, and looks for release state in Secrets.

Each run uses a new namespace and CRD group. If interrupted before cleanup,
inspect the run ID and context before removing any resources.

```bash
kubectl --context minikube get namespaces
kubectl --context minikube get crd -l nyl-test-run --show-labels
```

## Adding a test

Add an executable `test-*.sh` here. Use the configured context, allocate unique
names and clean up only resources created by that run. The runner discovers
scripts automatically. [CI](../.github/workflows/ci.yaml) runs the kind-filtering
script directly, so add any new CI steps there.

The Renovate fixtures under `fixtures/` run separately with
`mise run test-renovate-matchers` and require Docker.
