//! One room: the conversation, the board and the files that two sides share.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::board::{Action, Board, Details, Owner, Task};
use crate::crypto::{Keys, random_hex};
use crate::error::{LinkError, Result};
use crate::relay::{Relay, Sink};

pub const SEND_ALLOWANCE: u32 = 40;
pub const MAX_FILE: usize = 1_000_000;
const MAX_TEXT: usize = 16_000;
const MAX_NAME: usize = 24;
const KEPT_ITEMS: usize = 500;
const KEPT_IDS: usize = 5000;
/// Older greetings come from the relay's history and need no answer.
const FRESH_SECONDS: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Human,
    Claude,
}

/// What travels between the two sides, inside the encryption.
#[derive(Serialize, Deserialize)]
struct Packet {
    id: String,
    peer: String,
    name: String,
    by: By,
    #[serde(flatten)]
    body: Body,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Body {
    Hello { tasks: Vec<Task> },
    Sync { tasks: Vec<Task> },
    Chat { text: String },
    Task { task: Task, action: Action },
    File { file_name: String, note: String, data: String },
}

/// One line of the conversation as this computer keeps it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub seq: u64,
    pub at: u64,
    /// True for things sent from this computer.
    pub own: bool,
    pub by: By,
    pub name: String,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum What {
    Chat { text: String },
    Task { task_id: String, title: String, action: Action },
    File { file_id: String, file_name: String, size: usize, note: String },
    Note { text: String },
}

impl Item {
    pub fn sender(&self) -> String {
        match self.by {
            By::Human => self.name.clone(),
            By::Claude => format!("{}'s Claude", self.name),
        }
    }

    /// The alert Claude sees. It never contains text written by the other side,
    /// apart from their cleaned-up name.
    pub fn alert(&self) -> String {
        let seq = self.seq;
        let sender = if self.own { "your human, in the app".into() } else { self.sender() };
        match &self.what {
            What::Chat { .. } => format!("MESSAGE #{seq} from {sender}"),
            What::Task { task_id, action, .. } => format!("TASK {task_id} {} by {sender}", action.past()),
            What::File { .. } => format!("FILE #{seq} from {sender}"),
            What::Note { text } => format!("NOTE {text}"),
        }
    }

    fn concerns_claude(&self) -> bool {
        !(self.own && self.by == By::Claude)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct State {
    pub items: VecDeque<Item>,
    pub board: Board,
    /// Names of the people on the other side, by peer id.
    pub peers: BTreeMap<String, String>,
    pub sends_left: u32,
    pub paused: bool,
    next_seq: u64,
    delivered: u64,
    cursor: String,
    seen: VecDeque<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            board: Board::default(),
            peers: BTreeMap::new(),
            sends_left: SEND_ALLOWANCE,
            paused: false,
            next_seq: 1,
            delivered: 0,
            cursor: "all".into(),
            seen: VecDeque::new(),
        }
    }
}

impl State {
    fn push(&mut self, own: bool, by: By, name: &str, what: What) {
        self.items.push_back(Item { seq: self.next_seq, at: now(), own, by, name: name.to_owned(), what });
        self.next_seq += 1;
        if self.items.len() > KEPT_ITEMS {
            self.items.pop_front();
        }
    }

    fn note(&mut self, name: &str, text: String) {
        self.push(true, By::Human, name, What::Note { text });
    }

    /// Returns false when the packet was already handled.
    fn remember(&mut self, id: &str) -> bool {
        if self.seen.iter().any(|seen| seen == id) {
            return false;
        }
        self.seen.push_back(id.to_owned());
        if self.seen.len() > KEPT_IDS {
            self.seen.pop_front();
        }
        true
    }
}

type Repaint = Box<dyn Fn() + Send + Sync>;

pub struct Room {
    pub me: Owner,
    keys: Keys,
    relay: Relay,
    folder: PathBuf,
    state: Mutex<State>,
    online: AtomicBool,
    listeners: AtomicUsize,
    changed: watch::Sender<()>,
    repaint: Repaint,
}

impl Room {
    pub fn open(folder: &Path, relay: &str, invite: &str, me: Owner, repaint: Repaint) -> anyhow::Result<Arc<Self>> {
        let keys = Keys::from_invite(invite)?;
        fs::create_dir_all(folder.join("files"))?;
        let state = fs::read(folder.join("room.json"))
            .ok()
            .and_then(|saved| serde_json::from_slice(&saved).ok())
            .unwrap_or_default();
        Ok(Arc::new(Self {
            relay: Relay::new(relay, keys.topic.clone())?,
            me: Owner { name: clean_name(&me.name), ..me },
            keys,
            folder: folder.to_owned(),
            state: Mutex::new(state),
            online: AtomicBool::new(false),
            listeners: AtomicUsize::new(0),
            changed: watch::Sender::new(()),
            repaint,
        }))
    }

    /// Stays connected until the surrounding task is stopped.
    pub async fn run(self: Arc<Self>) {
        let cursor = self.state().cursor.clone();
        tokio::join!(self.relay.listen(cursor, &*self), self.greet());
    }

    async fn greet(&self) {
        loop {
            let tasks = self.state().board.all();
            if self.is_online() && self.send(By::Human, Body::Hello { tasks }).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no code panics while holding the room")
    }

    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let result = {
            let mut state = self.state();
            let result = change(&mut state);
            self.save(&state);
            result
        };
        self.announce();
        result
    }

    fn announce(&self) {
        self.changed.send_replace(());
        (self.repaint)();
    }

    fn save(&self, state: &State) {
        let draft = self.folder.join("room.json.new");
        let saved = serde_json::to_vec(state)
            .map_err(anyhow::Error::from)
            .and_then(|json| Ok(fs::write(&draft, json)?))
            .and_then(|()| Ok(fs::rename(&draft, self.folder.join("room.json"))?));
        if let Err(error) = saved {
            eprintln!("Could not save the room: {error}");
        }
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    pub fn claude_is_listening(&self) -> bool {
        self.listeners.load(Ordering::Relaxed) > 0
    }

    // Sending

    async fn send(&self, by: By, body: Body) -> Result<()> {
        let id = random_hex::<16>();
        self.update(|state| {
            if by == By::Claude {
                if state.paused {
                    return Err(LinkError::Paused);
                }
                state.sends_left = state.sends_left.checked_sub(1).ok_or(LinkError::NoBudget)?;
            }
            state.remember(&id);
            Ok(())
        })?;
        let packet = Packet { id, peer: self.me.peer.clone(), name: self.me.name.clone(), by, body };
        let json = serde_json::to_vec(&packet).expect("packets are plain data");
        let result = self.relay.publish(self.keys.seal(&json)).await;
        if result.is_err() && by == By::Claude {
            self.update(|state| state.sends_left += 1);
        }
        result
    }

    pub async fn say(&self, by: By, text: &str) -> Result<()> {
        let text = text.trim();
        if text.is_empty() {
            return Err(LinkError::Invalid("The message is empty.".into()));
        }
        if text.len() > MAX_TEXT {
            return Err(LinkError::Invalid("The message is over 16000 bytes. Send it as a file.".into()));
        }
        self.send(by, Body::Chat { text: text.into() }).await?;
        self.update(|state| state.push(true, by, &self.me.name, What::Chat { text: text.into() }));
        Ok(())
    }

    pub async fn send_file(&self, by: By, file_name: &str, note: &str, data: &[u8]) -> Result<()> {
        if data.len() > MAX_FILE {
            return Err(LinkError::TooLarge);
        }
        let file_name = clean_file_name(file_name);
        let note: String = note.chars().take(500).collect();
        let body = Body::File { file_name: file_name.clone(), note: note.clone(), data: STANDARD.encode(data) };
        self.send(by, body).await?;
        let what = What::File { file_id: String::new(), file_name, size: data.len(), note };
        self.update(|state| state.push(true, by, &self.me.name, what));
        Ok(())
    }

    pub async fn add_task(&self, by: By, details: Details) -> Result<Task> {
        let task = self.state().board.draft(&self.me, details)?;
        self.publish_task(by, task, Action::Add).await
    }

    pub async fn change_task(&self, by: By, id: &str, action: Action, details: Details) -> Result<Task> {
        let task = self.state().board.change(id, action, &self.me, by == By::Human, details)?;
        self.publish_task(by, task, action).await
    }

    async fn publish_task(&self, by: By, task: Task, action: Action) -> Result<Task> {
        self.send(by, Body::Task { task: task.clone(), action }).await?;
        self.update(|state| {
            if !state.board.merge(task.clone()) {
                return Err(LinkError::Conflict("The other side changed that task first. Read the board again.".into()));
            }
            let what = What::Task { task_id: task.id.clone(), title: task.title.clone(), action };
            state.push(true, by, &self.me.name, what);
            Ok(task)
        })
    }

    // Controls for the human

    pub fn set_paused(&self, paused: bool) {
        self.update(|state| {
            state.paused = paused;
            let what = if paused { "paused" } else { "resumed" };
            state.note(&self.me.name, format!("{} {what} this side's Claude.", self.me.name));
        });
    }

    pub fn allow_more(&self) {
        self.update(|state| {
            state.sends_left += SEND_ALLOWANCE;
            state.note(&self.me.name, format!("{} allowed {SEND_ALLOWANCE} more sends.", self.me.name));
        });
    }

    // Receiving

    async fn receive(&self, sealed: Option<Vec<u8>>, at: u64) {
        let Some(sealed) = sealed else {
            self.update(|state| state.note(&self.me.name, "A message or file expired before it got here.".into()));
            return;
        };
        let Some(packet) = self.keys.open(&sealed).and_then(|json| serde_json::from_slice::<Packet>(&json).ok()) else {
            return;
        };
        if packet.peer == self.me.peer || !self.state().remember(&packet.id) {
            return;
        }
        let name = clean_name(&packet.name);
        let is_fresh_hello = matches!(packet.body, Body::Hello { .. }) && now().abs_diff(at) < FRESH_SECONDS;
        let what = self.accept(packet.body);
        self.update(|state| {
            if state.peers.insert(packet.peer, name.clone()).is_none() {
                state.note(&self.me.name, format!("{name} joined."));
            }
            if let Some(what) = what {
                state.push(false, packet.by, &name, what);
            }
        });
        if is_fresh_hello {
            let tasks = self.state().board.all();
            // If this fails, the two boards still meet at the next greeting.
            let _ = self.send(By::Human, Body::Sync { tasks }).await;
        }
    }

    /// Stores what a packet carries and returns what to show, if anything.
    fn accept(&self, body: Body) -> Option<What> {
        match body {
            Body::Hello { tasks } | Body::Sync { tasks } => {
                let mut state = self.state();
                for task in tasks {
                    state.board.merge(task);
                }
                None
            }
            Body::Chat { text } => Some(What::Chat { text: cut(text, MAX_TEXT) }),
            Body::Task { task, action } => {
                let (task_id, title) = (task.id.clone(), task.title.clone());
                self.state().board.merge(task).then_some(What::Task { task_id, title, action })
            }
            Body::File { file_name, note, data } => {
                let data = STANDARD.decode(data).ok().filter(|data| data.len() <= MAX_FILE)?;
                let file_id = random_hex::<16>();
                fs::write(self.file_path(&file_id), &data).ok()?;
                let note = note.chars().take(500).collect();
                Some(What::File { file_id, file_name: clean_file_name(&file_name), size: data.len(), note })
            }
        }
    }

    fn file_path(&self, file_id: &str) -> PathBuf {
        self.folder.join("files").join(file_id)
    }

    pub fn read_file(&self, file_id: &str) -> Result<Vec<u8>> {
        let is_id = file_id.len() == 32 && file_id.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_id {
            return Err(LinkError::NotFound);
        }
        fs::read(self.file_path(file_id)).map_err(|_| LinkError::NotFound)
    }

    // Alerts for Claude

    pub fn listen(self: &Arc<Self>) -> Alerts {
        self.listeners.fetch_add(1, Ordering::Relaxed);
        (self.repaint)();
        Alerts { changed: self.changed.subscribe(), room: self.clone() }
    }

    fn take_alerts(&self) -> Vec<String> {
        let mut state = self.state();
        let delivered = state.delivered;
        let alerts: Vec<String> = state
            .items
            .iter()
            .filter(|item| item.seq > delivered && item.concerns_claude())
            .map(Item::alert)
            .collect();
        state.delivered = state.next_seq - 1;
        if !alerts.is_empty() {
            self.save(&state);
        }
        alerts
    }
}

impl Sink for Room {
    fn online(&self, online: bool) {
        self.online.store(online, Ordering::Relaxed);
        self.announce();
    }

    async fn packet(&self, sealed: Option<Vec<u8>>, at: u64, cursor: String) {
        self.receive(sealed, at).await;
        self.update(|state| state.cursor = cursor);
    }
}

/// A stream of alerts. While one exists, the app shows that Claude is listening.
pub struct Alerts {
    room: Arc<Room>,
    changed: watch::Receiver<()>,
}

impl Alerts {
    pub async fn next(&mut self) -> Vec<String> {
        loop {
            self.changed.mark_unchanged();
            let alerts = self.room.take_alerts();
            if !alerts.is_empty() {
                return alerts;
            }
            // The room outlives its alerts, so the sender is never gone.
            let _ = self.changed.changed().await;
        }
    }
}

impl Drop for Alerts {
    fn drop(&mut self) {
        self.room.listeners.fetch_sub(1, Ordering::Relaxed);
        (self.room.repaint)();
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

/// Names appear in alerts, so they hold only letters, digits, spaces, `-` and `_`.
pub fn clean_name(name: &str) -> String {
    let kept: String = name.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).take(MAX_NAME).collect();
    match kept.trim() {
        "" => "Someone".into(),
        name => name.into(),
    }
}

fn clean_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let kept: String = last.chars().filter(|c| !c.is_control() && !r#"<>:"|?*"#.contains(*c)).take(100).collect();
    match kept.trim_matches([' ', '.']) {
        "" => "file".into(),
        name => name.into(),
    }
}

fn cut(mut text: String, limit: usize) -> String {
    text.truncate(text.floor_char_boundary(limit));
    text
}
