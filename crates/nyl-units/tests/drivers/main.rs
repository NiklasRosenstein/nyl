#[path = "../argocd_stub/mod.rs"]
mod argocd_stub;
#[path = "../publication_world/mod.rs"]
mod publication_world;

mod argocd_readers_test;
mod command_driver_test;
mod direct_reader_test;
mod driver_conformance_test;
#[cfg(feature = "test-kinds")]
mod fake_publication_test;
mod kubernetes_publication_build_test;
mod kubernetes_publication_direct_test;
mod kubernetes_publication_observe_test;
mod kubernetes_publication_observed_values_test;
mod kubernetes_publication_test;
mod terraform_driver_test;
