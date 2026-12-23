# Kyverno post-processing

The [example](manifests.yaml) uses a CEL MutatingPolicy with Global scope to
add the label `managedBy: nyl` to a Service and a Deployment. Nyl consumes
the annotated policy during rendering and emits the two labeled resources.

From the repository root, with Nyl on your PATH, run

```bash
mise install kyverno
mise exec kyverno -- nyl render examples/kyverno-postprocessor/manifests.yaml
```

The repository pins Kyverno CLI 1.20, which no longer executes legacy
ClusterPolicy rules. See [Kyverno policies](https://niklasrosenstein.github.io/nyl/kubernetes-rendering/validation/kyverno-policies/)
for supported types and scope annotations.
