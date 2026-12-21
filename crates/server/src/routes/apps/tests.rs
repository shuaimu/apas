use super::*;
use crate::routes::{
    cluster_authorization_tests::{add_user, headers, state},
    create_router,
};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message as Frame},
};

#[tokio::test]
async fn apps_reject_missing_suspended_and_device_credentials() {
    let s = state().await;
    let owner = Uuid::new_v4().to_string();
    add_user(&s, &owner, "user", "suspended").await;
    assert!(account(&s, &HeaderMap::new()).await.is_err());
    assert!(account(&s, &headers(&s, &owner)).await.is_err());
    let (token, _) =
        crate::routes::auth::generate_mobile_access_token(&owner, "device", &s.config.auth)
            .unwrap();
    let mut device = HeaderMap::new();
    device.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    assert!(matches!(
        account(&s, &device).await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn apps_bind_to_owner_correlate_replies_and_fail_pending_on_disconnect() {
    let s = state().await;
    let owner = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    for id in [&owner, &other] {
        add_user(&s, id, "user", "active").await;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = create_router(s.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = Uuid::new_v4();
    let connect = || {
        let url = format!("ws://{addr}/ws/apps?name=laptop&host={host}&protocol=1");
        let mut req = url.into_client_request().unwrap();
        req.headers_mut().extend(headers(&s, &owner));
        async move {
            let (mut socket, _) = connect_async(req).await.unwrap();
            let hello: Value =
                serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            socket.send(Frame::Text("ready".into())).await.unwrap();
            assert!(matches!(
                socket.next().await.unwrap().unwrap(),
                Frame::Ping(_)
            ));
            socket.flush().await.unwrap();
            (hello, socket)
        }
    };
    let (hello, mut socket) = connect().await;
    assert_eq!(hello["owner"], owner);
    let c = reqwest::Client::new();
    let base = format!("http://{addr}/projects/apps");
    for (user, count) in [(&owner, 1), (&other, 0)] {
        let reply = c
            .get(&base)
            .headers(headers(&s, user))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(reply.json::<Vec<Value>>().await.unwrap().len(), count);
    }
    let url = format!("{base}/{}", hello["connection"].as_str().unwrap());
    let call = |user: &str, action: &str| {
        c.post(&url)
            .headers(headers(&s, user))
            .json(&json!({"action":action}))
            .send()
    };
    assert_eq!(call(&other, "list").await.unwrap().status(), 404);
    assert_eq!(call(&owner, "shell").await.unwrap().status(), 400);
    assert_eq!(
        c.post(&url)
            .headers(headers(&s, &owner))
            .json(&json!({"action":"save","data":"a".repeat(REQUEST_LIMIT)}))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    let query = tokio::spawn(call(&owner, "list"));
    let frame = timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let call_frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(call_frame["command"]["action"], "list");
    for id in [json!(Uuid::new_v4()), call_frame["id"].clone()] {
        let reply = json!({"id":id,"result":{"ok":id==call_frame["id"]}});
        socket.send(Frame::Text(reply.to_string())).await.unwrap();
    }
    let response = query.await.unwrap().unwrap();
    assert_eq!(response.json::<Value>().await.unwrap(), json!({"ok":true}));
    let pending = tokio::spawn(call(&owner, "create"));
    assert!(matches!(
        socket.next().await.unwrap().unwrap(),
        Frame::Text(_)
    ));
    socket.close(None).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .status(),
        409
    );
    let (replacement, _) = connect().await;
    assert_ne!(replacement["connection"], hello["connection"]);
    assert_eq!(call(&owner, "list").await.unwrap().status(), 404);
    server.abort();
}

#[test]
fn homes_are_unique_and_bounded_per_owner() {
    let registry = Hosts::default();
    let owner = Uuid::new_v4();
    let host = Host {
        host: Uuid::new_v4(),
        connection: Uuid::new_v4(),
        name: "Laptop".into(),
    };
    let (tx, _rx) = mpsc::channel(1);
    assert!(registry.register(owner, host.clone(), tx.clone()));
    let replacement = Host {
        connection: Uuid::new_v4(),
        ..host.clone()
    };
    assert!(!registry.register(owner, replacement.clone(), tx.clone()));
    assert!(registry.register(Uuid::new_v4(), replacement.clone(), tx.clone()));
    registry.unregister(owner, host.connection);
    assert!(!registry.0.contains_key(&owner));
    assert!(registry.register(owner, replacement, tx.clone()));
    for _ in 1..MAX_HOSTS_PER_OWNER {
        let other = Host {
            host: Uuid::new_v4(),
            connection: Uuid::new_v4(),
            name: "Other".into(),
        };
        assert!(registry.register(owner, other, tx.clone()));
    }
    let extra = Host {
        host: Uuid::new_v4(),
        connection: Uuid::new_v4(),
        name: "Overflow".into(),
    };
    assert!(!registry.register(owner, extra, tx));
}
