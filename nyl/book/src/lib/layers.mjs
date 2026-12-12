// Shared names and release status for navigation and the manual index.

/** @typedef {{id: string, name: string, route: string, tone: 'teal' | 'amber' | 'grey', status?: string}} Layer */
/** @type {Layer[]} */
export const layers = [
  { id: 'kubernetes-rendering', name: 'Kubernetes Rendering', route: '/kubernetes-rendering/', tone: 'teal' },
  { id: 'kubernetes-gitops', name: 'Kubernetes GitOps', route: '/kubernetes-gitops/', tone: 'teal' },
  { id: 'orchestration', name: 'Orchestration', route: '/orchestration/', tone: 'amber', status: 'In development' },
  { id: 'domain-modeling', name: 'Domain modeling', route: '/domain-modeling/', tone: 'grey', status: 'Planned' },
];

/** The layer a link or route belongs to, matched on its section segment. */
export function layerOf(link) {
  return layers.find((layer) => link.includes(layer.route));
}
