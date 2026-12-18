//! A session's own OpenCode server: every launch starts one, on a loopback port of its own
//! and behind a password of its own (`OpenCode::launch`). Through it Cockpit discovers and
//! invokes OpenCode's native commands, delivers inbox messages without typing into the
//! terminal, picks a model variant for them, and aborts a turn. Paths and bodies follow
//! OpenCode 1.19.5's HTTP API (`/doc` on the server) and OpenCode 2.2.5's, which is under
//! `/api`: there the paths of OpenCode 1 answer 200 with the web page.

use std::fmt;
use std::time::Duration;

pub use cockpit_provider_api::{CommandResult as Invocation, NativeCommand};
use cockpit_provider_api::{ConversationId, LaunchCommand, ProviderError};

use crate::http::{self, Method, Request, Response};
use crate::{Generation, SERVER_USERNAME};

/// How long a request other than a command invocation may take.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(10);

/// The longest piece of an error answer kept in a [`ServerError`].
const ERROR_BODY_MAX_CHARS: usize = 200;

/// The server a launch started: its port and password.
#[derive(Clone, PartialEq, Eq)]
pub struct Server {
    generation: Generation,
    port: u16,
    password: String,
}

impl fmt::Debug for Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Server")
            .field("generation", &self.generation)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

/// The server could not do what was asked; `reason` says why, for the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    pub reason: String,
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for ServerError {}

impl From<ServerError> for ProviderError {
    fn from(error: ServerError) -> Self {
        Self {
            reason: error.reason,
        }
    }
}

impl From<ProviderError> for ServerError {
    fn from(error: ProviderError) -> ServerError {
        ServerError {
            reason: error.reason,
        }
    }
}

impl Server {
    pub fn new(generation: Generation, port: u16, password: String) -> Server {
        Server {
            generation,
            port,
            password,
        }
    }

    /// The server `launch` starts, read back from its words: its `--port` and its
    /// `OPENCODE_PASSWORD` (OpenCode 2) or `OPENCODE_SERVER_PASSWORD`. `None` for a launch that is not OpenCode's.
    pub fn from_launch(launch: &LaunchCommand) -> Option<Server> {
        let hostname = launch
            .arguments
            .windows(2)
            .find(|words| words[0] == "--hostname")?;
        if hostname[1] != crate::SERVER_HOSTNAME {
            return None;
        }
        let port = launch
            .arguments
            .iter()
            .skip_while(|argument| *argument != "--port")
            .nth(1)?
            .to_str()?
            .parse()
            .ok()?;
        let variable = |name: &str| {
            let (_, value) = launch.environment.iter().find(|(key, _)| key == name)?;
            value.to_str()
        };
        let (generation, password) = match variable("OPENCODE_PASSWORD") {
            Some(password) => (Generation::Two, password),
            None if variable("OPENCODE_SERVER_USERNAME") == Some(SERVER_USERNAME) => {
                (Generation::One, variable("OPENCODE_SERVER_PASSWORD")?)
            }
            None => return None,
        };
        if port == 0 || password.is_empty() {
            return None;
        }
        Some(Server::new(generation, port, password.to_owned()))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The version the server reports (`GET /global/health`, `GET /api/info`).
    pub fn health(&self) -> Result<String, ServerError> {
        let path = match self.generation {
            Generation::One => "/global/health",
            Generation::Two => "/api/info",
        };
        let health = self.json(Method::Get, path, None, REQUEST_DEADLINE)?;
        // OpenCode 2 answers 503 until it is ready, so any answer is a healthy one.
        let is_healthy = self.generation == Generation::Two
            || health.get("healthy").and_then(serde_json::Value::as_bool) == Some(true);
        match health.get("version").and_then(serde_json::Value::as_str) {
            Some(version) if is_healthy => Ok(version.to_owned()),
            _ => Err(unexpected(path, &health)),
        }
    }

    /// The native commands OpenCode offers in this session's project (`GET /command`,
    /// `GET /api/command`): its built-in ones, the project's and the owner's, MCP prompts
    /// and, in OpenCode 1, skills. OpenCode 2 names no source.
    pub fn commands(&self) -> Result<Vec<NativeCommand>, ServerError> {
        let path = match self.generation {
            Generation::One => "/command",
            Generation::Two => "/api/command",
        };
        let listed = self.json(Method::Get, path, None, REQUEST_DEADLINE)?;
        let items = match self.generation {
            Generation::One => listed.as_array(),
            Generation::Two => listed.get("data").and_then(serde_json::Value::as_array),
        }
        .ok_or_else(|| unexpected(path, &listed))?;
        items
            .iter()
            .map(|item| {
                let text = |field: &str| {
                    item.get(field)
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                };
                Ok(NativeCommand {
                    name: text("name").ok_or_else(|| unexpected(path, item))?,
                    description: text("description"),
                    source: text("source"),
                })
            })
            .collect()
    }

    /// Runs the native command `command` with `arguments` in `session`, at `variant` when
    /// given (`POST /session/<id>/command`). OpenCode 1 answers once the command's turn ends,
    /// so this blocks up to `deadline`; OpenCode 2 accepts the command at once and names no
    /// message. Running it is not proof of what it did.
    pub fn invoke_command(
        &self,
        session: &ConversationId,
        command: &str,
        arguments: &str,
        variant: Option<&str>,
        deadline: Duration,
    ) -> Result<Invocation, ServerError> {
        if command.is_empty() || command.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ServerError {
                reason: format!("{command:?} is not a command name"),
            });
        }
        let session = session_id(session)?;
        if self.generation == Generation::Two {
            refuse_variant(variant)?;
            let body = serde_json::json!({ "name": command, "text": arguments });
            self.call(
                Method::Post,
                &format!("/api/session/{session}/command"),
                Some(&body),
                deadline,
            )?;
            return Ok(Invocation {
                message: format!("OpenCode accepted /{command}"),
            });
        }
        let mut body = serde_json::json!({ "command": command, "arguments": arguments });
        with_variant(&mut body, variant)?;
        let path = format!("/session/{session}/command");
        let answer = self.json(Method::Post, &path, Some(&body), deadline)?;
        let message = answer
            .pointer("/info/id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| unexpected(&path, &answer))?;
        Ok(Invocation {
            message: message.to_owned(),
        })
    }

    /// Delivers `text` to `session` as the owner's message, at `variant` when given
    /// (`POST /session/<id>/prompt_async`, `POST /api/session/<id>/prompt`). OpenCode accepts
    /// it at once; during a turn the agent reads it at its next step, as a message typed in
    /// the terminal. Acceptance is not completion.
    pub fn deliver(
        &self,
        session: &ConversationId,
        text: &str,
        variant: Option<&str>,
    ) -> Result<(), ServerError> {
        if text.trim().is_empty() {
            return Err(ServerError {
                reason: "an empty message delivers nothing".to_owned(),
            });
        }
        let session = session_id(session)?;
        let (path, body) = match self.generation {
            Generation::One => {
                let mut body = serde_json::json!({ "parts": [{ "type": "text", "text": text }] });
                with_variant(&mut body, variant)?;
                (format!("/session/{session}/prompt_async"), body)
            }
            Generation::Two => {
                refuse_variant(variant)?;
                (
                    format!("/api/session/{session}/prompt"),
                    serde_json::json!({ "text": text, "delivery": "steer" }),
                )
            }
        };
        self.call(Method::Post, &path, Some(&body), REQUEST_DEADLINE)
            .map(drop)
    }

    /// Aborts the turn under way in `session` (`POST /session/<id>/abort`,
    /// `POST /api/session/<id>/interrupt`). OpenCode 2 says when there was none.
    pub fn abort(&self, session: &ConversationId) -> Result<(), ServerError> {
        let session = session_id(session)?;
        let path = match self.generation {
            Generation::One => format!("/session/{session}/abort"),
            Generation::Two => format!("/api/session/{session}/interrupt"),
        };
        let answer = self.json(Method::Post, &path, None, REQUEST_DEADLINE)?;
        let is_aborted = match self.generation {
            Generation::One => &answer,
            Generation::Two => &answer["interrupted"],
        };
        match is_aborted.as_bool() {
            Some(true) => Ok(()),
            Some(false) if self.generation == Generation::Two => Err(ServerError {
                reason: "OpenCode has no turn under way to cancel".to_owned(),
            }),
            _ => Err(unexpected(&path, &answer)),
        }
    }

    /// Where OpenCode 2 is with the conversation `session`
    /// (`GET /api/session/<id>`). At its first start it converts OpenCode 1's conversations
    /// in the background, and one is unknown until then.
    pub(crate) fn conversation(
        &self,
        session: &ConversationId,
    ) -> Result<ConversationState, ServerError> {
        let session_path = format!("/api/session/{}", session_id(session)?);
        let look_up = || {
            let response = self.send(Method::Get, &session_path, None, REQUEST_DEADLINE)?;
            match response.status {
                200 => Ok(ConversationState::Ready),
                503 => Ok(ConversationState::Pending(serde_json::Value::Null)),
                404 => Ok(ConversationState::Unknown),
                _ => Err(self.refusal(&session_path, &response)),
            }
        };
        let state = look_up()?;
        if state != ConversationState::Unknown {
            return Ok(state);
        }
        let path = "/api/experimental/migration/v1";
        let migration = self.json(Method::Get, path, None, REQUEST_DEADLINE)?;
        match migration.get("status").and_then(serde_json::Value::as_str) {
            Some("required" | "running") => Ok(ConversationState::Pending(migration)),
            // It may have been converted since the first look.
            Some("completed") => look_up(),
            _ => Err(unexpected(path, &migration)),
        }
    }

    /// The variants (provider-specific reasoning efforts) of `provider`'s `model`, sorted
    /// (`GET /config/providers`); none when the model has none. OpenCode 1 only.
    pub fn variants(&self, provider: &str, model: &str) -> Result<Vec<String>, ServerError> {
        if self.generation == Generation::Two {
            return Err(variant_refusal());
        }
        let path = "/config/providers";
        let catalog = self.json(Method::Get, path, None, REQUEST_DEADLINE)?;
        let providers = catalog
            .get("providers")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| unexpected(path, &catalog))?;
        let found = providers
            .iter()
            .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(provider))
            .and_then(|entry| entry.get("models")?.get(model))
            .ok_or_else(|| ServerError {
                reason: format!("OpenCode has no model {provider}/{model}"),
            })?;
        let mut variants: Vec<String> = found
            .get("variants")
            .and_then(serde_json::Value::as_object)
            .map(|variants| variants.keys().cloned().collect())
            .unwrap_or_default();
        variants.sort();
        Ok(variants)
    }

    fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
        deadline: Duration,
    ) -> Result<serde_json::Value, ServerError> {
        let text = self.call(method, path, body, deadline)?;
        serde_json::from_str(&text).map_err(|error| ServerError {
            reason: format!("OpenCode's answer to {path} is not JSON: {error}"),
        })
    }

    /// The body of a successful answer.
    fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
        deadline: Duration,
    ) -> Result<String, ServerError> {
        let response = self.send(method, path, body, deadline)?;
        if (200..=299).contains(&response.status) {
            Ok(response.body)
        } else {
            Err(self.refusal(path, &response))
        }
    }

    fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
        deadline: Duration,
    ) -> Result<Response, ServerError> {
        let body = body.map(serde_json::Value::to_string);
        let request = Request {
            method,
            path,
            body: body.as_deref(),
        };
        http::send(
            self.port,
            SERVER_USERNAME,
            &self.password,
            &request,
            deadline,
        )
        .map_err(|reason| ServerError {
            reason: format!("OpenCode's server on port {}: {reason}", self.port),
        })
    }

    fn refusal(&self, path: &str, response: &Response) -> ServerError {
        let reason = match response.status {
            401 => format!(
                "OpenCode's server on port {} refused the session's password",
                self.port
            ),
            status => format!(
                "OpenCode answered {path} with {status}: {}",
                response
                    .body
                    .chars()
                    .take(ERROR_BODY_MAX_CHARS)
                    .collect::<String>()
            ),
        };
        ServerError { reason }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConversationState {
    Ready,
    /// The server is starting or still converting OpenCode 1's conversations: its own words
    /// on how far it is.
    Pending(serde_json::Value),
    Unknown,
}

/// OpenCode 2 keeps the variant with the session's model, so a message cannot carry one.
fn refuse_variant(variant: Option<&str>) -> Result<(), ServerError> {
    variant.map_or(Ok(()), |_| Err(variant_refusal()))
}

fn variant_refusal() -> ServerError {
    ServerError {
        reason: "OpenCode 2 takes a variant with the session's model, not with a message"
            .to_owned(),
    }
}

/// Adds `variant` to a request body, refusing one OpenCode's schema refuses (`#`) or that
/// is not a plain word.
fn with_variant(body: &mut serde_json::Value, variant: Option<&str>) -> Result<(), ServerError> {
    let Some(variant) = variant else {
        return Ok(());
    };
    let is_plain = !variant.is_empty()
        && variant
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !is_plain {
        return Err(ServerError {
            reason: format!("{variant:?} is not a variant name"),
        });
    }
    body["variant"] = variant.into();
    Ok(())
}

fn unexpected(path: &str, value: &serde_json::Value) -> ServerError {
    let shown: String = value
        .to_string()
        .chars()
        .take(ERROR_BODY_MAX_CHARS)
        .collect();
    ServerError {
        reason: format!("OpenCode's answer to {path} is not what its API sends: {shown}"),
    }
}

/// `id` when it has the form of an OpenCode session id, `ses` then ASCII letters, digits and
/// `_`, so it is safe in a URL path and on OpenCode's command line.
pub(crate) fn session_id(id: &ConversationId) -> Result<ConversationId, ProviderError> {
    let text = id.as_str();
    let is_session = text.starts_with("ses")
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !is_session {
        return Err(ProviderError {
            reason: format!(
                "{text:?} is not an OpenCode session id (`ses` then letters, digits and `_`)"
            ),
        });
    }
    Ok(id.clone())
}
