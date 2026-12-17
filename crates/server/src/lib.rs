#[cfg(test)]
use sqlite_test_init as _;

pub mod change_manifests;
pub mod error;
mod host_display_name;
pub mod issue_embedding;
pub mod middleware;
pub mod outbound;
pub mod remote_mcp;
use execution_host as resource_observation;
mod execution_hosts;

// The live Linux collector intentionally rejects a third concurrent caller.
// Keep independent Web and MCP fixtures from consuming each other's slots.
#[cfg(test)]
static OBSERVATION_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub mod routes;
pub mod startup;

pub type DeploymentImpl = local_deployment::LocalDeployment;

pub mod runtime_payload;

pub(crate) mod provider_usage;

pub(crate) mod bundled_source;
pub(crate) mod repository_read;

pub(crate) mod repository_push;
