//! BotSitter server: the handwritten side of the Hydra-generated surfaces.
//!
//! The generated CLI, HTTP, MCP and TypeScript artifacts live under
//! `generated/`. Every surface funnels into [`execute_operation`], so a
//! transport cannot grow a second dispatch implementation.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{http::StatusCode, response::IntoResponse, Router};
use botsitter_core::{normalize_name, valid_idempotency_key, FolderList, TopicList};
use botsitter_store::{Store, StoreError, WriteMeta, WriteOutcome};
use clap::Parser;
use serde_json::{Map, Value};

pub mod generated {
    include!("../../../generated/http.rs");
}
pub mod generated_cli {
    include!("../../../generated/cli.rs");
}

/// Generated MCP tool manifest.
pub const GENERATED_MCP_JSON: &str = include_str!("../../../generated/mcp.json");

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    store: Arc<Mutex<Store>>,
}

impl AppState {
    /// Open the SQLite store at `path`.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be opened.
    pub fn open(path: impl AsRef<std::path::Path>) -> anyhow::Result<Self> {
        Ok(Self {
            store: Arc::new(Mutex::new(Store::open(path)?)),
        })
    }

    /// Open an in-memory store.
    ///
    /// # Errors
    ///
    /// Returns an error when the in-memory store cannot be opened.
    pub fn in_memory() -> anyhow::Result<Self> {
        Ok(Self {
            store: Arc::new(Mutex::new(Store::open_in_memory()?)),
        })
    }

    fn store(&self) -> Result<std::sync::MutexGuard<'_, Store>, OperationError> {
        self.store
            .lock()
            .map_err(|_| internal("store lock poisoned"))
    }
}

/// Typed operation error carrying the contract error envelope.
#[derive(Debug)]
pub struct OperationError {
    /// HTTP status used by the HTTP surface.
    pub status: StatusCode,
    /// Stable machine-readable contract code.
    pub code: &'static str,
    /// Human-readable message used on all surfaces.
    pub message: String,
    /// Request field at fault, when one field is to blame.
    pub field: Option<&'static str>,
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OperationError {}

fn validation(field: &'static str, message: impl Into<String>) -> OperationError {
    OperationError {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        code: "validation_failed",
        message: message.into(),
        field: Some(field),
    }
}

fn not_found(entity: &'static str) -> OperationError {
    OperationError {
        status: StatusCode::NOT_FOUND,
        code: "not_found",
        message: format!("{entity} not found"),
        field: None,
    }
}

fn builtin_immutable() -> OperationError {
    OperationError {
        status: StatusCode::CONFLICT,
        code: "builtin_topic_immutable",
        message: "the built-in everything topic cannot be renamed, moved or archived".to_owned(),
        field: None,
    }
}

fn idempotency_key_reused() -> OperationError {
    OperationError {
        status: StatusCode::CONFLICT,
        code: "idempotency_key_reused",
        message: "idempotency_key was already used with a different request".to_owned(),
        field: Some("idempotency_key"),
    }
}

fn internal(message: impl Into<String>) -> OperationError {
    OperationError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "internal",
        message: message.into(),
        field: None,
    }
}

fn store_error(error: StoreError) -> OperationError {
    match error {
        StoreError::Sqlite(error) => internal(format!("sqlite: {error}")),
        StoreError::Json(error) => internal(format!("json: {error}")),
        StoreError::NotFound(entity) => not_found(entity),
        StoreError::BuiltinTopicImmutable => builtin_immutable(),
        StoreError::ValidationFailed { field, message } => validation(field, message),
        StoreError::IdempotencyKeyReused => idempotency_key_reused(),
    }
}

fn json<T: serde::Serialize>(value: T) -> Result<Value, OperationError> {
    serde_json::to_value(value)
        .map_err(|error| internal(format!("cannot serialize response: {error}")))
}

/// Timestamp the contract uses for rows and change records.
fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn body_object(
    input: &generated::GeneratedOperationInput,
) -> Result<&Map<String, Value>, OperationError> {
    input
        .body
        .as_object()
        .ok_or_else(|| internal("operation body must be a JSON object"))
}

fn required_body_string<'a>(
    body: &'a Map<String, Value>,
    field: &'static str,
) -> Result<&'a str, OperationError> {
    match body.get(field) {
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(validation(field, format!("{field} must be a string"))),
        None => Err(validation(field, format!("{field} is required"))),
    }
}

fn required_body_bool(
    body: &Map<String, Value>,
    field: &'static str,
) -> Result<bool, OperationError> {
    match body.get(field) {
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(validation(field, format!("{field} must be a boolean"))),
        None => Err(validation(field, format!("{field} is required"))),
    }
}

fn folder_id_value(
    body: &Map<String, Value>,
    field: &'static str,
) -> Result<Option<String>, OperationError> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(validation(
            field,
            format!("{field} must be a uuid string or null"),
        )),
    }
}

fn required_folder_id(body: &Map<String, Value>) -> Result<Option<String>, OperationError> {
    if !body.contains_key("folder_id") {
        return Err(validation("folder_id", "folder_id is required"));
    }
    folder_id_value(body, "folder_id")
}

fn required_string_array(
    body: &Map<String, Value>,
    field: &'static str,
) -> Result<Vec<String>, OperationError> {
    let Some(value) = body.get(field) else {
        return Err(validation(field, format!("{field} is required")));
    };
    let Some(items) = value.as_array() else {
        return Err(validation(
            field,
            format!("{field} must be an array of strings"),
        ));
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| validation(field, format!("{field} must contain only strings")))
        })
        .collect()
}

fn required_path<'a>(
    input: &'a generated::GeneratedOperationInput,
    name: &'static str,
) -> Result<&'a str, OperationError> {
    input
        .path
        .get(name)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| internal(format!("missing path parameter: {name}")))
}

fn write_meta(
    operation: &'static str,
    body: &Map<String, Value>,
    canonical_body: Map<String, Value>,
    path: &BTreeMap<String, String>,
) -> Result<WriteMeta, OperationError> {
    let key = required_body_string(body, "idempotency_key")?;
    if !valid_idempotency_key(key) {
        return Err(validation(
            "idempotency_key",
            "idempotency_key must be 1-128 visible ASCII characters",
        ));
    }
    let canonical_request = serde_json::json!({
        "operation": operation,
        "path": path,
        "body": Value::Object(canonical_body),
    })
    .to_string();
    Ok(WriteMeta {
        operation,
        idempotency_key: key.to_owned(),
        canonical_request,
        occurred_at: now(),
    })
}

fn write_outcome<T: serde::Serialize>(outcome: WriteOutcome<T>) -> Result<Value, OperationError> {
    match outcome {
        WriteOutcome::Done(value) => json(value),
        WriteOutcome::Replayed(value) => Ok(value),
    }
}

/// The single dispatch every generated surface funnels through.
///
/// # Errors
///
/// Returns [`OperationError`] for invalid inputs, missing entities, contract
/// conflicts or store failures.
pub async fn execute_operation(
    state: &AppState,
    operation: &str,
    input: generated::GeneratedOperationInput,
) -> Result<Value, OperationError> {
    match operation {
        "botsitter_info" => {
            let store = state.store()?;
            store.check().map_err(store_error)?;
            json(botsitter_core::BotsitterInfo::current(env!(
                "CARGO_PKG_VERSION"
            )))
        }
        "folder_list" => {
            let store = state.store()?;
            let folders = store.folder_list().map_err(store_error)?;
            json(FolderList { folders })
        }
        "folder_create" => {
            let body = body_object(&input)?;
            let name = normalize_name(required_body_string(body, "name")?)
                .map_err(|message| validation("name", message))?;
            let mut canonical = Map::new();
            canonical.insert("name".to_owned(), Value::String(name.clone()));
            let meta = write_meta("folder_create", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store.folder_create(meta, &name).map_err(store_error)?;
            write_outcome(outcome)
        }
        "folder_rename" => {
            let folder_id = required_path(&input, "folder_id")?.to_owned();
            let body = body_object(&input)?;
            let name = normalize_name(required_body_string(body, "name")?)
                .map_err(|message| validation("name", message))?;
            let mut canonical = Map::new();
            canonical.insert("name".to_owned(), Value::String(name.clone()));
            let meta = write_meta("folder_rename", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store
                .folder_rename(meta, &folder_id, &name)
                .map_err(store_error)?;
            write_outcome(outcome)
        }
        "folder_reorder" => {
            let body = body_object(&input)?;
            let folder_ids = required_string_array(body, "folder_ids")?;
            let mut canonical = Map::new();
            canonical.insert(
                "folder_ids".to_owned(),
                Value::Array(
                    folder_ids
                        .iter()
                        .map(|id| Value::String(id.clone()))
                        .collect(),
                ),
            );
            let meta = write_meta("folder_reorder", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store
                .folder_reorder(meta, &folder_ids)
                .map_err(store_error)?;
            write_outcome(outcome)
        }
        "folder_delete" => {
            let folder_id = required_path(&input, "folder_id")?.to_owned();
            let body = body_object(&input)?;
            let meta = write_meta("folder_delete", body, Map::new(), &input.path)?;
            let mut store = state.store()?;
            let outcome = store.folder_delete(meta, &folder_id).map_err(store_error)?;
            write_outcome(outcome)
        }
        "topic_list" => {
            let archived = match input.query.get("archived").map(String::as_str) {
                None | Some("false") => false,
                Some("true") => true,
                Some(_) => {
                    return Err(validation("archived", "archived must be true or false"));
                }
            };
            let store = state.store()?;
            let topics = store.topic_list(archived).map_err(store_error)?;
            json(TopicList { topics })
        }
        "topic_get" => {
            let topic_id = required_path(&input, "topic_id")?.to_owned();
            let store = state.store()?;
            let topic = store.topic_get(&topic_id).map_err(store_error)?;
            json(topic)
        }
        "topic_create" => {
            let body = body_object(&input)?;
            let name = normalize_name(required_body_string(body, "name")?)
                .map_err(|message| validation("name", message))?;
            let folder_id = folder_id_value(body, "folder_id")?;
            let mut canonical = Map::new();
            canonical.insert("name".to_owned(), Value::String(name.clone()));
            canonical.insert(
                "folder_id".to_owned(),
                folder_id.clone().map_or(Value::Null, Value::String),
            );
            let meta = write_meta("topic_create", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store
                .topic_create(meta, &name, folder_id)
                .map_err(store_error)?;
            write_outcome(outcome)
        }
        "topic_rename" => {
            let topic_id = required_path(&input, "topic_id")?.to_owned();
            let body = body_object(&input)?;
            let name = normalize_name(required_body_string(body, "name")?)
                .map_err(|message| validation("name", message))?;
            let mut canonical = Map::new();
            canonical.insert("name".to_owned(), Value::String(name.clone()));
            let meta = write_meta("topic_rename", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store
                .topic_rename(meta, &topic_id, &name)
                .map_err(store_error)?;
            write_outcome(outcome)
        }
        "topic_move" => {
            let topic_id = required_path(&input, "topic_id")?.to_owned();
            let body = body_object(&input)?;
            let folder_id = required_folder_id(body)?;
            let mut canonical = Map::new();
            canonical.insert(
                "folder_id".to_owned(),
                folder_id.clone().map_or(Value::Null, Value::String),
            );
            let meta = write_meta("topic_move", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store
                .topic_move(meta, &topic_id, folder_id)
                .map_err(store_error)?;
            write_outcome(outcome)
        }
        "topic_archive" => {
            let topic_id = required_path(&input, "topic_id")?.to_owned();
            let body = body_object(&input)?;
            let archived = required_body_bool(body, "archived")?;
            let mut canonical = Map::new();
            canonical.insert("archived".to_owned(), Value::Bool(archived));
            let meta = write_meta("topic_archive", body, canonical, &input.path)?;
            let mut store = state.store()?;
            let outcome = store
                .topic_archive(meta, &topic_id, archived)
                .map_err(store_error)?;
            write_outcome(outcome)
        }
        other => Err(internal(format!("unknown operation: {other}"))),
    }
}

/// HTTP adapter: run the operation and map typed errors to the contract
/// error envelope.
pub async fn execute_operation_http(
    state: &AppState,
    operation: &str,
    input: generated::GeneratedOperationInput,
) -> axum::response::Response {
    match execute_operation(state, operation, input).await {
        Ok(value) => axum::Json(value).into_response(),
        Err(error) => {
            let mut body = Map::new();
            body.insert("code".to_owned(), Value::String(error.code.to_owned()));
            body.insert("message".to_owned(), Value::String(error.message));
            if let Some(field) = error.field {
                body.insert("field".to_owned(), Value::String(field.to_owned()));
            }
            body.insert("details".to_owned(), Value::Null);
            (
                error.status,
                axum::Json(serde_json::json!({ "error": body })),
            )
                .into_response()
        }
    }
}

/// Extract the generated parameter-location table used by both MCP transports.
#[must_use]
pub fn mcp_locations(tools: &Value) -> Value {
    tools
        .get("locations")
        .and_then(|locations| locations.get("tools"))
        .cloned()
        .unwrap_or_else(|| tools.get("locations").cloned().unwrap_or(Value::Null))
}

/// Adapt a generated MCP tool call to the one BotSitter dispatcher.
///
/// # Errors
///
/// Returns the operation error message for unknown tools or dispatch failures.
pub async fn dispatch_mcp_tool(
    state: &AppState,
    locations: &Value,
    name: String,
    args: Value,
) -> Result<Value, String> {
    let Some(args) = args.as_object() else {
        return Err("tool arguments must be an object".to_owned());
    };
    let mut path = BTreeMap::new();
    let mut query = BTreeMap::new();
    let mut body_map = Map::new();
    let op_locations = locations
        .as_object()
        .and_then(|object| object.get(&name))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, location) in &op_locations {
        let value = args.get(key).cloned().unwrap_or(Value::Null);
        match location.as_str().unwrap_or("body") {
            "path" => {
                path.insert(key.clone(), value.as_str().unwrap_or_default().to_owned());
            }
            "query" => {
                query.insert(key.clone(), value.to_string().trim_matches('"').to_owned());
            }
            _ => {
                body_map.insert(key.clone(), value);
            }
        }
    }
    let body = if body_map.is_empty() {
        Value::Null
    } else {
        Value::Object(body_map)
    };
    execute_operation(
        state,
        &name,
        generated::GeneratedOperationInput { path, query, body },
    )
    .await
    .map_err(|error| error.message)
}

/// Build the MCP-over-HTTP router without binding a listener.
///
/// # Errors
///
/// Returns an error when the generated manifest cannot configure the runtime.
pub fn mcp_http_router(state: AppState) -> anyhow::Result<Router> {
    let tools: Value = serde_json::from_str(GENERATED_MCP_JSON)?;
    let locations = mcp_locations(&tools);
    let config = hydra_mcp_http::ServerConfig::new(
        "botsitter",
        env!("CARGO_PKG_VERSION"),
        tools,
        hydra_mcp_http::OriginPolicy::RejectPresented,
    );
    let runtime = hydra_mcp_http::router(config, move |name, args| {
        let state = state.clone();
        let locations = locations.clone();
        async move { dispatch_mcp_tool(&state, &locations, name, args).await }
    })
    .map_err(|error| anyhow::anyhow!("mcp HTTP configuration error: {error}"))?;
    Ok(Router::new().nest("/mcp", runtime))
}

/// Build the full HTTP router: generated API plus `/mcp` on the same router.
///
/// # Errors
///
/// Returns an error when the MCP runtime cannot be configured.
pub fn http_router(state: AppState) -> anyhow::Result<Router> {
    let api = generated::generated_router().with_state(state.clone());
    let mcp = mcp_http_router(state)?;
    Ok(api.merge(mcp))
}

/// CLI entry: parse args and dispatch through the same operation path.
///
/// # Errors
///
/// Returns an error on invalid arguments, store failure or dispatch failure.
pub async fn run_cli() -> anyhow::Result<()> {
    #[derive(Parser)]
    #[command(name = "botsitter")]
    struct Cli {
        #[command(subcommand)]
        command: generated_cli::GeneratedCommand,
    }

    let cli = Cli::parse();
    let operation = cli.command.operation_name();
    let params = cli.command.parameters_json();
    let manifest: Value = serde_json::from_str(GENERATED_MCP_JSON)?;
    let locations = manifest["locations"][operation]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("missing generated parameter locations for {operation}"))?;
    let mut path = BTreeMap::new();
    let mut query = BTreeMap::new();
    let mut body = Map::new();
    for (key, location) in locations {
        let param = params.get(key).cloned().unwrap_or(Value::Null);
        match location.as_str() {
            Some("path") => {
                path.insert(key.clone(), param.as_str().unwrap_or_default().to_owned());
            }
            Some("query" | "body") if !param.is_null() => {
                if location == "query" {
                    query.insert(key.clone(), param.to_string().trim_matches('"').to_owned());
                } else {
                    body.insert(key.clone(), param);
                }
            }
            Some("query" | "body") => {}
            _ => anyhow::bail!("invalid generated parameter location for {key}"),
        }
    }
    let db = std::env::var("BOTSITTER_DB").unwrap_or_else(|_| "botsitter.db".into());
    let state = AppState::open(db)?;
    let value = execute_operation(
        &state,
        operation,
        generated::GeneratedOperationInput {
            path,
            query,
            body: Value::Object(body),
        },
    )
    .await?;
    println!("{value}");
    Ok(())
}

/// HTTP entry: serve the generated API and `/mcp` on one loopback listener.
///
/// # Errors
///
/// Returns an error when the store cannot be opened or the listener cannot bind.
pub async fn run_http() -> anyhow::Result<()> {
    let db = std::env::var("BOTSITTER_DB").unwrap_or_else(|_| "botsitter.db".into());
    let addr = std::env::var("BOTSITTER_ADDR").unwrap_or_else(|_| "127.0.0.1:8943".into());
    let state = AppState::open(db)?;
    let app = http_router(state)?;
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("listening on http://{addr} (mcp at /mcp)");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    const MCP_VERSION: &str = "2026-07-28";

    fn mcp_request(method: &str, name: Option<&str>) -> Request<Body> {
        let params = if method == "tools/call" {
            json!({
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": MCP_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                },
                "name": name.unwrap_or_default(),
                "arguments": {}
            })
        } else {
            json!({
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": MCP_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            })
        };
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        });
        let mut builder = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", MCP_VERSION)
            .header("mcp-method", method);
        if let Some(name) = name {
            builder = builder.header("mcp-name", name);
        }
        builder
            .body(Body::from(body.to_string()))
            .expect("MCP request")
    }

    async fn body_json(response: axum::response::Response) -> Value {
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        serde_json::from_slice(&bytes).expect("JSON response")
    }

    async fn call(state: &AppState, operation: &str, body: Value) -> Result<Value, OperationError> {
        execute_operation(
            state,
            operation,
            generated::GeneratedOperationInput {
                path: BTreeMap::new(),
                query: BTreeMap::new(),
                body,
            },
        )
        .await
    }

    async fn call_path(
        state: &AppState,
        operation: &str,
        name: &str,
        id: &str,
        body: Value,
    ) -> Result<Value, OperationError> {
        let mut path = BTreeMap::new();
        path.insert(name.to_owned(), id.to_owned());
        execute_operation(
            state,
            operation,
            generated::GeneratedOperationInput {
                path,
                query: BTreeMap::new(),
                body,
            },
        )
        .await
    }

    #[tokio::test]
    async fn dispatcher_answers_botsitter_info() {
        let state = AppState::in_memory().expect("state");
        let value = execute_operation(
            &state,
            "botsitter_info",
            generated::GeneratedOperationInput::default(),
        )
        .await
        .expect("info");
        assert_eq!(value["name"], "botsitter");
        assert_eq!(value["laws"], 8);
        assert_eq!(value["outgoing_network_calls"], false);
    }

    #[tokio::test]
    async fn http_surface_answers_info() {
        let app = http_router(AppState::in_memory().expect("state")).expect("router");
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/info")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let value = body_json(response).await;
        assert_eq!(value["name"], "botsitter");
        assert_eq!(value["storage"], "sqlite");
    }

    #[tokio::test]
    async fn mcp_surface_lists_and_calls_botsitter_info() {
        let app = http_router(AppState::in_memory().expect("state")).expect("router");

        let list = app
            .clone()
            .oneshot(mcp_request("tools/list", None))
            .await
            .expect("tools/list");
        assert_eq!(list.status(), StatusCode::OK);
        let list = body_json(list).await;
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert!(tools.iter().any(|tool| tool["name"] == "botsitter_info"));
        assert!(tools.iter().any(|tool| tool["name"] == "topic_list"));

        let call = app
            .oneshot(mcp_request("tools/call", Some("botsitter_info")))
            .await
            .expect("tools/call");
        assert_eq!(call.status(), StatusCode::OK);
        let call = body_json(call).await;
        assert_eq!(call["result"]["structuredContent"]["name"], "botsitter");
        assert_eq!(
            call["result"]["structuredContent"]["outgoing_network_calls"],
            false
        );
    }

    #[tokio::test]
    async fn everything_lists_first_and_is_immutable() {
        let state = AppState::in_memory().expect("state");
        let topics = call(&state, "topic_list", Value::Null).await.expect("list");
        let first = &topics["topics"][0];
        assert_eq!(first["id"], botsitter_core::EVERYTHING_TOPIC_ID);
        assert_eq!(first["name"], "everything");
        assert!(first["folder_id"].is_null());
        assert!(first["archived_at"].is_null());

        for (operation, body) in [
            (
                "topic_rename",
                json!({"idempotency_key": "k1", "name": "renamed"}),
            ),
            (
                "topic_move",
                json!({"idempotency_key": "k2", "folder_id": null}),
            ),
            (
                "topic_archive",
                json!({"idempotency_key": "k3", "archived": true}),
            ),
        ] {
            let error = call_path(
                &state,
                operation,
                "topic_id",
                botsitter_core::EVERYTHING_TOPIC_ID,
                body,
            )
            .await
            .expect_err("everything is immutable");
            assert_eq!(error.status, StatusCode::CONFLICT);
            assert_eq!(error.code, "builtin_topic_immutable");
        }
    }

    #[tokio::test]
    async fn folder_delete_leaves_its_topics_unfiled() {
        let state = AppState::in_memory().expect("state");
        let folder = call(
            &state,
            "folder_create",
            json!({"idempotency_key": "f1", "name": "Work"}),
        )
        .await
        .expect("folder");
        let folder_id = folder["id"].as_str().expect("folder id").to_owned();
        let topic = call(
            &state,
            "topic_create",
            json!({"idempotency_key": "t1", "name": "Planning", "folder_id": folder_id}),
        )
        .await
        .expect("topic");
        let topic_id = topic["id"].as_str().expect("topic id").to_owned();
        assert_eq!(topic["folder_id"], folder_id);

        call_path(
            &state,
            "folder_delete",
            "folder_id",
            &folder_id,
            json!({"idempotency_key": "f2"}),
        )
        .await
        .expect("delete");

        let reloaded = call_path(&state, "topic_get", "topic_id", &topic_id, Value::Null)
            .await
            .expect("topic after delete");
        assert!(reloaded["folder_id"].is_null());
        let folders = call(&state, "folder_list", Value::Null)
            .await
            .expect("folders");
        assert_eq!(folders["folders"].as_array().expect("array").len(), 0);
    }

    #[tokio::test]
    async fn topic_list_hides_archived_unless_asked() {
        let state = AppState::in_memory().expect("state");
        let topic = call(
            &state,
            "topic_create",
            json!({"idempotency_key": "t1", "name": "Archive me"}),
        )
        .await
        .expect("topic");
        let topic_id = topic["id"].as_str().expect("topic id").to_owned();
        call_path(
            &state,
            "topic_archive",
            "topic_id",
            &topic_id,
            json!({"idempotency_key": "a1", "archived": true}),
        )
        .await
        .expect("archive");

        let visible = call(&state, "topic_list", Value::Null)
            .await
            .expect("visible");
        assert!(visible["topics"]
            .as_array()
            .expect("topics")
            .iter()
            .all(|topic| topic["id"] != topic_id.as_str()));
        let all = execute_operation(
            &state,
            "topic_list",
            generated::GeneratedOperationInput {
                path: BTreeMap::new(),
                query: BTreeMap::from([("archived".to_owned(), "true".to_owned())]),
                body: Value::Null,
            },
        )
        .await
        .expect("all");
        let archived = all["topics"]
            .as_array()
            .expect("topics")
            .iter()
            .find(|topic| topic["id"] == topic_id.as_str())
            .expect("archived topic is listed");
        assert!(archived["archived_at"].is_string());

        call_path(
            &state,
            "topic_archive",
            "topic_id",
            &topic_id,
            json!({"idempotency_key": "a2", "archived": false}),
        )
        .await
        .expect("bring back");
        let visible = call(&state, "topic_list", Value::Null)
            .await
            .expect("visible again");
        assert!(visible["topics"]
            .as_array()
            .expect("topics")
            .iter()
            .any(|topic| topic["id"] == topic_id.as_str()));
    }

    #[tokio::test]
    async fn writes_replay_by_key_and_reject_reuse_with_a_different_request() {
        let state = AppState::in_memory().expect("state");
        let body = json!({"idempotency_key": "same", "name": "Work"});
        let first = call(&state, "folder_create", body.clone())
            .await
            .expect("first");
        let replay = call(&state, "folder_create", body).await.expect("replay");
        assert_eq!(first["id"], replay["id"]);
        let folders = call(&state, "folder_list", Value::Null)
            .await
            .expect("folders");
        assert_eq!(folders["folders"].as_array().expect("folders").len(), 1);

        let error = call(
            &state,
            "folder_create",
            json!({"idempotency_key": "same", "name": "Other"}),
        )
        .await
        .expect_err("key reuse");
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "idempotency_key_reused");
        let folders = call(&state, "folder_list", Value::Null)
            .await
            .expect("folders");
        assert_eq!(folders["folders"].as_array().expect("folders").len(), 1);
    }

    #[tokio::test]
    async fn state_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("botsitter.sqlite");
        let topic_id;
        let folder_id;
        {
            let state = AppState::open(&path).expect("state");
            let folder = call(
                &state,
                "folder_create",
                json!({"idempotency_key": "f1", "name": "Work"}),
            )
            .await
            .expect("folder");
            folder_id = folder["id"].as_str().expect("id").to_owned();
            let topic = call(
                &state,
                "topic_create",
                json!({"idempotency_key": "t1", "name": "Planning", "folder_id": folder_id}),
            )
            .await
            .expect("topic");
            topic_id = topic["id"].as_str().expect("id").to_owned();
        }
        let reopened = AppState::open(&path).expect("reopen");
        let topic = call_path(&reopened, "topic_get", "topic_id", &topic_id, Value::Null)
            .await
            .expect("topic after restart");
        assert_eq!(topic["name"], "Planning");
        let folders = call(&reopened, "folder_list", Value::Null)
            .await
            .expect("folders");
        assert_eq!(folders["folders"].as_array().expect("folders").len(), 1);
        let topics = call(&reopened, "topic_list", Value::Null)
            .await
            .expect("topics");
        assert_eq!(
            topics["topics"]
                .as_array()
                .expect("topics")
                .iter()
                .filter(|topic| topic["id"] == topic_id.as_str())
                .count(),
            1
        );
        let replay = call(
            &reopened,
            "folder_create",
            json!({"idempotency_key": "f1", "name": "Work"}),
        )
        .await
        .expect("durable idempotency record");
        assert_eq!(replay["id"], folder_id);
        let folders = call(&reopened, "folder_list", Value::Null)
            .await
            .expect("folders");
        assert_eq!(folders["folders"].as_array().expect("folders").len(), 1);
    }

    #[tokio::test]
    async fn folder_and_topic_metadata_writes_round_trip() {
        let state = AppState::in_memory().expect("state");
        let first = call(
            &state,
            "folder_create",
            json!({"idempotency_key": "f1", "name": "First"}),
        )
        .await
        .expect("first folder");
        let second = call(
            &state,
            "folder_create",
            json!({"idempotency_key": "f2", "name": "Second"}),
        )
        .await
        .expect("second folder");
        let first_id = first["id"].as_str().expect("id").to_owned();
        let second_id = second["id"].as_str().expect("id").to_owned();

        let reordered = call(
            &state,
            "folder_reorder",
            json!({"idempotency_key": "f3", "folder_ids": [second_id, first_id]}),
        )
        .await
        .expect("reorder");
        assert_eq!(reordered["folders"][0]["name"], "Second");
        assert_eq!(reordered["folders"][0]["order"], 0);

        let renamed = call_path(
            &state,
            "folder_rename",
            "folder_id",
            &first_id,
            json!({"idempotency_key": "f4", "name": "Renamed"}),
        )
        .await
        .expect("rename folder");
        assert_eq!(renamed["name"], "Renamed");

        let topic = call(
            &state,
            "topic_create",
            json!({"idempotency_key": "t1", "name": "Planning"}),
        )
        .await
        .expect("topic");
        let topic_id = topic["id"].as_str().expect("id").to_owned();
        let topic = call_path(
            &state,
            "topic_rename",
            "topic_id",
            &topic_id,
            json!({"idempotency_key": "t2", "name": "Roadmap"}),
        )
        .await
        .expect("rename topic");
        assert_eq!(topic["name"], "Roadmap");
        let topic = call_path(
            &state,
            "topic_move",
            "topic_id",
            &topic_id,
            json!({"idempotency_key": "t3", "folder_id": second_id}),
        )
        .await
        .expect("move topic");
        assert_eq!(topic["folder_id"], second_id);
        let topic = call_path(
            &state,
            "topic_move",
            "topic_id",
            &topic_id,
            json!({"idempotency_key": "t4", "folder_id": null}),
        )
        .await
        .expect("unfile topic");
        assert!(topic["folder_id"].is_null());
    }

    #[tokio::test]
    async fn http_writes_take_a_flat_contract_body_and_errors_use_the_contract_envelope() {
        let state = AppState::in_memory().expect("state");
        let app = http_router(state.clone()).expect("router");

        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/folders")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"idempotency_key": "w1", "name": "Work"}).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(created.status(), StatusCode::OK);
        let folder = body_json(created).await;
        assert_eq!(folder["name"], "Work");
        assert_eq!(folder["order"], 0);

        let rejected = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/topics/{}/archive",
                        botsitter_core::EVERYTHING_TOPIC_ID
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"idempotency_key": "w2", "archived": true}).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let error = body_json(rejected).await;
        assert_eq!(error["error"]["code"], "builtin_topic_immutable");
        assert!(error["error"]["message"].is_string());
        assert_eq!(error["error"]["details"], Value::Null);

        let undeclared = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/folders")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"idempotency_key": "w3", "name": "X", "extra": true}).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(undeclared.status(), StatusCode::BAD_REQUEST);
        let error = body_json(undeclared).await;
        assert_eq!(error["error"], "undeclared input");
    }
}
