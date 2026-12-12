---
title: 'Introduction'
---

Nyl is a command-line tool for managing infrastructure from Git. You can use
it for a single task, like rendering a Helm chart, or to run a set of tasks
that depend on each other.

## One declaration, one path

Consider a web service that needs a database. OpenTofu creates the database
and returns its hostname. A separate build produces the service’s container
image. Somewhere, someone has to get the hostname and the image digest into
the deployment.

With Nyl you can write those connections down in the repository. The
[shop example](/nyl/orchestration/end-to-end-example/) shows how to run that
project on a laptop and in GitHub Actions. Both use the same declarations.
The [design principles](/nyl/start/design-principles/) explain what Nyl
records and what it leaves to other tools.

## Kubernetes Rendering

If you already have a chart, you can start by looking at the YAML it produces.
Nyl renders Helm charts, local components, remote manifests and Jinja templates.
You can [render a component](/nyl/start/getting-started/), then
[compare the result with a cluster](/nyl/kubernetes-rendering/cli-workflows/)
and apply it directly. You don’t need an orchestration environment for this.

## Kubernetes GitOps

Nyl grew out of a frustrating exercise. To reproduce an Argo CD Application
locally, you had to reconstruct its Helm invocation by hand. Even then, the
YAML didn’t always match.

The [rendered manifest pattern](/nyl/kubernetes-gitops/rendered-manifest-pattern/)
moves that work into CI. You can review the rendered manifests in a pull
request. Once published, those files are what Argo CD or Flux reads from Git.

## Orchestration

An [environment](/nyl/orchestration/environments-and-state/) groups tasks
called *units*. A unit might build an image, run a command, apply an OpenTofu
or Terraform configuration, or publish a directory of manifests. Nyl runs
units in dependency order and records the results in Git. An environment can
run entirely outside Kubernetes.

[Orchestration](/nyl/orchestration/) is in development. See the
[roadmap](/nyl/orchestration/roadmap/) for what’s available today.

## Domain modeling

[Domain modeling](/nyl/domain-modeling/) is planned. The aim is for teams to
request resources such as repositories or cloud accounts in YAML. The platform
team would define the types and how to fulfill each request.
