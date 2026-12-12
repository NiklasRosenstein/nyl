---
title: 'Design principles'
---

A deployment failed in CI. You have the source commit and a laptop. How much
of the CI job do you have to reconstruct before you can investigate?

## Put the inputs in Git

A Helm chart can produce different YAML depending on the Kubernetes version
and APIs it sees. If a local render quietly consulted your current kube
context, you might spend an afternoon debugging a manifest that CI never
produced.

Nyl records the cluster’s capabilities in a
[Cluster](/nyl/kubernetes-gitops/resource-guides/cluster/) resource.
Run [`nyl capture cluster NAME`](/nyl/kubernetes-gitops/targets-and-clusters/#maintaining-cluster-capabilities) to refresh them, review the change and commit it.
A [deployment target](/nyl/start/core-concepts/#deploymenttarget) can then use those capabilities offline. Credentials still
belong in the tools and CI jobs that need them.

## Make experiments explicit

Suppose you want to try a different image before changing the release. You
can override an input with [`--input`](/nyl/reference/cli/render/#common-options) for a local render. Publication rejects
that override. To ship the image, change the
[release input](/nyl/kubernetes-gitops/release-inputs/) in the repository.

This distinction matters when someone reviews a change. They can follow a
value back to its declaration without knowing which flags you happened to
use on your laptop.

## Record what ran

The source commit tells you what you asked for. It can’t tell you whether
the build succeeded or which image digest it produced. For that, Nyl keeps
[environment state](/nyl/orchestration/environments-and-state/) in Git.
A later run can use the recorded output to decide which work is still needed.

State has a cost. Runs need write access to the state repository, and
writers must coordinate through a lease. If you only want to render YAML,
you can skip the environment and use [`nyl render`](/nyl/reference/cli/render/)
on its own.

## Keep the boundary small

In the [shop example](/nyl/orchestration/end-to-end-example/), OpenTofu
manages the database. It knows which resources to create and in what order.
The web service only needs the database host. You can change how OpenTofu
provisions the database without touching the service’s deployment, as long
as the configuration still exports the host.
