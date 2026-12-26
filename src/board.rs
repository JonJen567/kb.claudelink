//! The shared task board. Both sides hold a copy and merge changes the same way.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::crypto::random_hex;
use crate::error::{LinkError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Todo,
    Doing,
    Done,
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Add,
    Claim,
    Done,
    Release,
    Edit,
    Remove,
}

impl Action {
    pub fn past(self) -> &'static str {
        match self {
            Self::Add => "added",
            Self::Claim => "claimed",
            Self::Done => "finished",
            Self::Release => "released",
            Self::Edit => "edited",
            Self::Remove => "removed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub peer: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub owner: Option<Owner>,
    /// Files or folders the owner will change.
    pub files: Vec<String>,
    pub notes: String,
    pub rev: u32,
    pub updated_by: String,
}

/// The fields a caller may set when adding or changing a task.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Details {
    pub title: Option<String>,
    pub files: Option<Vec<String>>,
    pub notes: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Board(BTreeMap<String, Task>);

impl Board {
    pub fn all(&self) -> Vec<Task> {
        self.0.values().cloned().collect()
    }

    pub fn visible(&self) -> impl Iterator<Item = &Task> {
        self.0.values().filter(|task| task.status != Status::Removed)
    }

    /// Keeps the newest version. When both sides change a task at once, both
    /// pick the same winner. Returns whether the incoming version won.
    pub fn merge(&mut self, task: Task) -> bool {
        let newer = self
            .0
            .get(&task.id)
            .is_none_or(|old| (task.rev, &task.updated_by) > (old.rev, &old.updated_by));
        if newer && is_valid(&task) {
            self.0.insert(task.id.clone(), task);
            return true;
        }
        false
    }

    pub fn draft(&self, me: &Owner, details: Details) -> Result<Task> {
        let task = Task {
            id: format!("t-{}", random_hex::<3>()),
            title: details.title.unwrap_or_default().trim().to_owned(),
            status: Status::Todo,
            owner: None,
            files: details.files.unwrap_or_default(),
            notes: details.notes.unwrap_or_default(),
            rev: 1,
            updated_by: me.peer.clone(),
        };
        checked(task)
    }

    /// Works out the next version of a task without storing it.
    pub fn change(&self, id: &str, action: Action, me: &Owner, is_human: bool, details: Details) -> Result<Task> {
        let old = self.visible().find(|task| task.id == id).ok_or(LinkError::NotFound)?;
        let mine = old.owner.as_ref().is_some_and(|owner| owner.peer == me.peer);
        let theirs = old.owner.as_ref().filter(|_| !mine);

        let mut task = old.clone();
        task.rev += 1;
        task.updated_by = me.peer.clone();
        if let Some(title) = details.title {
            task.title = title.trim().to_owned();
        }
        task.files = details.files.unwrap_or(task.files);
        task.notes = details.notes.unwrap_or(task.notes);

        match action {
            Action::Add => return Err(LinkError::Invalid("That task already exists.".into())),
            Action::Claim => {
                task.status = Status::Doing;
                task.owner = Some(me.clone());
            }
            Action::Done => task.status = Status::Done,
            Action::Release => {
                task.status = Status::Todo;
                task.owner = None;
            }
            Action::Edit => {}
            Action::Remove if is_human => task.status = Status::Removed,
            Action::Remove => return Err(LinkError::Invalid("Only a human can remove a task, in the app.".into())),
        }
        if let Some(owner) = theirs.filter(|_| old.status == Status::Doing && !is_human) {
            return Err(LinkError::Conflict(format!("{} is working on that task. Send a message instead.", owner.name)));
        }
        if task.status == Status::Doing {
            self.check_files(&task, me)?;
        }
        checked(task)
    }

    fn check_files(&self, task: &Task, me: &Owner) -> Result<()> {
        for other in self.visible().filter(|other| other.status == Status::Doing && other.id != task.id) {
            let Some(owner) = other.owner.as_ref().filter(|owner| owner.peer != me.peer) else { continue };
            let clash = task.files.iter().find(|file| other.files.iter().any(|taken| overlaps(file, taken)));
            if let Some(file) = clash {
                return Err(LinkError::Conflict(format!(
                    "{} is already changing {file} in task {}. Pick other files or send a message.",
                    owner.name, other.id
                )));
            }
        }
        Ok(())
    }
}

/// True when the paths are equal or one is a folder that holds the other.
fn overlaps(a: &str, b: &str) -> bool {
    let parts = |path: &str| -> Vec<String> {
        path.replace('\\', "/")
            .to_lowercase()
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_owned)
            .collect()
    };
    let (a, b) = (parts(a), parts(b));
    a.starts_with(&b) || b.starts_with(&a)
}

fn checked(task: Task) -> Result<Task> {
    if is_valid(&task) {
        Ok(task)
    } else {
        Err(LinkError::Invalid(
            "A task needs a title of 1 to 200 characters, at most 50 files and at most 4000 characters of notes.".into(),
        ))
    }
}

fn is_valid(task: &Task) -> bool {
    task.id.len() == 8
        && task.id.starts_with("t-")
        && task.id[2..].bytes().all(|b| b.is_ascii_hexdigit())
        && !task.title.is_empty()
        && task.title.chars().count() <= 200
        && task.files.len() <= 50
        && task.files.iter().all(|file| file.chars().count() <= 200)
        && task.notes.chars().count() <= 4000
        && task.owner.as_ref().is_none_or(|owner| owner.name.chars().count() <= 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(name: &str) -> Owner {
        Owner { peer: name.to_lowercase(), name: name.into() }
    }

    fn details(title: &str, files: &[&str]) -> Details {
        Details {
            title: Some(title.into()),
            files: Some(files.iter().map(|file| file.to_string()).collect()),
            notes: None,
        }
    }

    fn claim(board: &Board, id: &str, who: &Owner) -> Result<Task> {
        board.change(id, Action::Claim, who, false, Details::default())
    }

    #[test]
    fn both_sides_pick_the_same_winner_when_they_claim_at_once() {
        let (robin, alex) = (owner("Robin"), owner("Alex"));
        let mut mine = Board::default();
        let task = mine.draft(&robin, details("Login page", &[])).unwrap();
        mine.merge(task.clone());
        let mut theirs = mine.clone();

        let my_claim = claim(&mine, &task.id, &robin).unwrap();
        let their_claim = claim(&theirs, &task.id, &alex).unwrap();
        mine.merge(my_claim.clone());
        theirs.merge(their_claim.clone());
        mine.merge(their_claim);
        theirs.merge(my_claim);

        assert_eq!(mine.all(), theirs.all());
        assert_eq!(mine.all()[0].owner, Some(robin));
    }

    #[test]
    fn a_task_in_progress_belongs_to_its_owner() {
        let (robin, alex) = (owner("Robin"), owner("Alex"));
        let mut board = Board::default();
        let task = board.draft(&robin, details("Login page", &[])).unwrap();
        board.merge(task.clone());
        board.merge(claim(&board, &task.id, &robin).unwrap());

        for action in [Action::Claim, Action::Done, Action::Release, Action::Edit] {
            let result = board.change(&task.id, action, &alex, false, Details::default());
            assert!(matches!(result, Err(LinkError::Conflict(_))), "{action:?}");
        }
        assert!(board.change(&task.id, Action::Done, &robin, false, Details::default()).is_ok());
    }

    #[test]
    fn refuses_files_the_other_side_is_changing() {
        let (robin, alex) = (owner("Robin"), owner("Alex"));
        let mut board = Board::default();
        let first = board.draft(&robin, details("Server", &["src/server/"])).unwrap();
        let second = board.draft(&robin, details("Routes", &["SRC\\server\\routes.rs"])).unwrap();
        let third = board.draft(&robin, details("Client", &["src/server-client.rs"])).unwrap();
        for task in [&first, &second, &third] {
            board.merge(task.clone());
        }
        board.merge(claim(&board, &first.id, &robin).unwrap());

        assert!(matches!(claim(&board, &second.id, &alex), Err(LinkError::Conflict(_))));
        assert!(claim(&board, &second.id, &robin).is_ok());
        assert!(claim(&board, &third.id, &alex).is_ok());
    }

    #[test]
    fn only_humans_remove_tasks_and_removed_tasks_stay_removed() {
        let robin = owner("Robin");
        let mut board = Board::default();
        let task = board.draft(&robin, details("Old idea", &[])).unwrap();
        board.merge(task.clone());
        assert!(board.change(&task.id, Action::Remove, &robin, false, Details::default()).is_err());

        let removed = board.change(&task.id, Action::Remove, &robin, true, Details::default()).unwrap();
        assert!(board.merge(removed));
        assert!(!board.merge(task));
        assert_eq!(board.visible().count(), 0);
    }

    #[test]
    fn ignores_malformed_tasks_from_outside() {
        let robin = owner("Robin");
        let mut board = Board::default();
        let mut task = board.draft(&robin, details("Fine", &[])).unwrap();
        task.id = "t-é1234".into();
        assert!(!board.merge(task));
    }
}
