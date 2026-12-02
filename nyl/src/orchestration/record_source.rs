//! CLI/session wiring for `nyl_state::record_source`: binds project inventory
//! discovery and Git credentials to [`GitRecordWriter`] and
//! [`BlockSignatures`].

use std::path::PathBuf;
use std::sync::Arc;

use nyl_core::orchestration::ids::CommitId;
use nyl_core::orchestration::ports::{
    BlockSignatureError, Clock, CommitIdentity, PromotionBlockVerifier, RecordWriteError,
};
use nyl_state::record_source::{BlockSignatures, GitRecordWriter};

/// The writer for the Environment `session` works on, committing as
/// `identity` (`None` for a dry run, which only checks), or why it cannot
/// have one: an Environment no file of the project declares, such as a
/// template's instance, has no block to write.
pub fn writer_for(
    session: &super::session::Session,
    identity: Option<CommitIdentity>,
    clock: Arc<dyn Clock>,
) -> Result<GitRecordWriter, RecordWriteError> {
    let name = session.resolved.name.as_str();
    let resource = session
        .inventory
        .get(nyl_render::resources::GitOpsResourceKind::Environment, name)
        .ok_or_else(|| {
            RecordWriteError::Undeclared(format!(
                "Environment {name} is not declared in a file of this project, such as an instance of an EnvironmentTemplate, so there is no document to keep its record in"
            ))
        })?;
    let auth = crate::cli::git_auth::project_git_auth(&session.inventory.project_config.config)
        .map_err(|error| RecordWriteError::Failed(error.to_string()))?;
    let verify = session
        .entry()
        .ok()
        .and_then(|entry| entry.spec.source?.promotion?.verify)
        .map(|verify| {
            session
                .inventory
                .paths()
                .resolve("spec.source.promotion.verify.allowedSigners", &verify.allowed_signers)
                .map_err(|error| RecordWriteError::Failed(error.to_string()))
        })
        .transpose()?;
    Ok(GitRecordWriter {
        git_dir: session.resolved.git_dir.clone(),
        worktree: session.inventory.worktree_root.clone(),
        file: session.inventory.project_root.join(&resource.source_path),
        document_index: resource.document_index,
        document: resource.raw_document.clone(),
        identity,
        clock,
        auth,
        git_env: Vec::new(),
        verify,
    })
}

/// Verifies the signature on the commit that last changed an Environment's
/// `record: source` block, for `source.promotion.verify`
/// ([`PromotionBlockVerifier`]). Every command that resolves an environment
/// on the run path gets it from its session.
pub struct GitBlockVerifier<'a> {
    pub inventory: &'a nyl_render::gitops::GitOpsInventory,
    /// The `.git` directory of the entry clone.
    pub git_dir: PathBuf,
}

impl PromotionBlockVerifier for GitBlockVerifier<'_> {
    fn verify_block(&self, environment: &str, allowed_signers: &str) -> Result<CommitId, BlockSignatureError> {
        let unreadable = BlockSignatureError::Unreadable;
        let resource = self
            .inventory
            .get(nyl_render::resources::GitOpsResourceKind::Environment, environment)
            .ok_or_else(|| {
                unreadable(format!(
                    "Environment {environment} is not declared in a file of this project, so no commit changed its block"
                ))
            })?;
        let signers = self
            .inventory
            .paths()
            .resolve("spec.source.promotion.verify.allowedSigners", allowed_signers)
            .map_err(|error| unreadable(error.to_string()))?;
        if !signers.is_file() {
            return Err(unreadable(format!(
                "the allowed signers file {allowed_signers} does not exist"
            )));
        }
        let signatures = BlockSignatures {
            git_dir: self.git_dir.clone(),
            worktree: self.inventory.worktree_root.clone(),
            git_env: Vec::new(),
        };
        // The allowed signers file is read from the commit too, so an
        // uncommitted or untracked file on the runner cannot widen whom a
        // run trusts.
        signatures.committed(&signers, "the allowed signers file")?;
        signatures.verify(
            &self.inventory.project_root.join(&resource.source_path),
            (resource.document_index, &resource.raw_document),
            &signers,
        )
    }
}
