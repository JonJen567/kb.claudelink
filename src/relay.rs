//! Carries sealed packets through an ntfy server.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use tokio::sync::Semaphore;

use crate::error::{LinkError, Result};

/// ntfy turns bodies over 4096 bytes into attachments.
const INLINE_LIMIT: usize = 3800;
const MAX_DOWNLOAD: usize = 2_200_000;
/// Smaller attachments are long messages, which keep their place in the
/// conversation. Larger ones are files, and messages do not wait for them.
const LONG_MESSAGE: u64 = 100_000;
const DOWNLOADS_AT_ONCE: usize = 3;
/// ntfy sends a keepalive every 45 seconds, so longer silence means a dead line.
const SILENCE: Duration = Duration::from_secs(120);
/// ntfy.sh can send attachments as slowly as 25 kB/s, so a download may take
/// long as long as data keeps coming.
const DOWNLOAD_STALL: Duration = Duration::from_secs(30);
/// The slowest upload that still counts as working, in bytes per second.
const SLOW_UPLOAD: u64 = 20_000;

pub struct Relay {
    http: Client,
    base: Url,
    topic: String,
}

/// Receives what the relay delivers.
pub trait Sink: Send + Sync {
    fn online(&self, online: bool);
    /// `at` is the relay's clock in seconds.
    fn packet(&self, sealed: Option<Vec<u8>>, at: u64) -> impl Future<Output = ()> + Send;
    /// Everything up to `cursor` is handled, so the next connection can start after it.
    fn reached(&self, cursor: String);
}

/// Keeps track of events that are finished in another order than they came.
struct Progress {
    cursor: String,
    open: VecDeque<String>,
    /// Finished events after the cursor. They come again after a reconnect.
    done: HashSet<String>,
}

impl Progress {
    /// Moves the cursor past every event that has nothing unfinished before it.
    fn finish(&mut self, id: String, sink: &impl Sink) {
        self.done.insert(id);
        let mut moved = false;
        while let Some(id) = self.open.pop_front_if(|id| self.done.remove(id)) {
            self.cursor = id;
            moved = true;
        }
        if moved {
            sink.reached(self.cursor.clone());
        }
    }
}

#[derive(Deserialize)]
struct Event {
    id: String,
    time: u64,
    event: String,
    #[serde(default)]
    message: String,
    attachment: Option<Attachment>,
}

#[derive(Deserialize)]
struct Attachment {
    url: String,
    #[serde(default)]
    size: u64,
}

impl Relay {
    pub fn new(base: &str, topic: String) -> anyhow::Result<Self> {
        let http = Client::builder().connect_timeout(Duration::from_secs(15)).build()?;
        Ok(Self { http, base: Url::parse(base)?, topic })
    }

    fn address(&self, path: &str) -> Url {
        self.base.join(path).expect("topic names are valid in a URL")
    }

    pub async fn publish(&self, sealed: Vec<u8>) -> Result<()> {
        let patience = Duration::from_secs(60 + sealed.len() as u64 / SLOW_UPLOAD);
        let request = self.http.put(self.address(&self.topic)).header("Firebase", "no").timeout(patience);
        let text = STANDARD.encode(&sealed);
        let request = if text.len() <= INLINE_LIMIT {
            request.body(text)
        } else {
            request.header("Filename", "m.bin").body(sealed)
        };
        let status = request.send().await.map_err(|_| LinkError::Offline)?.status();
        match status {
            status if status.is_success() => Ok(()),
            StatusCode::TOO_MANY_REQUESTS => Err(LinkError::RelayLimit),
            // One packet always fits, so this is about everything sent lately.
            StatusCode::PAYLOAD_TOO_LARGE => Err(LinkError::RelayFull),
            status => Err(LinkError::Relay(status.as_u16())),
        }
    }

    /// Listens until the surrounding task is stopped, reconnecting as needed.
    pub async fn listen(&self, cursor: String, sink: &impl Sink) {
        let mut progress = Progress { cursor, open: VecDeque::new(), done: HashSet::new() };
        let mut failures = 0;
        loop {
            if self.listen_once(&mut progress, &mut failures, sink).await.is_err() {
                failures += 1;
            }
            sink.online(false);
            tokio::time::sleep(Duration::from_secs((1 << failures.min(5)).min(30))).await;
        }
    }

    async fn listen_once(&self, progress: &mut Progress, failures: &mut u32, sink: &impl Sink) -> anyhow::Result<()> {
        progress.open.clear();
        let mut address = self.address(&format!("{}/json", self.topic));
        address.query_pairs_mut().append_pair("since", &progress.cursor);
        let response = tokio::time::timeout(SILENCE, self.http.get(address).send()).await??.error_for_status()?;
        *failures = 0;
        sink.online(true);

        let turns = Semaphore::new(DOWNLOADS_AT_ONCE);
        let mut downloads = FuturesUnordered::new();
        let mut chunks = response.bytes_stream();
        let mut pending = Vec::new();
        loop {
            let chunk = tokio::select! {
                Some((id, time, sealed)) = downloads.next() => {
                    sink.packet(sealed, time).await;
                    progress.finish(id, sink);
                    continue;
                }
                chunk = tokio::time::timeout(SILENCE, chunks.next()) => chunk?,
            };
            let Some(chunk) = chunk else { return Ok(()) };
            pending.extend_from_slice(&chunk?);
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                let Ok(event) = serde_json::from_slice::<Event>(&line) else { continue };
                if event.event != "message" {
                    continue;
                }
                progress.open.push_back(event.id.clone());
                if progress.done.contains(&event.id) {
                    progress.finish(event.id, sink);
                    continue;
                }
                let sealed = match event.attachment {
                    Some(file) if file.size > LONG_MESSAGE => {
                        let turns = &turns;
                        downloads.push(async move {
                            let _turn = turns.acquire().await;
                            (event.id, event.time, self.download(&file.url).await)
                        });
                        continue;
                    }
                    Some(message) => self.download(&message.url).await,
                    None => STANDARD.decode(&event.message).ok(),
                };
                sink.packet(sealed, event.time).await;
                progress.finish(event.id, sink);
            }
        }
    }

    /// Returns nothing when the attachment is gone, so one lost file cannot block the channel.
    async fn download(&self, address: &str) -> Option<Vec<u8>> {
        let address = Url::parse(address).ok()?;
        if address.origin() != self.base.origin() {
            return None;
        }
        for wait in [1, 2, 4] {
            match self.try_download(&address).await {
                Ok(found) => return found,
                Err(_) => tokio::time::sleep(Duration::from_secs(wait)).await,
            }
        }
        None
    }

    async fn try_download(&self, address: &Url) -> anyhow::Result<Option<Vec<u8>>> {
        let response = tokio::time::timeout(DOWNLOAD_STALL, self.http.get(address.clone()).send()).await??;
        if matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Ok(None);
        }
        let mut chunks = response.error_for_status()?.bytes_stream();
        let mut data = Vec::new();
        while let Some(chunk) = tokio::time::timeout(DOWNLOAD_STALL, chunks.next()).await? {
            data.extend_from_slice(&chunk?);
            if data.len() > MAX_DOWNLOAD {
                return Ok(None);
            }
        }
        Ok(Some(data))
    }
}
