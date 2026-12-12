---
title: 'Component System'
---

A component lets you invoke a Helm chart from a Kubernetes-style YAML
document. In [Getting started](/nyl/start/getting-started/#quick-start),
`v1.example.io/MyApp` selects the chart and `spec.replicaCount` sets the
number of replicas.

For most teams, the default workflow is:

1. [Define local component charts](/nyl/kubernetes-rendering/components/authoring-local-components/) under `components/<apiVersion>/<kind>/`.
2. Reference those components from manifests with:
   - `apiVersion: components.k8s.nyl/v1`
   - `kind: <apiVersion>/<kind>`
3. Put Helm values into `spec`.

## What a Component Resource Does

A Component resource is a compact wrapper around Helm rendering:

- `kind` identifies which chart to render.
- `metadata.name` is used as Helm release name.
- `metadata.namespace` is used as Helm release namespace (defaults to `default` if omitted).
- `spec` is forwarded as Helm values.

[Cluster and DeploymentTarget values](/nyl/kubernetes-gitops/targets-and-clusters/#value-overlays) remain in Nyl's template context and are not
forwarded automatically. Reference them explicitly in `spec` when the chart
accepts the corresponding value:

```yaml
spec:
  environment: "{{ values.environment }}"
```

A local component can instead declare [value imports](/nyl/kubernetes-rendering/components/value-imports/)
that map selected target values to chart value defaults for every invocation.

Example:

```yaml
apiVersion: components.k8s.nyl/v1
kind: example/v1/Nginx
metadata:
  name: web
  namespace: default
spec:
  replicaCount: 2
```

## Choosing Between Component, HelmChart, and Aliases

- Use local Component resources for reusable, repo-owned building blocks.
- Use `HelmChart` for explicit chart definitions in platform-level manifests.
- Use `project.aliases` when you want stable domain `apiVersion/kind` names decoupled from chart source.

See:

- [Authoring Local Components](/nyl/kubernetes-rendering/components/authoring-local-components/)
- [Resolution & Lookup Rules](/nyl/kubernetes-rendering/components/resolution-and-lookup/)
- [Remote Shortcuts & Aliases](/nyl/kubernetes-rendering/components/remote-shortcuts-and-aliases/)
- [Component resource reference](/nyl/reference/resources/components.k8s.nyl/v1/component/)
