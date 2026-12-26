//! A small stand-in for an ntfy server, with the parts the app uses.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, put};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

pub struct Relay {
    base: String,
    log: Mutex<Vec<Value>>,
    files: Mutex<HashMap<String, Bytes>>,
    live: broadcast::Sender<Value>,
    /// How long a large file takes to download, in milliseconds.
    slow: AtomicU64,
}

impl Relay {
    /// Starts on the given port, or on a free one for port 0. Returns its address.
    pub async fn start(port: u16) -> (Arc<Self>, String) {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let relay = Arc::new(Self {
            base: base.clone(),
            log: Mutex::default(),
            files: Mutex::default(),
            live: broadcast::Sender::new(1000),
            slow: AtomicU64::new(0),
        });
        let routes = Router::new()
            .route("/{topic}", put(publish))
            .route("/{topic}/json", get(subscribe))
            .route("/file/{id}", get(file))
            .layer(DefaultBodyLimit::max(2_097_152))
            .with_state(relay.clone());
        tokio::spawn(async move { axum::serve(listener, routes).await });
        (relay, base)
    }

    #[allow(dead_code)]
    pub fn slow_down(&self, milliseconds: u64) {
        self.slow.store(milliseconds, Ordering::Relaxed);
    }

    /// Everything the relay operator could see, as one text.
    #[allow(dead_code)]
    pub fn everything(&self) -> String {
        let files: String = self.files.lock().unwrap().values().map(|file| String::from_utf8_lossy(file).into_owned()).collect();
        format!("{:?}{files}", self.log.lock().unwrap())
    }
}

async fn publish(State(relay): State<Arc<Relay>>, Path(topic): Path<String>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let mut log = relay.log.lock().unwrap();
    let id = format!("m{}", log.len());
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let mut event = json!({ "id": id, "time": time, "event": "message", "topic": topic });
    if headers.contains_key("filename") {
        event["message"] = "You received a file: m.bin".into();
        event["attachment"] = json!({ "name": "m.bin", "size": body.len(), "url": format!("{}file/{id}", relay.base) });
        relay.files.lock().unwrap().insert(id, body);
    } else {
        assert!(body.len() <= 4096, "ntfy would turn this into an attachment");
        event["message"] = String::from_utf8(body.to_vec()).unwrap().into();
    }
    log.push(event.clone());
    let _ = relay.live.send(event);
    StatusCode::OK
}

async fn subscribe(State(relay): State<Arc<Relay>>, Path(topic): Path<String>, Query(query): Query<HashMap<String, String>>) -> Body {
    let (past, live) = {
        let log = relay.log.lock().unwrap();
        let start = log.iter().position(|event| event["id"] == query["since"].as_str()).map_or(0, |at| at + 1);
        (log[start..].to_vec(), relay.live.subscribe())
    };
    let live = stream::unfold(live, |mut live| async move { live.recv().await.ok().map(|event| (event, live)) });
    let open = json!({ "id": "o", "time": 0, "event": "open", "topic": topic });
    let events = stream::iter([open].into_iter().chain(past)).chain(live);
    let mine = events.filter(move |event| std::future::ready(event["topic"] == topic.as_str()));
    Body::from_stream(mine.map(|event| Ok::<_, std::convert::Infallible>(format!("{event}\n"))))
}

async fn file(State(relay): State<Arc<Relay>>, Path(id): Path<String>) -> Result<Bytes, StatusCode> {
    let found = relay.files.lock().unwrap().get(&id).cloned().ok_or(StatusCode::NOT_FOUND)?;
    if found.len() > 100_000 {
        tokio::time::sleep(Duration::from_millis(relay.slow.load(Ordering::Relaxed))).await;
    }
    Ok(found)
}
