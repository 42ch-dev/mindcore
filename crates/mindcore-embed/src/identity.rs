//! Canonical shared embedding identity: the four fields that partition stored vectors.
//!
//! No host application name belongs in an identity. Two consumers that embed under the
//! same provider, model, model version and dimension must produce the same identity so they
//! share one SQLite vector partition.

use mindcore_spi::EmbeddingIdentity;
use thiserror::Error;

/// The model version used when a caller omits one.
pub const DEFAULT_MODEL_VERSION: &str = "1";

/// Built-in provider presets whose canonical ids are shared across consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ProviderPreset {
    /// OpenAI's hosted embeddings API.
    OpenAi,
    /// A local Ollama runtime.
    Ollama,
    /// A local LM Studio runtime.
    LmStudio,
    /// SiliconFlow's OpenAI-compatible embeddings API.
    SiliconFlow,
    /// Voyage AI's embeddings API.
    Voyage,
    /// Any other OpenAI-compatible endpoint.
    #[default]
    OpenAiCompat,
}

impl ProviderPreset {
    /// The canonical provider id stored in an [`EmbeddingIdentity`].
    pub fn provider_id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Ollama => "ollama",
            Self::LmStudio => "lm-studio",
            Self::SiliconFlow => "siliconflow",
            Self::Voyage => "voyage",
            Self::OpenAiCompat => "openai-compat",
        }
    }

    /// Parses a canonical provider id back to its preset.
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim() {
            "openai" => Some(Self::OpenAi),
            "ollama" => Some(Self::Ollama),
            "lm-studio" => Some(Self::LmStudio),
            "siliconflow" => Some(Self::SiliconFlow),
            "voyage" => Some(Self::Voyage),
            "openai-compat" => Some(Self::OpenAiCompat),
            _ => None,
        }
    }
}

/// Why a canonical embedding identity could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IdentityError {
    /// The provider id was empty or carried control characters.
    #[error("embedding provider id is empty or invalid")]
    InvalidProvider,
    /// The model id was empty or carried control characters.
    #[error("embedding model id is empty or invalid")]
    InvalidModel,
    /// The model version was empty or carried control characters.
    #[error("embedding model version is empty or invalid")]
    InvalidModelVersion,
    /// The declared dimension was zero.
    #[error("embedding dimension must be positive")]
    ZeroDimension,
}

/// Builds the canonical identity for a built-in provider preset.
pub fn identity_for(
    preset: ProviderPreset,
    model_id: &str,
    model_version: &str,
    dim: usize,
) -> Result<EmbeddingIdentity, IdentityError> {
    identity_for_provider(preset.provider_id(), model_id, model_version, dim)
}

/// Builds the canonical identity for an explicit provider id or preset id.
///
/// Provider, model and version are trimmed; empty values, control characters and a zero
/// dimension are refused so only a real serving identity can partition vectors.
pub fn identity_for_provider(
    provider_id: &str,
    model_id: &str,
    model_version: &str,
    dim: usize,
) -> Result<EmbeddingIdentity, IdentityError> {
    let provider_id = validate_field(provider_id, IdentityError::InvalidProvider)?;
    let model_id = validate_field(model_id, IdentityError::InvalidModel)?;
    let model_version = validate_field(model_version, IdentityError::InvalidModelVersion)?;
    if dim == 0 {
        return Err(IdentityError::ZeroDimension);
    }
    Ok(EmbeddingIdentity {
        provider_id,
        model_id,
        model_version,
        dim,
    })
}

fn validate_field(value: &str, error: IdentityError) -> Result<String, IdentityError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(error);
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_map_to_canonical_provider_ids() {
        let expected = [
            (ProviderPreset::OpenAi, "openai"),
            (ProviderPreset::Ollama, "ollama"),
            (ProviderPreset::LmStudio, "lm-studio"),
            (ProviderPreset::SiliconFlow, "siliconflow"),
            (ProviderPreset::Voyage, "voyage"),
            (ProviderPreset::OpenAiCompat, "openai-compat"),
        ];
        for (preset, id) in expected {
            assert_eq!(preset.provider_id(), id);
            assert_eq!(ProviderPreset::from_id(id), Some(preset));
            let identity = identity_for(preset, "nomic-embed-text", "1", 768).expect("identity");
            assert_eq!(identity.provider_id, id);
            assert_eq!(identity.model_id, "nomic-embed-text");
            assert_eq!(identity.model_version, "1");
            assert_eq!(identity.dim, 768);
        }
        assert_eq!(ProviderPreset::from_id("unknown"), None);
    }

    #[test]
    fn identity_is_deterministic_and_host_app_free() {
        let first = identity_for(
            ProviderPreset::OpenAiCompat,
            " nomic-embed-text ",
            " 2 ",
            384,
        )
        .expect("identity");
        let second =
            identity_for_provider("openai-compat", "nomic-embed-text", "2", 384).expect("identity");
        assert_eq!(first, second);
        assert_eq!(first.provider_id, "openai-compat");
        assert!(!first.provider_id.contains("viewer"));
        assert_eq!(first.model_version, "2");
    }

    #[test]
    fn empty_or_invalid_fields_and_zero_dimension_are_refused() {
        assert_eq!(
            identity_for(ProviderPreset::OpenAi, "m", "1", 0),
            Err(IdentityError::ZeroDimension)
        );
        assert_eq!(
            identity_for_provider("  ", "m", "1", 8),
            Err(IdentityError::InvalidProvider)
        );
        assert_eq!(
            identity_for_provider("openai", "", "1", 8),
            Err(IdentityError::InvalidModel)
        );
        assert_eq!(
            identity_for_provider("openai", "m", "  ", 8),
            Err(IdentityError::InvalidModelVersion)
        );
        assert_eq!(
            identity_for_provider("openai", "m\nx", "1", 8),
            Err(IdentityError::InvalidModel)
        );
    }
}
