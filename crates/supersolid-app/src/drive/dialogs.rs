//! File dialogs of a driven run. The Mac's own panels are other windows, in
//! another process, so the script answers in their place: what it chooses is
//! checked as the panel would, and goes back to the app the same way.
use anyhow::{Result, bail, ensure};
use futures::channel::oneshot;
use gpui::PathPromptOptions;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
};

thread_local! {
    static DIALOGS: RefCell<Option<Dialogs>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Dialogs {
    /// Where a name without a folder goes.
    folder: PathBuf,
    /// `None` cancels.
    answers: VecDeque<Option<PathBuf>>,
    open: Option<Open>,
    /// What has been answered since the script was last told.
    answered: Vec<Value>,
}

struct Open {
    ask: Ask,
    about: Value,
}

enum Ask {
    Choose {
        reply: oneshot::Sender<Result<Option<Vec<PathBuf>>>>,
        files: bool,
        directories: bool,
    },
    Save {
        reply: oneshot::Sender<Result<Option<PathBuf>>>,
    },
}

/// From now on every dialog is answered by the script.
pub(super) fn take_over(folder: &Path) {
    DIALOGS.set(Some(Dialogs {
        folder: folder.to_owned(),
        ..Dialogs::default()
    }));
}

/// The app asks for files. `None` when no script is driving.
pub(crate) fn choose(
    options: &PathPromptOptions,
) -> Option<oneshot::Receiver<Result<Option<Vec<PathBuf>>>>> {
    let (reply, receiver) = oneshot::channel();
    let wanted = match (options.files, options.directories) {
        (true, true) => "a file or a folder",
        (true, false) => "a file",
        (false, _) => "a folder",
    };
    let about = json!({
        "kind": "open",
        "choose": wanted,
        "title": options.prompt.as_ref().map(ToString::to_string),
    });
    open(Open {
        ask: Ask::Choose {
            reply,
            files: options.files,
            directories: options.directories,
        },
        about,
    })?;
    Some(receiver)
}

/// The app asks where to save. `None` when no script is driving.
pub(crate) fn save(
    directory: &Path,
    suggested: Option<&str>,
) -> Option<oneshot::Receiver<Result<Option<PathBuf>>>> {
    let (reply, receiver) = oneshot::channel();
    let about = json!({
        "kind": "save",
        "suggested_name": suggested,
        "folder": directory.display().to_string(),
    });
    open(Open {
        ask: Ask::Save { reply },
        about,
    })?;
    Some(receiver)
}

fn open(dialog: Open) -> Option<()> {
    DIALOGS.with_borrow_mut(|dialogs| {
        let dialogs = dialogs.as_mut()?;
        dialogs.open = Some(dialog);
        if let Some(answer) = dialogs.answers.pop_front()
            && let Err(error) = dialogs.reply(answer)
            && let Some(open) = &mut dialogs.open
        {
            open.about["problem"] = json!(format!("{error:#}"));
        }
        Some(())
    })
}

/// Answers the open dialog, or the next one.
pub(super) fn answer(path: Option<&str>) -> Result<()> {
    DIALOGS.with_borrow_mut(|dialogs| {
        let dialogs = dialogs.get_or_insert_with(Dialogs::default);
        let path = path.map(|path| {
            let path = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
                (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
                _ => PathBuf::from(path),
            };
            dialogs.folder.join(path)
        });
        if dialogs.open.is_some() {
            return dialogs.reply(path);
        }
        dialogs.answers.push_back(path);
        Ok(())
    })
}

/// The dialog the app is waiting for.
pub(super) fn waiting() -> Option<Value> {
    DIALOGS.with_borrow(|dialogs| Some(dialogs.as_ref()?.open.as_ref()?.about.clone()))
}

/// The dialogs answered since the last call.
pub(super) fn answered() -> Vec<Value> {
    DIALOGS.with_borrow_mut(|dialogs| {
        dialogs
            .as_mut()
            .map(|dialogs| std::mem::take(&mut dialogs.answered))
            .unwrap_or_default()
    })
}

impl Dialogs {
    /// Gives the open dialog its answer, or says why the panel would not let
    /// the person choose it, and stays open.
    fn reply(&mut self, path: Option<PathBuf>) -> Result<()> {
        let Some(open) = &self.open else {
            return Ok(());
        };
        let mut note = open.about.clone();
        if let Some(path) = &path {
            match &open.ask {
                Ask::Choose {
                    files, directories, ..
                } => {
                    let Ok(found) = std::fs::metadata(path) else {
                        bail!("there is nothing at {} to choose", path.display());
                    };
                    ensure!(
                        if found.is_dir() { *directories } else { *files },
                        "{} is {}, and this dialog asks for {}",
                        path.display(),
                        if found.is_dir() { "a folder" } else { "a file" },
                        open.about["choose"].as_str().unwrap_or("something else"),
                    );
                }
                Ask::Save { .. } => {
                    ensure!(
                        !path.is_dir(),
                        "{} is a folder; the name of a file is missing",
                        path.display()
                    );
                    let folder = path.parent().unwrap_or(Path::new("/"));
                    ensure!(
                        folder.is_dir(),
                        "the folder {} does not exist",
                        folder.display()
                    );
                    if path.exists() {
                        note["replaces_a_file"] = json!(true);
                    }
                }
            }
        }
        note["answer"] = match &path {
            Some(path) => json!(path.display().to_string()),
            None => json!("cancel"),
        };
        self.answered.push(note);
        if let Some(open) = self.open.take() {
            // The app may have gone on without the answer, as it may with a
            // panel that is still open.
            match open.ask {
                Ask::Choose { reply, .. } => {
                    let _ = reply.send(Ok(path.map(|path| vec![path])));
                }
                Ask::Save { reply } => {
                    let _ = reply.send(Ok(path));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask_to_open(files: bool) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        choose(&PathPromptOptions {
            files,
            directories: !files,
            multiple: false,
            prompt: None,
        })
        .unwrap()
    }

    #[test]
    fn nothing_changes_while_no_script_is_driving() {
        DIALOGS.set(None);
        assert!(save(Path::new("/tmp"), Some("a.stl")).is_none());
        assert_eq!(waiting(), None);
    }

    #[test]
    fn an_answer_given_ahead_is_used_once_and_the_next_dialog_waits() {
        let folder = std::env::temp_dir();
        take_over(&folder);
        answer(Some("plate.stl")).unwrap();
        let mut first = save(&folder, Some("part.stl")).unwrap();
        let chosen = first.try_recv().unwrap().unwrap().unwrap();
        assert_eq!(chosen, Some(folder.join("plate.stl")));
        assert_eq!(answered().len(), 1);
        assert!(answered().is_empty());

        let mut second = save(&folder, Some("part.stl")).unwrap();
        assert!(second.try_recv().unwrap().is_none());
        assert_eq!(waiting().unwrap()["suggested_name"], json!("part.stl"));
        answer(None).unwrap();
        assert_eq!(second.try_recv().unwrap().unwrap().unwrap(), None);
        assert_eq!(waiting(), None);
    }

    #[test]
    fn what_a_panel_would_refuse_leaves_the_dialog_open() {
        let folder = std::env::temp_dir();
        take_over(&folder);
        let mut receiver = ask_to_open(true);
        let error = answer(Some("no such file.stl")).unwrap_err();
        assert!(error.to_string().contains("there is nothing at"));
        let error = answer(folder.to_str()).unwrap_err();
        assert!(error.to_string().contains("is a folder"), "{error}");
        assert!(receiver.try_recv().unwrap().is_none());
        assert!(waiting().is_some());

        answer(Some("no such folder/part.stl")).unwrap_err();
        answer(None).unwrap();
        // An answer given ahead that cannot be taken says so when it matters.
        answer(Some("missing.step")).unwrap();
        let _receiver = ask_to_open(true);
        let problem = waiting().unwrap()["problem"].clone();
        assert!(problem.as_str().unwrap().contains("missing.step"));
    }
}
