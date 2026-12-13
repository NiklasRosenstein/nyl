---
title: 'Core concepts'
description: 'How Nyl projects, Kubernetes resources and orchestration environments fit together.'
---

If you’re rendering your first manifest, start with [Project](#project)
and [Component](#component). The other terms come up when you deploy to a
cluster or coordinate work across tools.

## Rendering Kubernetes manifests

### Project

A project is a directory with a [`nyl.toml`](/nyl/reference/configuration/)
file. It tells Nyl where to look for components and charts.
[`nyl init --minimal`](/nyl/reference/cli/init/) creates the layout used in
[Getting started](/nyl/start/getting-started/#quick-start).

### Component

A component gives a Helm chart a name you can use in YAML. For example,
`kind: v1.example.io/MyApp` tells Nyl which chart to find. The component’s
`spec` supplies values for this particular use of the chart.

See [how Nyl finds components](/nyl/kubernetes-rendering/components/resolution-and-lookup/)
or [write a local component](/nyl/kubernetes-rendering/components/authoring-local-components/).

### Release

A [Release](/nyl/kubernetes-gitops/resource-guides/release/) groups the
manifests you deploy together. It gives them a name and namespace and can
declare [inputs](/nyl/kubernetes-gitops/release-inputs/) such as an image
digest. One Release can include several components and ordinary Kubernetes
resources.

You can also [apply a file directly](/nyl/kubernetes-rendering/cli-workflows/#preview-cluster-changes)
and give the release a name and namespace on the command line.

## Deploying to Kubernetes

### Cluster

A [Cluster](/nyl/kubernetes-gitops/resource-guides/cluster/) is a YAML
description of a Kubernetes cluster in your repository. It records the
destination, Kubernetes version and APIs available to charts. After you
[capture those capabilities](/nyl/kubernetes-gitops/targets-and-clusters/#maintaining-cluster-capabilities)
and commit them, CI can render for the cluster without connecting to it.

### DeploymentTarget

A [DeploymentTarget](/nyl/kubernetes-gitops/resource-guides/deployment-target/)
selects a Cluster, supplies deployment values and specifies where to publish
the manifests in Git. In `nyl render --target dev`, `dev` is the target’s
name. It can differ from both the cluster name and your local kube context.

For example, two teams can share a cluster and publish to different
directories. See [targets and clusters](/nyl/kubernetes-gitops/targets-and-clusters/).

### ApplicationGroup

An [ApplicationGroup](/nyl/kubernetes-gitops/resource-guides/application-group/)
tells Nyl where to find related Releases. A target can select groups by
label. For instance, a target that selects the `web` group can deploy all
the Releases that group discovers under `applications/web/`.

See [how Nyl discovers Releases](/nyl/kubernetes-gitops/resource-guides/release/#applicationgroup-discovery).

## Orchestrating infrastructure

### Environment

An [Environment](/nyl/orchestration/environments-and-state/) selects work to
run together and specifies where to keep its state. An environment can span
several deployment targets or have no Kubernetes workloads at all.
`nyl reconcile -e dev` selects an environment. `nyl render --target dev`
selects a Kubernetes deployment target, even if both happen to be named `dev`.

### Unit

A [unit](/nyl/orchestration/runs/#units) is one task an environment runs.
In the [shop example](/nyl/orchestration/end-to-end-example/), one unit
builds an image, another provisions a database and a third uses their
outputs to publish the web service.

### State

Nyl records what an environment should run and what happened in separate
Git histories. A later run uses that state to decide which units still
need work. See [where state lives](/nyl/orchestration/environments-and-state/#where-state-lives)
and [how to inspect a run](/nyl/reference/cli/status/).

Direct [`nyl apply`](/nyl/reference/cli/apply/) keeps its own release
history in Kubernetes Secrets. You can use it without an Environment.
