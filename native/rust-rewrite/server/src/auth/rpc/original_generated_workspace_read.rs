//! Exact generated-only workspace reads supported by the original browser startup.
use serde_json::Value;

use super::{
    original_generated_favicon::GeneratedFaviconRequest,
    original_generated_optional_config::GeneratedOptionalConfigRequest,
    original_generated_vcs_refs::GeneratedVcsRefsRequest,
};

pub(in crate::auth) enum GeneratedWorkspaceRead {
    OptionalConfig(GeneratedOptionalConfigRequest),
    VcsRefs(GeneratedVcsRefsRequest),
    MissingFavicon(GeneratedFaviconRequest),
}

impl GeneratedWorkspaceRead {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if let Some(request) = GeneratedOptionalConfigRequest::decode(raw) {
            return Some(Self::OptionalConfig(request));
        }
        if let Some(request) = GeneratedVcsRefsRequest::decode(raw) {
            return Some(Self::VcsRefs(request));
        }
        GeneratedFaviconRequest::decode(raw).map(Self::MissingFavicon)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        match self {
            Self::OptionalConfig(request) => request.id(),
            Self::VcsRefs(request) => request.id(),
            Self::MissingFavicon(request) => request.id(),
        }
    }

    pub(in crate::auth) fn workspace_exit(
        &self,
        workspace: &str,
        favicon: impl FnOnce(&GeneratedFaviconRequest) -> Option<Value>,
    ) -> Option<Value> {
        match self {
            Self::OptionalConfig(request) => request.missing_exit(workspace),
            Self::VcsRefs(request) => request.nonrepo_exit(workspace),
            Self::MissingFavicon(request) => favicon(request),
        }
    }
}
