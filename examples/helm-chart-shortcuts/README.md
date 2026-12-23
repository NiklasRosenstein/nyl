# Helm Chart Shortcuts Examples

This directory contains examples of using the HelmChart shortcut syntax for deploying Helm charts with minimal configuration.

For full documentation on the shortcut feature, see the [HelmChart Shortcuts](../../nyl/book/src/content/docs/kubernetes-rendering/components/remote-shortcuts-and-aliases.md) documentation.

## Examples

- `http-chart.yaml` - HTTP Helm repository (Bitnami nginx with version)
- `redis.yaml` - HTTP Helm repository (Bitnami redis with version)
- `oci-chart.yaml` - OCI registry chart (Bitnami nginx via Docker Hub)
- `git-chart.yaml` - Git repository chart (Prometheus from GitHub)
- `local-chart.yaml` - Local component path (existing behavior)

## Usage

From the repository root with Helm installed, render the HTTP example.

```bash
nyl render examples/helm-chart-shortcuts/http-chart.yaml --kube-version 1.28.0 --kube-api-versions networking.k8s.io/v1
```

Remote charts require network access on first use. For Git charts,
`--offline` resolves cached refs. The flag also reads publication inputs at
the cached branch head. It does not disable HTTP or OCI downloads.
