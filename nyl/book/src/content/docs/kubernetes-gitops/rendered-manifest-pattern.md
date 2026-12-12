---
title: 'Rendered Manifest Pattern'
---

A pull request changes one line in a Helm values file. Will it update a
single Deployment, or will it also replace a Service? You can answer that
during review by [comparing the rendered YAML](/nyl/kubernetes-gitops/workflow/diff/).

In the rendered manifest pattern, CI runs Nyl and commits the manifests to a
deployment branch. Argo CD or Flux reads the files directly. You can inspect
the branch to see what the controller was asked to deploy. To find out what
actually reached the cluster, check the controller’s sync status.

The trade-off is an extra publication step and a second Git history to
maintain. For a test cluster you manage yourself,
[applying the manifests directly](/nyl/kubernetes-rendering/cli-workflows/)
may be simpler.

## How the model fits together

Nyl reads these resources from your repository. They stay in Git.

1. A [GitRepository](/nyl/kubernetes-gitops/resource-guides/git-repository/)
   names the repository where Nyl publishes the manifests.
2. A [Cluster](/nyl/kubernetes-gitops/resource-guides/cluster/) records the
   Kubernetes destination and the APIs available to the renderer.
3. A [DeploymentTarget](/nyl/kubernetes-gitops/resource-guides/deployment-target/)
   links the Cluster to deployment values, a Git revision and a directory.
4. An [ApplicationGroup](/nyl/kubernetes-gitops/resource-guides/application-group/)
   tells Nyl where to find [Releases](/nyl/start/core-concepts/#release)
   and how to group them into Argo CD Applications.
5. An optional [ArgoCDInstance](/nyl/kubernetes-gitops/resource-guides/argocd-instance/)
   describes where Argo CD runs when it manages other clusters.

[`nyl render-tree`](/nyl/reference/cli/render-tree/) writes the manifests,
managed Namespaces and an ownership index. For Argo CD it also generates
Applications and AppProjects. [`nyl publish-tree`](/nyl/reference/cli/publish-tree/)
commits the result to the target’s deployment branch.

## Quick start

*If you already have `platform/` from Getting started,
[add a target to that project](/nyl/kubernetes-gitops/targets-and-clusters/#add-a-target-to-the-starter-project)
and use `dev` in place of `production` below.*

For a new project, substitute your Git URL and kube context. The last command
connects to your cluster to [record its capabilities](/nyl/kubernetes-gitops/targets-and-clusters/#maintaining-cluster-capabilities).

```bash
mkdir platform && cd platform
git init
git remote add origin https://git.example.com/platform/deploy.git
nyl init --cluster-name production --context admin@production --capture-cluster
```

The wizard detects the Git remote and current kube context, writes a compact
`gitops.yaml`, creates a minimal `nyl.toml` when needed, and creates the
`applications/` source directory. See [`nyl init`](/nyl/reference/cli/init/)
for fully non-interactive flags and stdout mode.

[List the targets](/nyl/reference/cli/project-resources/#inspect-project-resources),
then validate the project and check the render without writing files.

```bash
nyl get targets
nyl validate
nyl render-tree --target production --output-dir deploy-worktree --check
```

A new project has no workloads yet. [Create a Release](/nyl/reference/cli/create/#create-releases)
and add its manifests before you [publish](/nyl/kubernetes-gitops/workflow/publish/).

For Argo CD, seed the generated `<target>-catalog` Application once after the first publish.
It then recursively manages the generated catalog, including itself. Generated
Applications use ordinary Git directory sources with recursive discovery.

## Guides

- [Project structure and discovery](/nyl/kubernetes-gitops/project-structure/)
  explains the conventional layout, colocated groups, and remote sources.
- [Targets and cluster variation](/nyl/kubernetes-gitops/targets-and-clusters/)
  covers multiple environments, clusters, publication models, values, and
  conditional rendering.
- [Release inputs](/nyl/kubernetes-gitops/release-inputs/) declares the values a
  Release takes and binds them per target.
- [Rendered layout](/nyl/kubernetes-gitops/rendered-layout/) describes the
  generated tree, its catalog, and the ownership index.
- [Git storage](/nyl/reference/git-storage/) lists the repositories, branches,
  and path prefixes Nyl reads and publishes to, and when to use separate
  publication repositories.
- The workflow pages follow a CI pipeline in order:
  [render and validate](/nyl/kubernetes-gitops/workflow/render/),
  [diff in pull requests](/nyl/kubernetes-gitops/workflow/diff/),
  [publish from the protected branch](/nyl/kubernetes-gitops/workflow/publish/),
  and [move a publication](/nyl/kubernetes-gitops/workflow/move-publication/).
- [Trust and admission boundaries](/nyl/kubernetes-gitops/security/)
  identifies what Nyl validates and what the Git forge, Argo CD, and Kubernetes
  must enforce.
- [Kubernetes GitOps resource reference](/nyl/kubernetes-gitops/resources/)
  documents every configuration field by resource kind.

For direct cluster operations and debugging, see
[CLI-first workflows](/nyl/kubernetes-rendering/cli-workflows/).
