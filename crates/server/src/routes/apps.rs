//! The app host initiates its own outgoing connection. Only the owner's account
//! can reach it. Every HTTP request pins the exact socket the UI selected.
use super::{
    auth::{require_active_claims, Claims},
    mobile_auth::claims_from_headers,
};
use crate::{error::AppError, state::AppState};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, State,
    },
    http::{header, HeaderMap},
    response::Response,
    routing::{get, post},
    Json, Router,
};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::{interval, timeout},
};
use uuid::Uuid;

const REQUEST_LIMIT: usize = 256 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const MAX_PENDING: usize = 12;
const MAX_HOSTS_PER_OWNER: usize = 32;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/ws/apps", get(connect))
        .route("/projects/apps", get(list))
        .route("/projects/apps/:connection", post(request))
        .layer(DefaultBodyLimit::max(REQUEST_LIMIT))
}

#[derive(Deserialize)]
struct Registration {
    host: Uuid,
    name: String,
    protocol: u8,
}

#[derive(Clone, Serialize)]
struct Host {
    host: Uuid,
    name: String,
    connection: Uuid,
}

struct Call {
    command: Value,
    reply: oneshot::Sender<Value>,
}

type Connections = HashMap<Uuid, (Host, mpsc::Sender<Call>)>;

#[derive(Default)]
pub(crate) struct Hosts(DashMap<Uuid, Connections>);

impl Hosts {
    fn register(&self, owner: Uuid, host: Host, tx: mpsc::Sender<Call>) -> bool {
        let mut connections = self.0.entry(owner).or_default();
        connections.retain(|_, (_, sender)| !sender.is_closed());
        if connections.len() >= MAX_HOSTS_PER_OWNER
            || connections
                .values()
                .any(|(other, _)| other.host == host.host)
        {
            return false;
        }
        connections.insert(host.connection, (host, tx));
        true
    }

    fn unregister(&self, owner: Uuid, connection: Uuid) {
        self.0.remove_if_mut(&owner, |_, connections| {
            connections.remove(&connection);
            connections.is_empty()
        });
    }
}

async fn account(state: &AppState, headers: &HeaderMap) -> Result<(Uuid, Claims), AppError> {
    let claims = claims_from_headers(headers, state)?;
    if claims.device_session_id.is_some() || claims.token_kind.is_some() {
        return Err(AppError::Forbidden(
            "Use an APAS account login for Apps".into(),
        ));
    }
    let user = require_active_claims(state, &claims).await?;
    let owner = user
        .id
        .parse()
        .map_err(|_| AppError::AuthError("Invalid account ID".into()))?;
    Ok((owner, claims))
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let (owner, _) = account(&state, &headers).await?;
    let mut hosts = state
        .app_hosts
        .0
        .get(&owner)
        .map(|connections| {
            connections
                .values()
                .filter(|(_, tx)| !tx.is_closed())
                .map(|(host, _)| host.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    hosts.sort_by_key(|h| (h.name.clone(), h.host));
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(hosts)))
}

fn unconfirmed() -> AppError {
    AppError::Conflict(
        "App host did not confirm the request. Refresh the app before trying again.".into(),
    )
}

async fn request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(connection): Path<Uuid>,
    Json(command): Json<Value>,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let (owner, claims) = account(&state, &headers).await?;
    // This is a closed set of app operations. The host independently validates
    // all parameters. Neither side accepts arbitrary URLs, paths or executables.
    if !matches!(
        command.get("action").and_then(Value::as_str),
        Some(
            "list"
                | "get"
                | "create"
                | "change"
                | "edit"
                | "stop"
                | "preview"
                | "save"
                | "restore"
                | "export"
                | "publish"
                | "deploy"
                | "deployment_link"
                | "undeploy"
        )
    ) {
        return Err(AppError::BadRequest("Unknown app action".into()));
    }
    let tx = state
        .app_hosts
        .0
        .get(&owner)
        .and_then(|connections| connections.get(&connection).map(|(_, tx)| tx.clone()))
        .ok_or_else(|| {
            AppError::NotFound("App host offline. Reconnect it and refresh Apps.".into())
        })?;
    let (reply, result) = oneshot::channel();
    tx.try_send(Call { command, reply })
        .map_err(|_| AppError::Conflict("App host is busy or offline. Refresh Apps.".into()))?;
    let value = timeout(Duration::from_secs(40), result)
        .await
        .map_err(|_| unconfirmed())?
        .map_err(|_| unconfirmed())?;
    require_active_claims(&state, &claims).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(value)))
}

async fn connect(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(reg): Query<Registration>,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let (owner, claims) = account(&state, &headers).await?;
    if reg.protocol != 1
        || reg.host.is_nil()
        || reg.name.trim().is_empty()
        || reg.name.len() > 120
        || reg.name.chars().any(char::is_control)
    {
        return Err(AppError::BadRequest(
            "Invalid app host or protocol version".into(),
        ));
    }
    let host = Host {
        host: reg.host,
        name: reg.name,
        connection: Uuid::new_v4(),
    };
    Ok(ws
        .max_frame_size(RESPONSE_LIMIT)
        .max_message_size(RESPONSE_LIMIT)
        .on_upgrade(move |socket| serve(socket, state, owner, claims, host)))
}

#[derive(Deserialize)]
struct Reply {
    id: Uuid,
    result: Value,
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(5), socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn serve(mut socket: WebSocket, state: AppState, owner: Uuid, claims: Claims, host: Host) {
    let connection = host.connection;
    let hello = json!({"owner": owner, "connection": host.connection, "protocol": 1});
    if !send(&mut socket, Message::Text(hello.to_string())).await
        || !matches!(timeout(Duration::from_secs(10), socket.recv()).await,
            Ok(Some(Ok(Message::Text(s)))) if s == "ready")
    {
        return;
    }
    let (tx, mut rx) = mpsc::channel(MAX_PENDING);
    if !state.app_hosts.register(owner, host, tx) {
        let _ = send(&mut socket, Message::Close(None)).await;
        return;
    }
    let mut waiting: HashMap<Uuid, oneshot::Sender<Value>> = HashMap::new();
    let mut tick = interval(Duration::from_secs(15));
    let mut alive = true;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if !alive || chrono::Utc::now().timestamp() >= claims.exp as i64
                    || require_active_claims(&state, &claims).await.is_err()
                    || !send(&mut socket, Message::Ping(vec![])).await {
                    break;
                }
                alive = false;
                waiting.retain(|_, tx| !tx.is_closed());
            }
            Some(call) = rx.recv() => {
                if call.reply.is_closed() || waiting.len() >= MAX_PENDING {
                    continue;
                }
                if chrono::Utc::now().timestamp() >= claims.exp as i64
                    || require_active_claims(&state, &claims).await.is_err() {
                    break;
                }
                let id = Uuid::new_v4();
                let payload = json!({"id": id, "command": call.command});
                if !send(&mut socket, Message::Text(payload.to_string())).await {
                    break;
                }
                waiting.insert(id, call.reply);
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    let Ok(reply) = serde_json::from_str::<Reply>(&text) else { break };
                    if let Some(tx) = waiting.remove(&reply.id) {
                        let _ = tx.send(reply.result);
                    }
                }
                Some(Ok(Message::Pong(_))) => alive = true,
                Some(Ok(Message::Ping(_))) => (),
                _ => break,
            }
        }
    }
    // Dropping this map and the receiver fails every call bound to this socket.
    state.app_hosts.unregister(owner, connection);
}

#[cfg(test)]
mod tests;
