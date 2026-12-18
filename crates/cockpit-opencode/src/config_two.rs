//! `OPENCODE_CONFIG_CONTENT` for OpenCode 2, in its own setting names. OpenCode 2 also reads
//! OpenCode 1's names and applies them before its own, so an owner's inline configuration in
//! either form keeps working beside these.

use std::path::Path;

use cockpit_provider_api::ProviderError;
use serde_json::{Map, Value, json};

use crate::{Bridge, MCP_SERVER_NAME, config_refusal};

/// Adds to `config`, the owner's: the bridge's plugin folder and MCP server, the
/// `instruction_skills` folder, a rule denying the model each of `hidden_skills`, and the
/// session's compaction buffer. Refused when a list or table it joins has another shape, or
/// an [`MCP_SERVER_NAME`] server is already there.
pub(crate) fn join(
    config: &mut Map<String, Value>,
    bridge: Option<&Bridge>,
    instruction_skills: Option<&Path>,
    hidden_skills: &[String],
    compaction_buffer: Option<Value>,
) -> Result<(), ProviderError> {
    if let Some(bridge) = bridge {
        list(config, "plugins")?.push(bridge.plugin_dir.to_string_lossy().into());
        let mcp = table(config, "mcp")?;
        // OpenCode 1's place for a server, which OpenCode 2 still reads.
        let is_taken = mcp.contains_key(MCP_SERVER_NAME);
        let servers = table(mcp, "servers")?;
        if is_taken || servers.contains_key(MCP_SERVER_NAME) {
            return Err(config_refusal(&format!(
                "already has a `{MCP_SERVER_NAME}` MCP server"
            )));
        }
        servers.insert(
            MCP_SERVER_NAME.to_owned(),
            json!({
                "type": "local",
                "command": [bridge.cockpit_program.to_string_lossy(), "mcp"],
                // Its tools stay callable by name, as the launch brief names them.
                "codemode": false,
            }),
        );
    }
    if let Some(folder) = instruction_skills {
        // OpenCode 1's `skills` is a table with `paths`; only one form can be set.
        let folders = match config.get_mut("skills") {
            Some(Value::Object(skills)) => list(skills, "paths")?,
            _ => list(config, "skills")?,
        };
        folders.push(folder.to_string_lossy().into());
    }
    if !hidden_skills.is_empty() {
        // The last matching rule decides, so these come after the owner's.
        let rules = list(config, "permissions")?;
        rules.extend(
            hidden_skills
                .iter()
                .map(|name| json!({ "action": "skill", "resource": name, "effect": "deny" })),
        );
    }
    if let Some(buffer) = compaction_buffer {
        table(config, "compaction")?.insert("buffer".to_owned(), buffer);
    }
    Ok(())
}

fn list<'config>(
    config: &'config mut Map<String, Value>,
    name: &str,
) -> Result<&'config mut Vec<Value>, ProviderError> {
    config
        .entry(name)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| config_refusal(&format!("has a `{name}` that is not a list")))
}

fn table<'config>(
    config: &'config mut Map<String, Value>,
    name: &str,
) -> Result<&'config mut Map<String, Value>, ProviderError> {
    config
        .entry(name)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| config_refusal(&format!("has a `{name}` that is not an object")))
}
