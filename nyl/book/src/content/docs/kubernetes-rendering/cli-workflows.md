---
title: 'Working directly with a cluster'
description: 'Render a manifest, preview changes with nyl diff and apply them using a kube context or a deployment target.'
---

Use Nyl to inspect the YAML a chart produces, compare it with a running
cluster and apply the changes yourself. This is useful when you’re testing
a component or setting up a cluster before a GitOps controller takes over.

*These examples use the `platform/` directory and `apps.yaml` from
[Getting started](/nyl/start/getting-started/#quick-start). You’ll need
access to a test cluster to compare or apply changes.*

## Choosing a cluster

If you followed Getting started, use **a kube context**. Your project
doesn’t declare any deployment targets. Replace `kind-kind` with the name
of a context in your kubeconfig. You can list them with `kubectl config get-contexts`.

```bash
nyl render --context kind-kind apps.yaml
```

Here [`nyl render`](/nyl/reference/cli/render/) reads the live cluster’s
Kubernetes version and supported APIs so Helm knows which resources it can
render. It writes YAML to your terminal and leaves the cluster unchanged.

If your repository already declares **deployment targets**, use
[`nyl get targets`](/nyl/reference/cli/project-resources/#inspect-project-resources)
to find their names. If the list includes `dev`, you can render for that target.

```bash
nyl render --target dev apps.yaml
```

[`--target dev`](/nyl/kubernetes-gitops/targets-and-clusters/) selects a
[DeploymentTarget](/nyl/kubernetes-gitops/resource-guides/deployment-target/).
It supplies deployment values and points to a
[Cluster](/nyl/kubernetes-gitops/resource-guides/cluster/) resource in the
repository. Nyl reads the version and APIs recorded there, so this render
normally needs no cluster access. Charts that explicitly use
[live Helm lookups](/nyl/kubernetes-rendering/pipeline/#helm-lookup) are an exception.

To set this up for CI, [add a target to the starter project](/nyl/kubernetes-gitops/targets-and-clusters/#add-a-target-to-the-starter-project)
and [capture the cluster’s capabilities](/nyl/kubernetes-gitops/targets-and-clusters/#maintaining-cluster-capabilities).

Once you declare targets, `--context` no longer switches back to a
[targetless workflow](/nyl/kubernetes-rendering/pipeline/#without-gitops-configuration).
For live operations it selects how to reach the target’s cluster.

## Inspect rendered YAML

Without a cluster or target, supply the capabilities yourself. This is the
same render you ran in Getting started.

```bash
nyl render --kube-version 1.31.0 --kube-api-versions v1,apps/v1 apps.yaml
```

To inspect just the Deployments, add
[`--only-kind Deployment`](/nyl/reference/cli/render/#common-options).
Filtering the output is useful when a chart produces many resources.

## Preview cluster changes

[`nyl diff`](/nyl/reference/cli/diff/) compares the rendered manifests
with the live cluster. The example file contains a [Component](/nyl/start/core-concepts/#component) without a
[Release](/nyl/start/core-concepts/#release), so pass the release name and
namespace explicitly. Use the same pair when you apply the change.

```bash
nyl diff --context kind-kind --name web --namespace default apps.yaml
```

Look for the `web` Deployment. On the first run you may see the whole
Deployment added. After applying it, change `replicaCount` in `apps.yaml`
and run the diff again to see which field changes.

In a project with a target, replace `--context kind-kind` with `--target dev`.
Unlike a target render, a diff still contacts the cluster. The
[Cluster’s live context](/nyl/kubernetes-gitops/resource-guides/cluster/#live-context-resolution)
determines how to reach it. Add [`--summary`](/nyl/reference/cli/diff/#summary-mode)
if you only need counts.

## Apply directly

Once you’ve reviewed the diff and confirmed the destination, run
[`nyl apply`](/nyl/reference/cli/apply/) with the same arguments.

```bash
nyl apply --context kind-kind --name web --namespace default apps.yaml
```

Nyl stores release revisions in Kubernetes Secrets. On a later apply, it
uses that history to [prune removed resources](/nyl/kubernetes-rendering/pipeline/#pruning-and-deletion).
[`--no-release`](/nyl/reference/cli/apply/#release-options) skips tracking and
pruning. Omit `--name` and `--namespace` when using that flag.

Before handing these resources over to Argo CD, apply them once more with
[`--handoff`](/nyl/kubernetes-gitops/workflow/handoff/) so Argo CD can
remove fields you later drop from the source.
