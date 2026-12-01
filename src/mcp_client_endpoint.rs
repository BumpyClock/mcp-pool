use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use super::McpClient;
use crate::config::ServerDef;
use crate::mcp_protocol::{Era, ProtocolPreference};
use crate::server_config::{ConfiguredServer, PROTOCOL_HINT};

#[path = "pool_identity.rs"]
mod identity;
pub(crate) use identity::pool_name;

/// Credentials and identity are resolved once; reconnects reuse the same pool view.
pub(crate) struct PreparedEndpoint {
    name: String,
    definition: ServerDef,
    hint: Option<ProtocolHint>,
}

impl PreparedEndpoint {
    pub(crate) async fn prepare(server: &ConfiguredServer, no_oauth: bool) -> Result<Self> {
        let definition = crate::oauth::prepare(server, no_oauth).await?;
        let name = pool_name(server, &definition)?;
        let hint = (!server.ephemeral
            && definition.protocol_version == ProtocolPreference::Auto
            && definition.transport_kind() != "sse"
            && server
                .raw
                .get(PROTOCOL_HINT)
                .is_none_or(|hint| hint == "legacy"))
        .then(|| {
            let mut entry = server.raw.clone();
            let legacy_first = entry
                .as_object_mut()
                .and_then(|fields| fields.remove(PROTOCOL_HINT))
                .is_some();
            ProtocolHint {
                legacy_first: AtomicBool::new(legacy_first),
                source: server.source.clone(),
                name: server.name.clone(),
                entry,
            }
        });
        Ok(Self {
            name,
            definition,
            hint,
        })
    }

    pub(crate) fn timeout_ms(&self) -> Option<u64> {
        self.definition.timeout_ms
    }

    /// Preparation precedes this budget. Callers may wrap both in a total budget.
    pub(crate) async fn connect(&self, deadline: Duration) -> Result<McpClient> {
        let legacy_first = self
            .hint
            .as_ref()
            .is_some_and(|hint| hint.legacy_first.load(Ordering::Relaxed));
        let client =
            McpClient::connect(&self.name, &self.definition, deadline, legacy_first).await?;
        if let (Some(hint), Some(info)) = (&self.hint, client.connection_info()) {
            let legacy = info.era == Era::Legacy;
            if legacy != hint.legacy_first.swap(legacy, Ordering::Relaxed)
                && let Err(error) = hint.save(legacy).await
            {
                crate::mcp_cli::context::warning(&format!(
                    "Connected to {:?}, but could not save its protocol hint: {error}",
                    hint.name
                ));
            }
        }
        Ok(client)
    }
}

struct ProtocolHint {
    legacy_first: AtomicBool,
    source: PathBuf,
    name: String,
    entry: Value,
}

impl ProtocolHint {
    async fn save(&self, legacy: bool) -> Result<()> {
        use crate::config_commands::write::{WritePolicy, write_checked_mutation};
        write_checked_mutation(
            &self.source,
            WritePolicy::ProtocolHint(&self.name),
            |document| {
                if let Some(entry) = document
                    .get_mut("mcpServers")
                    .and_then(|servers| servers.get_mut(&self.name))
                    && crate::server_config::matches_saved_entry(entry, &self.entry)
                    && let Some(fields) = entry.as_object_mut()
                {
                    if legacy {
                        fields.insert(PROTOCOL_HINT.into(), Value::from("legacy"));
                    } else {
                        fields.remove(PROTOCOL_HINT);
                    }
                }
                Ok(())
            },
            |_| async { Ok(()) },
        )
        .await
    }
}
