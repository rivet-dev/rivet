use rivet_error::RivetError;
use serde::{Deserialize, Serialize};

/// Lifecycle errors a host binding surfaces verbatim. `registry.shut_down`
/// is shared with the serverless runtime and lives beside it.
#[derive(RivetError, Debug, Clone, Deserialize, Serialize)]
#[error("registry")]
pub enum HostRegistryError {
	#[error(
		"not_registering",
		"Registry is already serving or shut down.",
		"Registry is already serving or shut down; register and serve before any run mode starts."
	)]
	NotRegistering,

	#[error(
		"wrong_mode",
		"Registry mode conflict.",
		"Registry mode conflict: another run mode is already active."
	)]
	WrongMode,

	#[error(
		"register_busy",
		"Registry registration is busy.",
		"Registry register was called concurrently with serve or shutdown."
	)]
	RegisterBusy,

	#[error(
		"metadata_unavailable",
		"Registry metadata is not available.",
		"Registry metadata is not available until the registry has started."
	)]
	MetadataUnavailable,
}
