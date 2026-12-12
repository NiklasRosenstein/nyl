---
title: 'render'
---

Render Kubernetes manifests from Nyl components and templates.

## Synopsis

```bash
nyl render [OPTIONS] <FILE>
```

## Description

The `render` command generates Kubernetes manifests and writes final YAML to stdout.
[Without deployment targets](/nyl/kubernetes-rendering/pipeline/#without-gitops-configuration),
`--context` reads the live cluster’s version and APIs. With a
[deployment target](/nyl/kubernetes-gitops/targets-and-clusters/), Nyl uses
the recorded capabilities. A chart with lookup enabled can still contact
the cluster if you opt into [live lookups](/nyl/kubernetes-rendering/pipeline/#helm-lookup).
With `--target`, a [Release](/nyl/kubernetes-gitops/resource-guides/release/) renders as
`render-tree` publishes it for its Argo CD Application, including managed
Namespaces; resources without a namespace keep none. See
[Rendering Pipeline](/nyl/kubernetes-rendering/pipeline/#the-releases-application) for the
behavior `render`, `diff`, and `apply` share.

## Arguments

- `<FILE>` - Path to the manifest file to render (required)

## Options

### Common Options

- `--only-source-kind <KIND>` - Filter top-level resources by kind (e.g., `ConfigMap`, `Deployment`) or by apiVersion/kind (e.g., `apps/v1/Deployment`) before expansion. A render with this option fails with `NYL-KUBERNETES-CHECKSUM-PARTIAL` when a remaining Pod template sets [`k8s.nyl/checksum`](/nyl/kubernetes-rendering/pod-template-checksums/#where-it-runs), because a digest of part of the Release would differ from the one other commands write.
- `--only-kind <KIND,...>` - Filter final rendered manifests to only include specific kinds (post-render).
- `--exclude-kind <KIND,...>` - Filter final rendered manifests to exclude specific kinds (post-render, mutually exclusive with `--only-kind`).
- `--target <TARGET>` - DeploymentTarget whose Cluster, values, and Kubernetes capabilities are used for rendering. Optional for base rendering.
- `--input <NAME=JSON>` - Set one Release input, for example `--input replicas=3` or `--input image='"registry.example.com/api@sha256:…"'`. Repeatable; wins over `--inputs` and target bindings.
- `--inputs <FILE>` - Read Release inputs from a YAML or JSON object.
- `--application-group <NAME>` - With `--target`, apply this ApplicationGroup's bindings when the Release file is not in exactly one selected group's local source.
- `--defaults-only` - With `--target`, apply no target binding: only Release defaults and overrides.
- `--release-only` - Settle the Release alone instead of taking it from the compiled target. Faster for large targets, but namespace conflicts with the target's other Releases go undetected.
- `--allow-secret-inputs` - Let the project secrets provider and `NYL_*` environment variables affect the output, as for the tree commands. Without it, templates see neither.
- `--max-depth <MAX_DEPTH>` - Maximum evaluation depth for recursive resource expansion (default: 10)
- `--track-parent` - Track parent resource information in annotations
- `--lookup <snapshot|live>` - Where a chart with [lookup enabled](/nyl/kubernetes-rendering/resource-guides/helm-chart/#reusing-generated-objects-with-lookup) reads from: the target's last publication (`snapshot`, the default with a target) or the cluster (`live`, the default with `--context` and no GitOps configuration). See [Reading the live cluster](/nyl/kubernetes-rendering/resource-guides/helm-chart/#reading-the-live-cluster).
- `--refresh-lookup <KIND/NAMESPACE/NAME>` - Regenerate this object, which a chart with [lookup enabled](/nyl/kubernetes-rendering/resource-guides/helm-chart/#reusing-generated-objects-with-lookup) reads, for this render, for example to rotate a CA. `Kind/name` for a cluster-scoped object. Repeatable.
- `--refresh` - Bypass cached rendering results and replace successful entries.
- `--no-cache` - Perform no persistent cache reads or writes.

### Source and Capability Options

- `--offline` - Resolve Git charts from cached refs and read `$fromPublication` Release inputs at the cached publication branch head, as with `render-tree --offline`.
- `--kube-version <KUBE_VERSION>` - Kubernetes version for a targetless render of Helm charts. With `--target`, the Cluster's committed capabilities apply.
- `--kube-api-versions <KUBE_API_VERSIONS>` - Kubernetes API versions for a targetless render, comma-separated or repeated.
- `--context <CONTEXT>` - Without GitOps configuration, render with this kube context's live Kubernetes version and API versions, in place of `--kube-version` and `--kube-api-versions`. With a DeploymentTarget, `render` uses the Cluster's committed capabilities, never connects (except for `--lookup=live`, where `--context` selects how to reach the Cluster), and otherwise ignores the flag with a warning.

## Examples

### Output

With `--target`, the Release's resources come out as its Argo CD Application
deploys them: the ConfigMap and Deployment keep no namespace, so the
Application's destination namespace `web` applies, and the managed Namespace
awaits confirmation before it is pruned. Render statistics go to stderr.

```console
$ nyl render --target production applications/web/release.yaml
apiVersion: v1
data:
  greeting: hello
kind: ConfigMap
metadata:
  name: web-config
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
spec:
  replicas: 3
  selector:
    matchLabels:
      app: web
  template:
    metadata:
      labels:
        app: web
    spec:
      containers:
      - image: nginx:1.27
        name: web
---
apiVersion: v1
kind: Namespace
metadata:
  annotations:
    argocd.argoproj.io/sync-options: Delete=confirm,Prune=confirm
  name: web
```

### Basic Rendering

```bash
# Render a manifest file
nyl render manifest.yaml

# Render with a configured target
nyl render --target production manifest.yaml

# Filter top-level input resources
nyl render --only-source-kind ConfigMap manifest.yaml

# Filter by full apiVersion/kind
nyl render --only-source-kind apps/v1/Deployment manifest.yaml

# Filter final rendered output kinds
nyl render --only-kind Deployment,Service manifest.yaml
```

### Capabilities and Cached Sources

See [Choosing a cluster](/nyl/kubernetes-rendering/cli-workflows/#choosing-a-cluster)
for when to use a kube context or a deployment target.

```bash
# Targetless render of Helm charts with explicit Kubernetes capabilities
nyl render --kube-version 1.31.0 --kube-api-versions v1,apps/v1 apps.yaml

# Render with a live cluster's capabilities, without GitOps configuration
nyl render --context kind-kind apps.yaml

# Use the Cluster's committed capabilities and only cached Git refs
nyl render --target production --offline manifest.yaml
```

### Advanced Options

```bash
# Limit recursive expansion depth
nyl render --max-depth 5 manifest.yaml

# Track parent resources in annotations
nyl render --track-parent manifest.yaml

# Force source resolution and manifest expansion to run again
nyl render --refresh manifest.yaml

# Combine options
nyl render --target staging --max-depth 3 --track-parent manifest.yaml
```

## Notes

- A Release that declares `spec.inputs` renders with the same values as
  `render-tree`: overrides, then the target binding of the selected
  ApplicationGroup whose source contains the file, then defaults. See
  [Release inputs](/nyl/kubernetes-gitops/release-inputs/#direct-commands).
  `nyl diff` and `nyl apply` accept the same input options.

- Nyl accepts one entry file. `Release.spec.include` can attach additional relative manifest files and glob matches; directory arguments are not supported.
- Expansion failures report the originating manifest path, document number, and recursive Component or HelmChart resource chain. This provenance is internal and is not added to rendered Kubernetes objects.
- Bundle and Helm rendering use the shared content-addressed render cache. `diff` and `apply` reuse the same desired-manifest artifacts before performing their live-cluster operations.
- See [Rendering Pipeline](/nyl/kubernetes-rendering/pipeline/) for the Release's Application, namespaces, and filter semantics.

## Manifest validation

Use `--validate` to run project-configured validators. See
[Manifest validation](/nyl/kubernetes-rendering/validation/manifest-validation/) for automatic validation, captured
CRD schemas, inherited Cluster contracts, and offline schema vendoring.
Validation failures return a nonzero exit status while still emitting manifests
to stdout for inspection. Diagnostics go to stderr.
