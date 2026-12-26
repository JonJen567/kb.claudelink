//! One room: the conversation, the board and the files that two sides share.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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

pub const SEND_ALLOWANCE: u32 = 100;
pub const MAX_FILE: usize = 10_000_000;
/// Files up to this size travel in one packet, which every version can read.
const WHOLE_FILE: usize = 1_000_000;
/// Larger files travel in parts, because ntfy.sh takes at most 2 MiB at a time.
const PART: usize = 2_000_000;
/// The relay drops files after 3 hours, so older parts never become a whole file.
const PART_LIFE: Duration = Duration::from_secs(6 * 60 * 60);
/// Which packets this version can read. 2 added files in parts.
const FORMAT: u32 = 2;
const MAX_TEXT: usize = 16_000;
const MAX_NAME: usize = 24;
const MAX_OPTIONS: usize = 4;
const MAX_OPTION: usize = 40;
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

/// What travels between the two sides, inside the encryption. The bytes of a
/// file part follow after a line break.
#[derive(Serialize, Deserialize)]
struct Packet {
    id: String,
    peer: String,
    name: String,
    by: By,
    #[serde(default)]
    format: u32,
    #[serde(flatten)]
    body: Body,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Body {
    Hello { tasks: Vec<Task> },
    Sync { tasks: Vec<Task> },
    Chat {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<Question>,
        /// The id of the question that this answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<String>,
    },
    Task { task: Task, action: Action },
    File { file_name: String, note: String, data: String },
    Part(Part),
}

/// Makes the people in the room see one button per option.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub options: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Part {
    /// The same for all parts of one file.
    transfer: String,
    index: usize,
    /// Of the whole file.
    size: usize,
    file_name: String,
    note: String,
}

impl Part {
    fn count(&self) -> usize {
        self.size.div_ceil(PART)
    }

    fn length(&self, index: usize) -> usize {
        PART.min(self.size - index * PART)
    }

    fn is_sound(&self, data: &[u8]) -> bool {
        is_id(&self.transfer) && self.size <= MAX_FILE && self.index < self.count() && data.len() == self.length(self.index)
    }
}

/// One line of the conversation as this computer keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    Chat {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<Question>,
        /// The number of the question that this answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_to: Option<u64>,
        /// The people named with `@name`. Empty means everyone.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        to: Vec<String>,
    },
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
            What::Chat { question: Some(_), .. } => format!("QUESTION #{seq} from {sender}, for the people in the room"),
            What::Chat { answer_to: Some(question), .. } => format!("ANSWER #{seq} from {sender} to question #{question}"),
            What::Chat { to, .. } if !to.is_empty() => format!("MESSAGE #{seq} from {sender}, to you by name"),
            What::Chat { .. } => format!("MESSAGE #{seq} from {sender}"),
            What::Task { task_id, action, .. } => format!("TASK {task_id} {} by {sender}", action.past()),
            What::File { .. } => format!("FILE #{seq} from {sender}"),
            What::Note { text } => format!("NOTE {text}"),
        }
    }

    /// Whether the message is for everyone or names this person.
    pub fn is_for(&self, name: &str) -> bool {
        match &self.what {
            What::Chat { to, .. } => to.is_empty() || to.iter().any(|named| named == name),
            _ => true,
        }
    }

    fn is_from_own_claude(&self) -> bool {
        self.own && self.by == By::Claude
    }
}

/// Fields that a saved room lacks get their default, so rooms survive an update.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub items: VecDeque<Item>,
    pub board: Board,
    /// Names of the people on the other side, by peer id.
    pub peers: BTreeMap<String, String>,
    pub sends_left: u32,
    pub paused: bool,
    /// Files on their way, with what to show about them.
    #[serde(skip)]
    pub moving: BTreeMap<String, String>,
    /// Questions whose answer is being sent.
    #[serde(skip)]
    answering: BTreeSet<u64>,
    /// Which packets the other sides can read, by peer id.
    formats: BTreeMap<String, u32>,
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
            moving: BTreeMap::new(),
            answering: BTreeSet::new(),
            formats: BTreeMap::new(),
            next_seq: 1,
            delivered: 0,
            cursor: "all".into(),
            seen: VecDeque::new(),
        }
    }
}

impl State {
    /// Returns the number of the new item.
    fn push(&mut self, own: bool, by: By, name: &str, what: What) -> u64 {
        let seq = self.next_seq;
        self.items.push_back(Item { seq, at: now(), own, by, name: name.to_owned(), what });
        self.next_seq += 1;
        if self.items.len() > KEPT_ITEMS {
            self.items.pop_front();
        }
        seq
    }

    /// What others wrote after an item, as seen from this side's Claude.
    fn written_after(&self, seq: u64) -> Vec<Item> {
        let is_writing = |item: &&Item| matches!(item.what, What::Chat { .. } | What::File { .. });
        self.items.iter().filter(|item| item.seq > seq && !item.is_from_own_claude()).filter(is_writing).cloned().collect()
    }

    /// Questions that the person on this side has answered.
    pub fn answered(&self) -> BTreeSet<u64> {
        let given = self.items.iter().filter(|item| item.own).filter_map(|item| match item.what {
            What::Chat { answer_to, .. } => answer_to,
            _ => None,
        });
        given.chain(self.answering.iter().copied()).collect()
    }

    fn question(&self, seq: u64) -> Option<&Question> {
        self.items.iter().find(|item| item.seq == seq).and_then(|item| match &item.what {
            What::Chat { question, .. } => question.as_ref(),
            _ => None,
        })
    }

    /// The people in the room that a text names with `@name`.
    fn named(&self, me: &str, text: &str) -> Vec<String> {
        named(text, self.peers.values().map(String::as_str).chain([me]))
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
        drop_old_parts(&folder.join("files"));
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
            if self.is_online() && self.send(By::Human, None, Body::Hello { tasks }).await.is_ok() {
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

    /// Takes one send from Claude's allowance. `read` is the last item that Claude
    /// has read: if somebody wrote after it, nothing may be sent.
    fn spend(&self, by: By, read: Option<u64>) -> Result<()> {
        if by == By::Human {
            return Ok(());
        }
        self.update(|state| {
            if state.paused {
                return Err(LinkError::Paused);
            }
            let unread = read.map(|read| state.written_after(read)).unwrap_or_default();
            if !unread.is_empty() {
                return Err(LinkError::Unread(unread));
            }
            state.sends_left = state.sends_left.checked_sub(1).ok_or(LinkError::NoBudget)?;
            Ok(())
        })
    }

    fn refund(&self, by: By) {
        if by == By::Claude {
            self.update(|state| state.sends_left += 1);
        }
    }

    async fn send(&self, by: By, read: Option<u64>, body: Body) -> Result<()> {
        self.spend(by, read)?;
        let result = self.relay.publish(self.pack(by, body, &[])).await;
        if result.is_err() {
            self.refund(by);
        }
        result
    }

    fn pack(&self, by: By, body: Body, data: &[u8]) -> Vec<u8> {
        let id = random_hex::<16>();
        self.state().remember(&id);
        let packet = Packet { id, peer: self.me.peer.clone(), name: self.me.name.clone(), by, format: FORMAT, body };
        let mut plain = serde_json::to_vec(&packet).expect("packets are plain data");
        if !data.is_empty() {
            plain.push(b'\n');
            plain.extend_from_slice(data);
        }
        self.keys.seal(&plain)
    }

    /// Returns the number of the message.
    pub async fn say(&self, by: By, text: &str, read: Option<u64>) -> Result<u64> {
        self.chat(by, text, read, None, None).await
    }

    /// Asks the people in the room something they can answer with one click.
    pub async fn ask(&self, text: &str, options: Vec<String>, read: Option<u64>) -> Result<u64> {
        let given = options.len();
        let options = clean_options(options);
        if options.len() != given || options.len() < 2 {
            let why = format!("Give 2 to {MAX_OPTIONS} different options of at most {MAX_OPTION} characters each.");
            return Err(LinkError::Invalid(why));
        }
        let question = Question { id: random_hex::<16>(), options };
        self.chat(By::Claude, text, read, Some(question), None).await
    }

    /// One click by the person on this side.
    pub async fn answer(&self, seq: u64, option: &str) -> Result<()> {
        let question = {
            let mut state = self.state();
            let question = state.question(seq).cloned().ok_or(LinkError::NotFound)?;
            if state.answered().contains(&seq) {
                return Err(LinkError::Conflict("You already answered that.".into()));
            }
            state.answering.insert(seq);
            question.id
        };
        (self.repaint)();
        let result = self.chat(By::Human, option, None, None, Some((seq, question))).await;
        self.state().answering.remove(&seq);
        (self.repaint)();
        result.map(drop)
    }

    async fn chat(&self, by: By, text: &str, read: Option<u64>, question: Option<Question>, answer: Option<(u64, String)>) -> Result<u64> {
        let text = text.trim();
        if text.is_empty() {
            return Err(LinkError::Invalid("The message is empty.".into()));
        }
        if text.len() > MAX_TEXT {
            return Err(LinkError::Invalid("The message is over 16000 bytes. Send it as a file.".into()));
        }
        let (answer_to, answers) = answer.unzip();
        self.send(by, read, Body::Chat { text: text.into(), question: question.clone(), answers }).await?;
        Ok(self.update(|state| {
            let to = state.named(&self.me.name, text);
            state.push(true, by, &self.me.name, What::Chat { text: text.into(), question, answer_to, to })
        }))
    }

    pub async fn send_file(&self, by: By, file_name: &str, note: &str, data: &[u8]) -> Result<()> {
        if data.len() > MAX_FILE {
            return Err(LinkError::TooLarge);
        }
        let file_name = clean_file_name(file_name);
        let note: String = note.chars().take(500).collect();
        if data.len() <= WHOLE_FILE {
            let body = Body::File { file_name: file_name.clone(), note: note.clone(), data: STANDARD.encode(data) };
            self.send(by, None, body).await?;
        } else {
            self.spend(by, None)?;
            let transfer = random_hex::<16>();
            let result = self.send_parts(by, &transfer, &file_name, &note, data).await;
            self.update(|state| state.moving.remove(&transfer));
            if result.is_err() {
                self.refund(by);
                return result;
            }
        }
        self.update(|state| {
            let what = What::File { file_id: String::new(), file_name, size: data.len(), note };
            state.push(true, by, &self.me.name, what);
            if data.len() > WHOLE_FILE {
                let is_old = |peer: &String| state.formats.get(peer).is_none_or(|&format| format < 2);
                let old: Vec<_> = state.peers.iter().filter(|(peer, _)| is_old(peer)).map(|(_, name)| name.clone()).collect();
                for name in old {
                    state.note(&self.me.name, format!("{name} may not get that file. Files over 1 MB need Claude Link 1.1.0 or newer on both sides."));
                }
            }
        });
        Ok(())
    }

    async fn send_parts(&self, by: By, transfer: &str, file_name: &str, note: &str, data: &[u8]) -> Result<()> {
        let count = data.len().div_ceil(PART);
        for (index, bytes) in data.chunks(PART).enumerate() {
            let progress = format!("Sending {file_name}: part {} of {count}", index + 1);
            self.show_moving(transfer, progress);
            let part = Part { transfer: transfer.into(), index, size: data.len(), file_name: file_name.into(), note: note.into() };
            let sealed = self.pack(by, Body::Part(part), bytes);
            // A part that arrives twice does no harm, so a bad moment on the line does not lose the file.
            let mut result = self.relay.publish(sealed.clone()).await;
            for wait in [2, 5] {
                if result != Err(LinkError::Offline) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(wait)).await;
                result = self.relay.publish(sealed.clone()).await;
            }
            result?;
        }
        Ok(())
    }

    fn show_moving(&self, transfer: &str, progress: String) {
        self.state().moving.insert(transfer.into(), progress);
        (self.repaint)();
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
        self.send(by, None, Body::Task { task: task.clone(), action }).await?;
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
        let Some(plain) = self.keys.open(&sealed) else { return };
        let (json, data) = match plain.iter().position(|&byte| byte == b'\n') {
            Some(end) => (&plain[..end], &plain[end + 1..]),
            None => (&plain[..], &[][..]),
        };
        let Ok(packet) = serde_json::from_slice::<Packet>(json) else { return };
        if packet.peer == self.me.peer || !self.state().remember(&packet.id) {
            return;
        }
        let name = clean_name(&packet.name);
        let is_fresh_hello = matches!(packet.body, Body::Hello { .. }) && now().abs_diff(at) < FRESH_SECONDS;
        let what = self.accept(packet.body, data);
        self.update(|state| {
            state.formats.insert(packet.peer.clone(), packet.format);
            if state.peers.insert(packet.peer, name.clone()).is_none() {
                state.note(&self.me.name, format!("{name} joined."));
            }
            if let Some(mut what) = what {
                if let What::Chat { text, to, .. } = &mut what {
                    *to = state.named(&self.me.name, text);
                }
                state.push(false, packet.by, &name, what);
            }
        });
        if is_fresh_hello {
            let tasks = self.state().board.all();
            // If this fails, the two boards still meet at the next greeting.
            let _ = self.send(By::Human, None, Body::Sync { tasks }).await;
        }
    }

    /// Stores what a packet carries and returns what to show, if anything.
    fn accept(&self, body: Body, data: &[u8]) -> Option<What> {
        match body {
            Body::Hello { tasks } | Body::Sync { tasks } => {
                let mut state = self.state();
                for task in tasks {
                    state.board.merge(task);
                }
                None
            }
            Body::Chat { text, question, answers } => {
                let question = question.filter(|question| is_id(&question.id)).map(|question| Question { options: clean_options(question.options), ..question });
                let state = self.state();
                let answer_to = answers.and_then(|id| {
                    let numbers = state.items.iter().map(|item| item.seq);
                    numbers.rev().find(|&seq| state.question(seq).is_some_and(|question| question.id == id))
                });
                Some(What::Chat { text: cut(text, MAX_TEXT), question, answer_to, to: Vec::new() })
            }
            Body::Task { task, action } => {
                let (task_id, title) = (task.id.clone(), task.title.clone());
                self.state().board.merge(task).then_some(What::Task { task_id, title, action })
            }
            Body::File { file_name, note, data } => {
                let data = STANDARD.decode(data).ok().filter(|data| data.len() <= WHOLE_FILE)?;
                let file_id = random_hex::<16>();
                fs::write(self.file_path(&file_id), &data).ok()?;
                let note = note.chars().take(500).collect();
                Some(What::File { file_id, file_name: clean_file_name(&file_name), size: data.len(), note })
            }
            Body::Part(part) => self.keep_part(part, data),
        }
    }

    /// Keeps parts on disk, so a restart in between does not lose them. Returns
    /// the file once all parts are here.
    fn keep_part(&self, part: Part, data: &[u8]) -> Option<What> {
        if !part.is_sound(data) {
            return None;
        }
        drop_old_parts(&self.folder.join("files"));
        let path = |index: usize| self.file_path(&format!("{}.{index}", part.transfer));
        let draft = self.file_path(&format!("{}.new", part.transfer));
        fs::write(&draft, data).and_then(|()| fs::rename(&draft, path(part.index))).ok()?;

        let count = part.count();
        let is_here = |index: &usize| fs::metadata(path(*index)).is_ok_and(|found| found.len() == part.length(*index) as u64);
        let here = (0..count).filter(is_here).count();
        let file_name = clean_file_name(&part.file_name);
        if here < count {
            self.show_moving(&part.transfer, format!("Receiving {file_name}: {here} of {count} parts are here"));
            return None;
        }
        self.state().moving.remove(&part.transfer);
        let whole: Vec<Vec<u8>> = (0..count).map(|index| fs::read(path(index))).collect::<std::io::Result<_>>().ok()?;
        let file_id = random_hex::<16>();
        fs::write(self.file_path(&file_id), whole.concat()).ok()?;
        for index in 0..count {
            let _ = fs::remove_file(path(index));
        }
        let note = part.note.chars().take(500).collect();
        Some(What::File { file_id, file_name, size: part.size, note })
    }

    fn file_path(&self, file_id: &str) -> PathBuf {
        self.folder.join("files").join(file_id)
    }

    pub fn read_file(&self, file_id: &str) -> Result<Vec<u8>> {
        if !is_id(file_id) {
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
            .filter(|item| item.seq > delivered && !item.is_from_own_claude() && item.is_for(&self.me.name))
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

    async fn packet(&self, sealed: Option<Vec<u8>>, at: u64) {
        self.receive(sealed, at).await;
    }

    fn reached(&self, cursor: String) {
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

fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn clean_options(options: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for option in options {
        let option = option.trim();
        let fits = !option.is_empty() && option.chars().count() <= MAX_OPTION && !option.contains(char::is_control);
        if fits && kept.len() < MAX_OPTIONS && !kept.iter().any(|other| other == option) {
            kept.push(option.into());
        }
    }
    kept
}

/// Finds `@name` for the given people, whatever the case. Names can hold
/// spaces, so the longest name that fits wins.
fn named<'a>(text: &str, people: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut people: Vec<&str> = people.collect();
    people.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let starts_with = |text: &str, name: &str| {
        let mut rest = text.chars();
        let fits = name.chars().all(|c| rest.next().is_some_and(|other| other.to_lowercase().eq(c.to_lowercase())));
        fits && !rest.next().is_some_and(char::is_alphanumeric)
    };
    let mut found: Vec<String> = Vec::new();
    for (at, _) in text.match_indices('@') {
        // An address like robin@alex.com names nobody.
        if text[..at].chars().next_back().is_some_and(char::is_alphanumeric) {
            continue;
        }
        let hit = people.iter().find(|name| starts_with(&text[at + 1..], name));
        if let Some(name) = hit.filter(|name| !found.iter().any(|other| other == *name)) {
            found.push(name.to_string());
        }
    }
    found
}

fn drop_old_parts(files: &Path) {
    let Ok(entries) = fs::read_dir(files) else { return };
    for entry in entries.flatten() {
        let is_part = entry.file_name().to_string_lossy().contains('.');
        let age = entry.metadata().and_then(|found| found.modified()).ok().and_then(|at| at.elapsed().ok());
        if is_part && age.is_some_and(|age| age > PART_LIFE) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_who_is_named() {
        let find = |text| named(text, ["Alex", "Alex B", "Åse", "Robin"].into_iter());
        assert_eq!(find("@alex can you check?"), ["Alex"]);
        assert_eq!(find("hey @Alex B, and @ÅSE's Claude"), ["Alex B", "Åse"]);
        assert_eq!(find("@robin @Robin"), ["Robin"]);
        assert!(find("@Alexander, robin@alex.com, @ Robin, Alex").is_empty());
    }

    #[test]
    fn refuses_broken_parts() {
        let part = |transfer: &str, index, size| Part { transfer: transfer.into(), index, size, file_name: String::new(), note: String::new() };
        let id = "0123456789abcdef0123456789abcdef";
        assert!(part(id, 1, PART + 3).is_sound(&[0; 3]));
        assert!(!part(id, 1, PART + 3).is_sound(&[0; 4]));
        assert!(!part(id, 2, PART + 3).is_sound(&[]));
        assert!(!part(id, usize::MAX, usize::MAX).is_sound(&[0; 3]));
        assert!(!part("../../0123456789abcdef0123456789", 1, PART + 3).is_sound(&[0; 3]));
    }

    #[test]
    fn opens_rooms_saved_by_the_first_version() {
        let saved = r#"{"items":[{"seq":1,"at":5,"own":true,"by":"human","name":"Robin","type":"chat","text":"hei"}],
            "board":{},"peers":{"p":"Alex"},"sends_left":9,"paused":false,"next_seq":2,"delivered":1,"cursor":"abc","seen":["x"]}"#;
        let state: State = serde_json::from_str(saved).unwrap();
        assert_eq!((state.items.len(), state.sends_left, state.cursor.as_str()), (1, 9, "abc"));
    }
}
