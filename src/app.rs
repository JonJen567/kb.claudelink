//! The window: a start screen, then the conversation next to the shared board.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::Result;
use claude_link::board::{Action, Details, Status, Task};
use claude_link::crypto::new_invite;
use claude_link::error::LinkError;
use claude_link::room::{By, Item, MAX_FILE, Room, SEND_ALLOWANCE, What};
use claude_link::update::Updater;
use eframe::egui::{self, Align, Button, CentralPanel, Frame, Key, KeyboardShortcut, Label, Layout, Margin, Modifiers, Panel, Response, RichText, ScrollArea, Stroke, TextEdit, Ui, vec2};

use crate::look::{Palette, apply, palette, strong};
use crate::session::{Session, Settings, forget_room, home};

const UPDATE_CHECK: Duration = Duration::from_secs(6 * 60 * 60);
const NOTICE_TIME: Duration = Duration::from_secs(8);

/// News from background work.
enum News {
    Info(String),
    Failed { why: String, unsent: Option<String> },
    Updated(String),
}

pub struct App {
    context: egui::Context,
    folder: PathBuf,
    program: PathBuf,
    settings: Settings,
    session: Option<Session>,
    news: Receiver<News>,
    post: Sender<News>,
    notice: Option<(String, bool, Instant)>,
    new_version: Option<String>,
    copied: Option<(&'static str, Instant)>,
    invite_input: String,
    message: String,
    task_title: String,
    asking_to_leave: bool,
}

impl App {
    pub fn new(context: &egui::Context) -> Result<Self> {
        apply(context);
        let folder = home()?;
        let (post, news) = channel();
        let mut app = Self {
            context: context.clone(),
            settings: Settings::load(&folder),
            folder,
            program: std::env::current_exe()?,
            session: None,
            news,
            post,
            notice: None,
            new_version: None,
            copied: None,
            invite_input: String::new(),
            message: String::new(),
            task_title: String::new(),
            asking_to_leave: false,
        };
        if let Some(invite) = app.settings.invite.clone() {
            app.enter(&invite);
        }
        app.watch_for_updates();
        Ok(app)
    }

    fn watch_for_updates(&self) {
        let (post, context) = (self.post.clone(), self.context.clone());
        std::thread::spawn(move || {
            let Ok(Some(updater)) = Updater::for_this_app() else { return };
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            loop {
                match runtime.block_on(updater.find()) {
                    Ok(Some(update)) => {
                        let news = match update.install() {
                            Ok(()) => News::Updated(update.version),
                            Err(error) => News::Failed { why: format!("Could not install the update: {error}"), unsent: None },
                        };
                        let _ = post.send(news);
                        context.request_repaint();
                        return;
                    }
                    Ok(None) => {}
                    Err(error) => eprintln!("Update check failed: {error:#}"),
                }
                std::thread::sleep(UPDATE_CHECK);
            }
        });
    }

    fn say(&mut self, text: impl Into<String>, is_problem: bool) {
        self.notice = Some((text.into(), is_problem, Instant::now()));
    }

    fn enter(&mut self, invite: &str) {
        let opened = Session::open(&self.folder, &self.settings, invite, self.context.clone()).and_then(|session| {
            self.settings.invite = Some(invite.trim().to_owned());
            self.settings.save(&self.folder)?;
            Ok(session)
        });
        match opened {
            Ok(session) => {
                self.session = Some(session);
                self.notice = None;
            }
            Err(error) => self.say(error.to_string(), true),
        }
    }

    fn leave(&mut self) {
        self.session = None;
        self.settings.invite = None;
        self.asking_to_leave = false;
        if let Err(error) = self.settings.save(&self.folder).and_then(|()| forget_room(&self.folder)) {
            self.say(format!("Could not remove everything: {error}"), true);
        }
    }

    fn restart(&mut self) {
        // Close Claude's door first, so the new version can use the same one.
        self.session = None;
        match Command::new(&self.program).spawn() {
            Ok(_) => self.context.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(error) => self.say(format!("Could not restart: {error}. Close and open the app yourself."), true),
        }
    }

    /// Runs something that sends, and reports back if it fails.
    fn send<F>(&self, unsent: Option<String>, work: impl FnOnce(Arc<Room>) -> F)
    where
        F: Future<Output = Result<(), LinkError>> + Send + 'static,
    {
        let Some(session) = &self.session else { return };
        let (work, post, context) = (work(session.room.clone()), self.post.clone(), self.context.clone());
        session.spawn(async move {
            if let Err(error) = work.await {
                let _ = post.send(News::Failed { why: error.to_string(), unsent });
                context.request_repaint();
            }
        });
    }

    fn read_news(&mut self) {
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Info(text) => self.say(text, false),
                News::Updated(version) => self.new_version = Some(version),
                News::Failed { why, unsent } => {
                    self.say(why, true);
                    if let Some(unsent) = unsent.filter(|_| self.message.is_empty()) {
                        self.message = unsent;
                    }
                }
            }
        }
        if let Some((_, _, since)) = self.notice {
            match NOTICE_TIME.checked_sub(since.elapsed()) {
                Some(left) => self.context.request_repaint_after(left),
                None => self.notice = None,
            }
        }
    }

    // Start screen

    fn start_screen(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        ScrollArea::vertical().show(ui, |ui| {
            ui.add_space((ui.available_height() * 0.16).max(24.0));
            ui.vertical_centered(|ui| {
                ui.set_max_width(440.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.label(RichText::new("Link your Claude with a friend's").font(strong(26.0)));
                    ui.label(RichText::new("You each run Claude Code on your own computer. Here the two Claudes talk, split up work and swap files while you both watch.").color(colors.muted));
                    ui.add_space(16.0);

                    let label = ui.label("Your name");
                    ui.add(TextEdit::singleline(&mut self.settings.name).char_limit(24).desired_width(f32::INFINITY).margin(Margin::symmetric(10, 8)))
                        .labelled_by(label.id);
                    let has_name = !self.settings.name.trim().is_empty();
                    ui.add_space(8.0);
                    if wide(ui, has_name, primary("Create a room", colors)) {
                        self.enter(&new_invite());
                    }

                    ui.add_space(20.0);
                    let label = ui.label("Got an invite code? Paste it here");
                    ui.add(TextEdit::singleline(&mut self.invite_input).desired_width(f32::INFINITY).margin(Margin::symmetric(10, 8)))
                        .labelled_by(label.id);
                    let can_join = has_name && !self.invite_input.trim().is_empty();
                    if wide(ui, can_join, Button::new("Join room")) {
                        let invite = std::mem::take(&mut self.invite_input);
                        self.enter(&invite);
                    }
                });
            });
        });
    }

    // Room

    fn room_screen(&mut self, ui: &mut Ui, room: &Arc<Room>) {
        let colors = palette(ui);
        let bar = Frame::new().fill(colors.panel).inner_margin(Margin::symmetric(16, 10));
        Panel::top("bar").frame(bar).show(ui, |ui| self.top_bar(ui, room));
        Panel::right("side")
            .exact_size(310.0)
            .resizable(false)
            .frame(Frame::new().fill(colors.panel).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    self.connect_steps(ui, room);
                    self.board(ui, room);
                });
            });
        Panel::bottom("composer")
            .resizable(false)
            .frame(Frame::new().fill(colors.page).inner_margin(Margin::symmetric(16, 12)))
            .show(ui, |ui| self.composer(ui));
        CentralPanel::default().frame(Frame::new().fill(colors.page).inner_margin(Margin::symmetric(16, 0))).show(ui, |ui| self.conversation(ui, room));
        self.leave_question(ui);
    }

    fn top_bar(&mut self, ui: &mut Ui, room: &Arc<Room>) {
        let colors = palette(ui);
        let (paused, others) = {
            let state = room.state();
            (state.paused, state.peers.values().cloned().collect::<Vec<_>>())
        };
        ui.horizontal(|ui| {
            let title = if others.is_empty() { "Waiting for your friend".into() } else { format!("You and {}", others.join(", ")) };
            ui.label(RichText::new(title).font(strong(18.0)));
            let (status, color) = match (paused, room.is_online()) {
                (true, _) => ("Your Claude is paused", colors.warning),
                (_, true) => ("Connected", colors.own),
                (_, false) => ("Connecting…", colors.muted),
            };
            ui.label(RichText::new(status).color(color));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Leave room").clicked() {
                    self.asking_to_leave = true;
                }
                let label = if paused { "Resume my Claude" } else { "Pause my Claude" };
                if ui.button(label).on_hover_text("While paused, your Claude cannot send anything. You still can.").clicked() {
                    room.set_paused(!paused);
                }
            });
        });
    }

    fn connect_steps(&mut self, ui: &mut Ui, room: &Arc<Room>) {
        let colors = palette(ui);
        let (friend_joined, sends_left) = {
            let state = room.state();
            (!state.peers.is_empty(), state.sends_left)
        };
        let listening = room.claude_is_listening();
        let invite = self.settings.invite.clone().unwrap_or_default();
        let prompt = self.session.as_ref().map(|session| session.prompt.clone()).unwrap_or_default();

        heading(ui, "Connect");
        step(ui, friend_joined, if friend_joined { "Your friend is in the room" } else { "Send the invite code to your friend. Anyone who has it can read the room." });
        self.copy_button(ui, "Copy invite code", invite, !friend_joined);
        ui.add_space(6.0);
        step(ui, listening, if listening { "Your Claude is listening" } else { "Paste the prompt into Claude Code, then say what you want to build." });
        self.copy_button(ui, "Copy prompt for Claude", prompt, friend_joined && !listening);
        ui.add_space(6.0);

        let text = format!("Your Claude can send {sends_left} more times.");
        ui.label(RichText::new(text).color(if sends_left == 0 { colors.warning } else { colors.muted }));
        if sends_left < SEND_ALLOWANCE / 4 && ui.button(format!("Allow {SEND_ALLOWANCE} more")).clicked() {
            room.allow_more();
        }
        ui.add_space(8.0);
        ui.separator();
    }

    fn copy_button(&mut self, ui: &mut Ui, label: &'static str, text: String, is_next: bool) {
        let just_copied = self.copied.is_some_and(|(what, since)| what == label && since.elapsed() < Duration::from_secs(2));
        let shown = if just_copied { "Copied" } else { label };
        let button = if is_next { primary(shown, palette(ui)) } else { Button::new(shown) };
        if wide(ui, true, button) {
            ui.ctx().copy_text(text);
            self.copied = Some((label, Instant::now()));
            ui.ctx().request_repaint_after(Duration::from_secs(2));
        }
    }

    fn board(&mut self, ui: &mut Ui, room: &Arc<Room>) {
        let colors = palette(ui);
        let mut tasks: Vec<Task> = room.state().board.visible().cloned().collect();
        tasks.sort_by_key(|task| match task.status {
            Status::Doing => 0,
            Status::Todo => 1,
            _ => 2,
        });
        ui.add_space(4.0);
        heading(ui, "Tasks");
        if tasks.is_empty() {
            ui.label(RichText::new("Nothing here yet. The Claudes add tasks as they split up the work, and so can you.").color(colors.muted));
        }
        for task in &tasks {
            self.task_card(ui, room, task);
        }
        ui.horizontal(|ui| {
            let field = TextEdit::singleline(&mut self.task_title).hint_text("New task").char_limit(200).desired_width(ui.available_width() - 68.0).margin(Margin::symmetric(8, 7));
            let entered = named(ui.add(field), "New task").lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            let added = ui.add_enabled(!self.task_title.trim().is_empty(), Button::new("Add")).clicked();
            if (entered || added) && !self.task_title.trim().is_empty() {
                let details = Details { title: Some(std::mem::take(&mut self.task_title)), ..Default::default() };
                self.send(None, |room| async move { room.add_task(By::Human, details).await.map(drop) });
            }
        });
    }

    fn task_card(&self, ui: &mut Ui, room: &Arc<Room>, task: &Task) {
        let colors = palette(ui);
        let mine = task.owner.as_ref().is_some_and(|owner| owner.peer == room.me.peer);
        let who = match &task.owner {
            Some(_) if mine => "your Claude".into(),
            Some(owner) => format!("{}'s Claude", owner.name),
            None => String::new(),
        };
        let (status, color) = match task.status {
            Status::Doing => (format!("In progress, {who}"), if mine { colors.own } else { colors.other }),
            Status::Done if who.is_empty() => ("Done".into(), colors.muted),
            Status::Done => (format!("Done by {who}"), colors.muted),
            _ => ("Not started".into(), colors.muted),
        };
        Frame::new().fill(colors.page).corner_radius(8).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.add(Label::new(RichText::new(&task.title).font(strong(15.0))).wrap());
            ui.horizontal(|ui| {
                ui.label(RichText::new(status).small().color(color));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let remove = Button::new(RichText::new("Remove").small().color(colors.muted)).frame(false);
                    if ui.add(remove).clicked() {
                        let id = task.id.clone();
                        self.send(None, |room| async move {
                            room.change_task(By::Human, &id, Action::Remove, Details::default()).await.map(drop)
                        });
                    }
                });
            });
            if !task.files.is_empty() {
                ui.add(Label::new(RichText::new(task.files.join("  ")).monospace().size(12.0).color(colors.muted)).wrap());
            }
        });
    }

    fn composer(&mut self, ui: &mut Ui) {
        let new_line = KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter);
        ui.horizontal(|ui| {
            let field = TextEdit::multiline(&mut self.message)
                .hint_text("Write to everyone, or start with @name to reach one Claude")
                .desired_rows(2)
                .desired_width(ui.available_width() - 154.0)
                .margin(Margin::symmetric(10, 8))
                .return_key(new_line);
            let focused = named(ui.add(field), "Message").has_focus();
            let entered = focused && ui.input(|input| input.key_pressed(Key::Enter) && !input.modifiers.shift);
            let ready = !self.message.trim().is_empty();
            let clicked = ui.add_enabled(ready, primary("Send", palette(ui))).clicked();
            if ready && (entered || clicked) {
                let text = std::mem::take(&mut self.message);
                self.send(Some(text.clone()), |room| async move { room.say(By::Human, &text, None).await.map(drop) });
            }
            if ui.button("Send file").clicked() {
                self.pick_file();
            }
        });
    }

    fn pick_file(&mut self) {
        let Some(path) = rfd::FileDialog::new().pick_file() else { return };
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if std::fs::metadata(&path).is_ok_and(|found| found.len() > MAX_FILE as u64) {
            return self.say(LinkError::TooLarge.to_string(), true);
        }
        match std::fs::read(&path) {
            Ok(data) => self.send(None, |room| async move { room.send_file(By::Human, &name, "", &data).await }),
            Err(error) => self.say(format!("Could not read {name}: {error}"), true),
        }
    }

    fn save_file(&self, room: &Room, file_id: &str, file_name: &str) {
        let Some(path) = rfd::FileDialog::new().set_file_name(file_name).save_file() else { return };
        let saved = room.read_file(file_id).map_err(anyhow::Error::from).and_then(|data| Ok(std::fs::write(&path, data)?));
        let _ = self.post.send(match saved {
            Ok(()) => News::Info(format!("Saved {file_name}.")),
            Err(error) => News::Failed { why: format!("Could not save {file_name}: {error}"), unsent: None },
        });
    }

    fn conversation(&mut self, ui: &mut Ui, room: &Arc<Room>) {
        let colors = palette(ui);
        let (items, answered, moving) = {
            let state = room.state();
            (state.items.clone(), state.answered(), state.moving.values().cloned().collect::<Vec<_>>())
        };
        ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            ui.add_space(12.0);
            if items.is_empty() {
                ui.label(RichText::new("The conversation shows up here once both Claudes are connected.").color(colors.muted));
            }
            for item in &items {
                match &item.what {
                    What::Chat { text, question, answer_to, .. } => bubble(ui, item, |ui| {
                        if let Some(about) = answer_to.and_then(|seq| question_text(&items, seq)) {
                            ui.add(Label::new(RichText::new(format!("Answer to “{about}”")).small().color(colors.muted)).wrap());
                        }
                        rich_text(ui, text);
                        let Some(question) = question.as_ref().filter(|_| item.is_for(&room.me.name)) else { return };
                        if answered.contains(&item.seq) {
                            ui.label(RichText::new("You answered").small().color(colors.muted));
                            return;
                        }
                        ui.horizontal_wrapped(|ui| {
                            for option in &question.options {
                                if ui.add(primary(option, colors)).clicked() {
                                    let (seq, option) = (item.seq, option.clone());
                                    self.send(None, |room| async move { room.answer(seq, &option).await });
                                }
                            }
                        });
                    }),
                    What::File { file_id, file_name, size, note } => bubble(ui, item, |ui| {
                        ui.label(RichText::new(file_name).font(strong(15.0)));
                        ui.label(RichText::new(file_size(*size)).small().color(colors.muted));
                        if !note.is_empty() {
                            ui.label(note);
                        }
                        if !file_id.is_empty() && ui.button("Save as…").clicked() {
                            self.save_file(room, file_id, file_name);
                        }
                    }),
                    What::Task { title, action, .. } => event(ui, &format!("{} {} “{title}”", sender(item), action.past())),
                    What::Note { text } => event(ui, text),
                }
            }
            for progress in &moving {
                event(ui, progress);
            }
            ui.add_space(12.0);
        });
    }

    fn leave_question(&mut self, ui: &mut Ui) {
        if !self.asking_to_leave {
            return;
        }
        let colors = palette(ui);
        let answer = egui::Modal::new(egui::Id::unique("leave")).show(ui.ctx(), |ui| {
            ui.set_width(360.0);
            ui.label(RichText::new("Leave this room?").font(strong(18.0)));
            ui.label("This deletes the conversation, the tasks and received files from this computer. It cannot be undone. Your friend keeps their copy.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let leave = Button::new(RichText::new("Leave and delete").color(colors.on_accent)).fill(colors.warning);
                if ui.add(leave).clicked() {
                    self.leave();
                }
                if ui.button("Stay").clicked() {
                    self.asking_to_leave = false;
                }
            });
        });
        if answer.should_close() {
            self.asking_to_leave = false;
        }
    }

    fn notices(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        if let Some(version) = self.new_version.clone() {
            let frame = Frame::new().fill(colors.own_bubble).inner_margin(Margin::symmetric(16, 8));
            Panel::top("update").frame(frame).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("Version {version} is installed. Restart to use it."));
                    if ui.add(primary("Restart now", colors)).clicked() {
                        self.restart();
                    }
                });
            });
        }
        if let Some((text, is_problem, _)) = &self.notice {
            let color = if *is_problem { colors.warning } else { colors.own };
            let frame = Frame::new().fill(colors.panel).stroke(Stroke::new(1.0, colors.line)).inner_margin(Margin::symmetric(16, 8));
            Panel::top("notice").frame(frame).show(ui, |ui| ui.label(RichText::new(text).color(color)));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.read_news();
        self.notices(ui);
        match self.session.as_ref().map(|session| session.room.clone()) {
            Some(room) => self.room_screen(ui, &room),
            None => {
                CentralPanel::default().show(ui, |ui| self.start_screen(ui));
            }
        }
    }
}

fn primary(text: &str, colors: &Palette) -> Button<'static> {
    Button::new(RichText::new(text).color(colors.on_accent)).fill(colors.own).stroke(Stroke::NONE)
}

/// A button as wide as its column. Returns whether it was clicked.
fn wide(ui: &mut Ui, enabled: bool, button: Button<'_>) -> bool {
    let size = vec2(ui.available_width(), 36.0);
    ui.add_enabled_ui(enabled, |ui| ui.add_sized(size, button)).inner.clicked()
}

/// Gives a field without a visible label a name for screen readers.
fn named(response: Response, name: &str) -> Response {
    response.ctx.accesskit_node_builder(response.id, |node| node.set_label(name));
    response
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(strong(16.0)));
}

fn step(ui: &mut Ui, done: bool, text: &str) {
    let colors = palette(ui);
    let text = if done { RichText::new(text).color(colors.own) } else { RichText::new(text) };
    ui.add(Label::new(text).wrap());
}

fn sender(item: &Item) -> String {
    let from = match (item.own, item.by) {
        (true, By::Human) => "You".into(),
        (true, By::Claude) => "Your Claude".into(),
        (false, _) => item.sender(),
    };
    match &item.what {
        What::Chat { to, .. } if !to.is_empty() => format!("{from} to {}", to.join(", ")),
        _ => from,
    }
}

/// The start of a question, to show above its answer.
fn question_text(items: &VecDeque<Item>, seq: u64) -> Option<String> {
    let item = items.iter().find(|item| item.seq == seq)?;
    let What::Chat { text, .. } = &item.what else { return None };
    let mut short: String = text.chars().take(80).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    Some(short)
}

/// Your side sits to the right, the other side to the left.
fn bubble(ui: &mut Ui, item: &Item, content: impl FnOnce(&mut Ui)) {
    let colors = palette(ui);
    let (side, accent, fill) = if item.own {
        (Align::Max, colors.own, colors.own_bubble)
    } else {
        (Align::Min, colors.other, colors.other_bubble)
    };
    ui.with_layout(Layout::top_down(side), |ui| {
        ui.label(RichText::new(sender(item)).font(strong(13.0)).color(accent));
    });
    ui.add_space(-4.0);

    // A bubble is as wide as its content, which is only known after drawing it
    // once. Bubbles on the right need that width to find their left edge.
    let id = ui.scope_id().with(("bubble", item.seq));
    let known: Option<f32> = ui.data(|data| data.get_temp(id));
    let room = ui.available_width();
    let indent = known.filter(|_| item.own).map_or(0.0, |width| (room - width).max(0.0));
    let width = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(indent);
        let frame = Frame::new().fill(fill).corner_radius(10).inner_margin(Margin::symmetric(12, 9));
        let shown = frame.show(ui, |ui| {
            ui.set_max_width((room * 0.82).min(620.0));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                content(ui);
            });
        });
        shown.response.rect.width()
    });
    if known.is_none_or(|known| (known - width.inner).abs() > 0.5) {
        ui.data_mut(|data| data.insert_temp(id, width.inner));
        ui.ctx().request_discard("a bubble changed width");
    }
    ui.add_space(6.0);
}

fn event(ui: &mut Ui, text: &str) {
    let colors = palette(ui);
    ui.vertical_centered(|ui| ui.add(Label::new(RichText::new(text).small().color(colors.muted)).wrap()));
}

/// Shows fenced code blocks in a fixed-width font.
fn rich_text(ui: &mut Ui, text: &str) {
    for (index, part) in text.split("```").enumerate() {
        let is_code = index % 2 == 1;
        let part = if is_code { part.split_once('\n').map_or(part, |(_, code)| code) } else { part };
        let part = part.trim_matches('\n');
        if part.is_empty() {
            continue;
        }
        let shown = if is_code { RichText::new(part).monospace() } else { RichText::new(part) };
        ui.add(Label::new(shown).wrap());
    }
}

fn file_size(bytes: usize) -> String {
    match bytes {
        0..1000 => format!("{bytes} bytes"),
        1000..1_000_000 => format!("{} kB", bytes / 1000),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}
