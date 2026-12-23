# Nyl examples

| Example | What you'll learn |
| --- | --- |
| [Simple app](simple-app/) | Render the same Deployment for dev, staging and production with target-specific values. |
| [Components](components/) | Package an Nginx deployment as a reusable Helm-backed component. |
| [Helm chart shortcuts](helm-chart-shortcuts/) | Reference charts from local, HTTP, Git and OCI sources. |
| [Kyverno postprocessing](kyverno-postprocessor/) | Apply a mutation policy during rendering. |
| [OciImage and OpenTofu](oci-image-opentofu/) | Build a web image, push it to a local registry and deploy it with OpenTofu. |

## Start with the simple app

Run these commands from the repository root. The example declares cluster
capabilities locally, so you can compare the manifests without a live cluster.

```bash
cd examples/simple-app
nyl validate
nyl render --target dev manifests/deployment.yaml
nyl render --target staging manifests/deployment.yaml
nyl render --target prod manifests/deployment.yaml
```

Compare the namespaces and replica counts. The [simple app guide](simple-app/)
explains how target values override cluster defaults and how to try `diff` and
`apply` with a local cluster.
