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
use botsitter_core::BotsitterInfo;
use botsitter_store::Store;
use clap::Parser;
use serde_json::Value;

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
        self.store.lock().map_err(|_| bad("store lock poisoned"))
    }
}

/// Typed operation error carrying an HTTP status so every surface reports the
/// same status/message pair.
#[derive(Debug)]
pub struct OperationError {
    /// HTTP status used by the HTTP surface.
    pub status: StatusCode,
    /// Human-readable message used on all surfaces.
    pub message: String,
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OperationError {}

fn bad(message: impl Into<String>) -> OperationError {
    OperationError {
        status: StatusCode::BAD_REQUEST,
        message: message.into(),
    }
}

fn store_error(error: botsitter_store::StoreError) -> OperationError {
    OperationError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: error.to_string(),
    }
}

/// The single dispatch every generated surface funnels through.
///
/// # Errors
///
/// Returns [`OperationError`] for unknown operations or store failures.
#[allow(clippy::unused_async)]
pub async fn execute_operation(
    state: &AppState,
    operation: &str,
    _input: generated::GeneratedOperationInput,
) -> Result<Value, OperationError> {
    match operation {
        "botsitter_info" => {
            let store = state.store()?;
            store.check().map_err(store_error)?;
            let info = BotsitterInfo::current(env!("CARGO_PKG_VERSION"));
            serde_json::to_value(info)
                .map_err(|error| bad(format!("cannot serialize response: {error}")))
        }
        other => Err(bad(format!("unknown operation: {other}"))),
    }
}

/// HTTP adapter: run the operation and map typed errors to status codes.
pub async fn execute_operation_http(
    state: &AppState,
    operation: &str,
    input: generated::GeneratedOperationInput,
) -> axum::response::Response {
    match execute_operation(state, operation, input).await {
        Ok(value) => axum::Json(value).into_response(),
        Err(error) => (
            error.status,
            axum::Json(serde_json::json!({ "error": error.message })),
        )
            .into_response(),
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
    let mut body_map = serde_json::Map::new();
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
    let mut body = serde_json::Map::new();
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
}
