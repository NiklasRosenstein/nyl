# Nyl

Nyl is a fast Kubernetes manifest generator built in Rust, with Helm-based components, remote manifest support, cluster-aware rendering, and Kubernetes GitOps output.

Everything Nyl does is declared in Git, and every command takes the same path over those declarations: a render on a laptop while bootstrapping a cluster is the render CI publishes for Argo CD.

Python 3.11+ users can install `nyl` from PyPI to render and inspect manifests
through a separately installed Nyl CLI. See the [Python client](python/README.md)
for installation, resource selectors, container helpers, and rendered-manifest tests.

## Highlights

- Component-oriented workflow (Helm chart-backed resources)
- `RemoteManifest` resources for HTTPS-hosted YAML/JSON
- Jinja2-compatible templating (MiniJinja)
- Kubernetes-shaped Cluster and DeploymentTarget configuration
- `render`, `diff`, and `apply` commands
- Rendered manifest GitOps workflow for ArgoCD, Flux, or plain `kubectl`
- CI image with Nyl, Helm, Git, Git LFS, SOPS, and Kyverno CLI

## Quick Start

Install with mise:

```toml
[tools."github:NiklasRosenstein/nyl"]
version = "0.8.0"
version_prefix = "v"
```

```bash
mise install
nyl init platform --minimal
cd platform
cat > apps.yaml <<'EOF'
apiVersion: v1
kind: ConfigMap
metadata:
  name: hello
data:
  message: Hello from Nyl
EOF
nyl render apps.yaml
```

## Feature Examples

### Component

```yaml
apiVersion: components.k8s.nyl/v1
kind: example/v1/Nginx
metadata:
  name: my-nginx
  namespace: default
spec:
  replicas: 3
  image: nginx:1.25
```

From a checkout of this repository with Helm installed, run

```bash
cd examples/components
nyl render manifests/nginx.yaml --kube-version 1.30.0 --kube-api-versions v1
```

### RemoteManifest

```yaml
apiVersion: k8s.nyl/v1
kind: RemoteManifest
metadata:
  name: shared-crds
spec:
  url: https://example.com/platform/crds.yaml
```

### CI image

The published image is a shell-friendly rendering environment with no fixed
entrypoint:

```yaml
render:
  image: ghcr.io/niklasrosenstein/nyl:TAG
  script:
    - nyl render-tree --target production --output-dir deploy
```

## Repository Layout

- [crates/](crates/) contains the [CLI](crates/nyl-cli/), Rust libraries and cluster E2E suite.
- [docs/](docs/) contains the documentation site.
- [design/](design/) describes the architecture and design contracts.
- [python/](python/) contains the Python client and Command SDK.
- [docker/](docker/) builds the CI image.
- [examples/](examples/) contains runnable sample projects.
- [tests/](tests/) contains the [Minikube](tests/minikube/) and [Renovate](tests/renovate/) suites.

## Docs

- [Getting started](https://niklasrosenstein.github.io/nyl/start/getting-started/)
- [CLI reference](https://niklasrosenstein.github.io/nyl/reference/cli/)
- [Components guide](docs/src/content/docs/kubernetes-rendering/components/overview.md)
- [Development workflow](AGENTS.md#development-workflow)

## License

[MIT](LICENSE)
