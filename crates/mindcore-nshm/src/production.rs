//! The Mind's saved definition: one write when the host finishes setup, one read afterwards.
//!
//! The bounds integration contract §4 assigns to this module are enforced here, before any byte
//! reaches the authority: at most 16 tags and 32 aliases of at most 200 characters each, and a
//! description of at most 2,000 characters. The name's trimmed emptiness, the one-save rule and
//! every refusal they raise stay the authority's.

use mindcore_runtime::minds::{MindProfile, ProfileInput as RuntimeProfileInput};
use mindcore_runtime::{CallerId, MindId, MindStore, minds};
use nsh_core::element::{JsError, JsObject};

use crate::error::{invalid_input, resolve};
use crate::types::validate_text;

/// The most tags one definition may carry.
const MAX_TAGS: usize = 16;
/// The most aliases one definition may carry.
const MAX_ALIASES: usize = 32;
/// The most characters one tag or alias may carry.
const MAX_TERM_CHARS: usize = 200;
/// The most characters one description may carry.
const MAX_DESCRIPTION_CHARS: usize = 2_000;

/// How the host saves one Mind's definition.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct ProfileInput {
    /// The entity's name; not empty after trimming.
    pub name: String,
    /// A few words describing the entity, at most 16.
    pub tags: Vec<String>,
    /// One or two sentences in the user's own words, at most 2,000 characters.
    pub description: Option<String>,
    /// Other ways material refers to the entity, at most 32.
    pub aliases: Vec<String>,
}

/// One saved definition as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct ProfileView {
    /// The entity's name, trimmed by the authority.
    pub name: String,
    /// The descriptive tags the definition carries.
    pub tags: Vec<String>,
    /// The description the definition carries, when it has one.
    pub description: Option<String>,
    /// The other names the definition carries.
    pub aliases: Vec<String>,
    /// The lowercase JCS SHA-256 digest the saved definition binds.
    pub profile_digest: String,
    /// The RFC 3339 instant the authority wrote the definition at.
    pub saved_at: String,
}

impl ProfileInput {
    /// The module's own bounds, refused before the authority reads any field.
    fn validate(&self) -> Result<(), JsError> {
        if self.tags.len() > MAX_TAGS {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a definition carries at most {MAX_TAGS} tags"),
            ));
        }
        if self.aliases.len() > MAX_ALIASES {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a definition carries at most {MAX_ALIASES} aliases"),
            ));
        }
        if self
            .description
            .as_ref()
            .is_some_and(|description| description.chars().count() > MAX_DESCRIPTION_CHARS)
        {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a description carries at most {MAX_DESCRIPTION_CHARS} characters"),
            ));
        }
        if self
            .tags
            .iter()
            .chain(self.aliases.iter())
            .any(|term| term.chars().count() > MAX_TERM_CHARS)
        {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a tag or alias carries at most {MAX_TERM_CHARS} characters"),
            ));
        }
        Ok(())
    }

    /// The authority's own request type.
    fn into_input(self) -> RuntimeProfileInput {
        RuntimeProfileInput {
            name: self.name,
            tags: self.tags,
            description: self.description,
            aliases: self.aliases,
        }
    }
}

impl ProfileView {
    /// The boundary shape of one saved definition.
    fn of(profile: MindProfile) -> Self {
        Self {
            name: profile.name,
            tags: profile.tags,
            description: profile.description,
            aliases: profile.aliases,
            profile_digest: profile.digest,
            saved_at: profile.saved_at,
        }
    }
}

/// Saves one Mind's definition once, under the client's own principal and its live `admin`.
///
/// The same content replays the stored definition; other content is the authority's
/// `IDEMPOTENCY_CONFLICT` with `details.reason = "PROFILE_ALREADY_SAVED"`.
pub(crate) async fn save_profile(
    store: &MindStore,
    caller: &CallerId,
    mind_id: String,
    input: ProfileInput,
) -> Result<ProfileView, JsError> {
    input.validate()?;
    validate_text(&mind_id, "MIND_ID_INVALID", "the Mind id")?;
    let saved = resolve(
        minds::save_profile(store, caller, &MindId::new(mind_id), &input.into_input()).await,
    )?;
    Ok(ProfileView::of(saved))
}

/// One Mind's saved definition, or `None` while its setup is unfinished.
///
/// The read re-admits the handle's own principal through the registry's visibility rule, so a
/// caller without a live grant in the Mind's space reads nothing.
pub(crate) async fn profile(
    store: &MindStore,
    principal_id: &str,
    mind_id: &str,
) -> Result<Option<ProfileView>, JsError> {
    let caller = CallerId::new(principal_id.to_owned());
    let saved = resolve(minds::profile(store, &caller, &MindId::new(mind_id.to_owned())).await)?;
    Ok(saved.map(ProfileView::of))
}
