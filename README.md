# ![Nyl · Infrastructure from Git](.github/assets/nyl.svg)

[![CI](https://github.com/NiklasRosenstein/nyl/actions/workflows/ci.yaml/badge.svg?branch=develop)](https://github.com/NiklasRosenstein/nyl/actions/workflows/ci.yaml)
[![CLI release](https://img.shields.io/github/v/release/NiklasRosenstein/nyl?label=CLI&color=007862)](https://github.com/NiklasRosenstein/nyl/releases/latest)
[![Python client on PyPI](https://img.shields.io/pypi/v/nyl?color=007862)](https://pypi.org/project/nyl/)
[![Documentation](https://img.shields.io/badge/docs-read-007862)](https://niklasrosenstein.github.io/nyl/)
[![MIT license](https://img.shields.io/badge/license-MIT-007862)](LICENSE)

**Nyl is a CLI for managing infrastructure from Git.** Render Kubernetes
manifests on your laptop, review the exact YAML in a pull request, and
publish it for Argo CD or Flux.

If you use Helm, you can see which resources a chart change affects
without recreating CI on your laptop. When a deployment depends on a
container build or a Terraform output, Nyl can coordinate those steps too.

[Install Nyl](https://niklasrosenstein.github.io/nyl/start/getting-started/) ·
[Try the shop example](https://niklasrosenstein.github.io/nyl/orchestration/end-to-end-example/) ·
[Browse the CLI](https://niklasrosenstein.github.io/nyl/reference/cli/)

## Try it without a cluster

Give a web service a database hostname at render time. You only need the
[Nyl CLI](https://github.com/NiklasRosenstein/nyl/releases/latest) and a
POSIX shell. No database, cluster or Helm installation is required.

<details>
<summary>Install with mise</summary>

Add this to `mise.toml` and run `mise install` with mise activated in your shell.

```toml
[tools."github:NiklasRosenstein/nyl"]
version = "0.8.0"
version_prefix = "v"
```

</details>

In an empty directory, create a project. The Release declares a required
[input](https://niklasrosenstein.github.io/nyl/kubernetes-gitops/release-inputs/),
and the ConfigMap reads it with `$fromInput`.

```bash
nyl init shop --minimal
cd shop
cat > web.yaml <<'EOF_YAML'
apiVersion: k8s.nyl/v1
kind: Release
metadata: {name: web, namespace: shop}
spec:
  inputs:
    databaseHost: {type: string}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: web, namespace: shop}
data:
  DATABASE_HOST: {$fromInput: databaseHost}
EOF_YAML

nyl render web.yaml --only-kind ConfigMap --input databaseHost='"db.dev.internal"'
```

`--only-kind` selects just the ConfigMap. The inner quotes make the hostname
a JSON string. Nyl writes this YAML to standard output.

```console
apiVersion: v1
data:
  DATABASE_HOST: db.dev.internal
kind: ConfigMap
metadata:
  name: web
  namespace: shop
```

Run the last command with `db.prod.internal` to change the hostname without
editing the file. Omit `--input` and Nyl tells you which value is missing.

## From a local render to a deployment

In the [shop walkthrough](https://niklasrosenstein.github.io/nyl/orchestration/end-to-end-example/),
the same input comes from an OpenTofu output. A separate build pushes
the web image. Nyl waits for both the hostname and the image digest before
publishing the Kubernetes manifests to Git.

Once the shop environment is set up, `nyl plan -e dev` shows which steps
need to run. `nyl reconcile -e dev` runs them and records the results in
Git. Run it again with unchanged inputs and all three steps report `current`.

**Orchestration is [in development](https://niklasrosenstein.github.io/nyl/orchestration/roadmap/).**
You can use `nyl render`, `nyl diff` and `nyl apply` independently.

## How Nyl fits your stack

| Tool | How it fits |
| --- | --- |
| Helm | Nyl passes component values to Helm and combines the rendered charts with your other manifests. [Try the Nginx component](examples/components/). |
| Terraform or OpenTofu | Nyl runs your configuration and passes declared outputs to the steps that depend on them. [Build and deploy a local container](examples/oci-image-opentofu/). |
| Argo CD or Flux | Nyl publishes [rendered YAML](https://niklasrosenstein.github.io/nyl/kubernetes-gitops/rendered-manifest-pattern/) to Git. Your controller syncs those files to the cluster. |

For CI, the [Nyl image](docker/) includes Helm, Git LFS, SOPS and Kyverno.
For Python 3.11+, the [Python client](python/README.md) calls a separately
installed CLI so you can test rendered resources with pytest.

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
