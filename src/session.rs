//! What the app remembers between starts, and the running connection to a room.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs, net};

use anyhow::{Context, Result};
use claude_link::board::Owner;
use claude_link::crypto::random_hex;
use claude_link::room::Room;
use claude_link::{guide, server};
use eframe::egui;
use serde::{Deserialize, Serialize};
use tokio::runtime::{Builder, Runtime};

const DEFAULT_RELAY: &str = "https://ntfy.sh/";
/// A fixed door number keeps an already pasted prompt working after a restart.
const USUAL_PORT: u16 = 47821;

#[derive(Serialize, Deserialize)]
pub struct Settings {
    pub name: String,
    pub invite: Option<String>,
    peer: String,
    token: String,
}

impl Settings {
    pub fn load(folder: &Path) -> Self {
        fs::read(folder.join("settings.json"))
            .ok()
            .and_then(|saved| serde_json::from_slice(&saved).ok())
            .unwrap_or_else(|| Self {
                name: String::new(),
                invite: None,
                peer: random_hex::<8>(),
                token: random_hex::<24>(),
            })
    }

    pub fn save(&self, folder: &Path) -> Result<()> {
        fs::create_dir_all(folder)?;
        fs::write(folder.join("settings.json"), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

/// The app's own folder in the user's profile.
pub fn home() -> Result<PathBuf> {
    if let Some(folder) = env::var_os("CLAUDE_LINK_HOME") {
        return Ok(folder.into());
    }
    let user = env::home_dir().context("Could not find your user folder")?;
    let data = if cfg!(windows) {
        env::var_os("APPDATA").map_or(user.join("AppData/Roaming"), PathBuf::from)
    } else if cfg!(target_os = "macos") {
        user.join("Library/Application Support")
    } else {
        user.join(".local/share")
    };
    Ok(data.join("Claude Link"))
}

/// An open room. Dropping it closes the connection and Claude's door.
pub struct Session {
    pub room: Arc<Room>,
    pub prompt: String,
    runtime: Option<Runtime>,
}

impl Session {
    pub fn open(folder: &Path, settings: &Settings, invite: &str, context: egui::Context) -> Result<Self> {
        let relay = env::var("CLAUDE_LINK_RELAY").unwrap_or_else(|_| DEFAULT_RELAY.into());
        let me = Owner { peer: settings.peer.clone(), name: settings.name.clone() };
        let room = Room::open(folder, &relay, invite, me, Box::new(move || context.request_repaint()))?;

        let listener = net::TcpListener::bind(("127.0.0.1", USUAL_PORT)).or_else(|_| net::TcpListener::bind(("127.0.0.1", 0)))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();

        let runtime = Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        runtime.spawn(room.clone().run());
        let (served, token) = (room.clone(), settings.token.clone());
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("the listener is ready");
            server::serve(listener, served, &token, guide::guide(port, &token)).await
        });
        Ok(Self { room, prompt: guide::prompt(port, &settings.token), runtime: Some(runtime) })
    }

    pub fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        if let Some(runtime) = &self.runtime {
            runtime.spawn(work);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

/// Removes the conversation, the board and received files from this computer.
pub fn forget_room(folder: &Path) -> Result<()> {
    let room = folder.join("room.json");
    if room.exists() {
        fs::remove_file(room)?;
    }
    let files = folder.join("files");
    if files.exists() {
        fs::remove_dir_all(files)?;
    }
    Ok(())
}
