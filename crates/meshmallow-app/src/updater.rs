//! The updater worker owns all network, hashing, download and installer work.
//! Browser builds have no installed package to replace: there the updater
//! reports itself disabled and starts no worker.
#[cfg(not(target_family = "wasm"))]
use meshmallow_update::{Candidate, Preferences};
use std::{path::PathBuf, sync::mpsc};

/// The native update preferences' fields, so the update UI builds unchanged.
#[cfg(target_family = "wasm")]
#[derive(Clone, Debug, Default)]
pub(crate) struct Preferences {
    pub automatic_checks: bool,
    pub automatic_downloads: bool,
    pub skipped_version: Option<String>,
}

#[cfg(target_family = "wasm")]
impl Preferences {
    fn load(_: &std::path::Path) -> anyhow::Result<Self> {
        Ok(Self::default())
    }

    fn save(&self, _: &std::path::Path) -> anyhow::Result<()> {
        anyhow::bail!("Update preferences are not stored in the browser")
    }
}

/// Whether this process can replace itself with a newer release.
#[cfg(not(target_family = "wasm"))]
fn installed() -> anyhow::Result<()> {
    meshmallow_update::installed_version().map(|_| ())
}

#[cfg(target_family = "wasm")]
fn installed() -> anyhow::Result<()> {
    anyhow::bail!("Updates are not available in the browser.")
}

#[cfg(not(target_family = "wasm"))]
pub(crate) use meshmallow_update::may_restart;

/// The browser never restarts into an update.
#[cfg(target_family = "wasm")]
pub(crate) fn may_restart(_: bool, _: bool, _: bool, _: (u64, u64), _: (u64, u64)) -> bool {
    false
}

#[derive(Clone, Debug)]
pub(crate) enum State {
    Disabled(String),
    Idle,
    Checking,
    Available(String),
    Downloading(i16),
    Ready(String),
    Installing,
    Failed(String),
}

impl State {
    pub fn label(&self) -> String {
        match self {
            Self::Disabled(reason) => reason.clone(),
            Self::Idle => "No update pending".into(),
            Self::Checking => "Checking for updates…".into(),
            Self::Available(version) => format!("Meshmallow {version} is available"),
            Self::Downloading(progress) => format!("Downloading update · {progress}%"),
            Self::Ready(version) => format!("Meshmallow {version} is ready to install"),
            Self::Installing => "Restarting Meshmallow…".into(),
            Self::Failed(error) => format!("Update failed: {error}"),
        }
    }
}

enum Request {
    Check {
        manual: bool,
        preferences: Preferences,
    },
    Download,
    Install(Vec<String>),
}

pub(crate) enum Event {
    State(State),
    Exit,
}

pub(crate) struct Updater {
    pub state: State,
    pub preferences: Preferences,
    pub open: bool,
    pub restart_pending: bool,
    busy: bool,
    path: Option<PathBuf>,
    requests: mpsc::Sender<Request>,
}

impl Updater {
    pub fn new(path: Option<PathBuf>, enabled: bool) -> (Self, async_channel::Receiver<Event>) {
        let (requests, incoming) = mpsc::channel();
        let (events, receiver) = async_channel::unbounded();
        let loaded = path.as_deref().map(Preferences::load).transpose();
        let (preferences, error) = match loaded {
            Ok(p) => (p.unwrap_or_default(), None),
            Err(error) => (
                Preferences {
                    automatic_checks: false,
                    automatic_downloads: false,
                    skipped_version: None,
                },
                Some(format!("Could not load update preferences: {error:#}")),
            ),
        };
        let available = if enabled {
            installed()
        } else {
            Err(anyhow::anyhow!("Updates are disabled for this session."))
        };
        let state = match available {
            Ok(()) => {
                #[cfg(not(target_family = "wasm"))]
                std::thread::spawn(move || run(incoming, events));
                #[cfg(target_family = "wasm")]
                let _ = (incoming, events);
                error.map(State::Failed).unwrap_or(State::Idle)
            }
            Err(error) => State::Disabled(format!("{error:#}")),
        };
        (
            Self {
                state,
                preferences,
                open: false,
                restart_pending: false,
                busy: false,
                path,
                requests,
            },
            receiver,
        )
    }

    pub fn check(&mut self, manual: bool) {
        if self.busy
            || matches!(
                self.state,
                State::Disabled(_) | State::Ready(_) | State::Available(_)
            )
        {
            return;
        }
        if !manual && !self.preferences.automatic_checks {
            return;
        }
        self.busy = true;
        self.state = State::Checking;
        if self
            .requests
            .send(Request::Check {
                manual,
                preferences: self.preferences.clone(),
            })
            .is_err()
        {
            self.receive(State::Failed("Updater is unavailable".into()));
        }
    }

    pub fn download(&mut self) {
        if self.busy || !matches!(self.state, State::Available(_)) {
            return;
        }
        self.busy = true;
        self.state = State::Downloading(0);
        if self.requests.send(Request::Download).is_err() {
            self.receive(State::Failed("Updater is unavailable".into()));
        }
    }

    pub fn install(&mut self, args: Vec<String>) {
        self.busy = true;
        self.state = State::Installing;
        if self.requests.send(Request::Install(args)).is_err() {
            self.receive(State::Failed("Updater is unavailable".into()));
        }
    }

    pub fn receive(&mut self, state: State) {
        self.busy = matches!(
            state,
            State::Checking | State::Downloading(_) | State::Installing
        );
        if matches!(state, State::Failed(_)) {
            self.restart_pending = false;
        }
        self.state = state;
    }

    pub fn save_preferences(&mut self) {
        let result = self
            .path
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("No preference directory available"))
            .and_then(|path| self.preferences.save(path));
        if let Err(error) = result {
            self.receive(State::Failed(format!(
                "Could not save preferences: {error:#}"
            )));
        }
    }

    pub fn skip(&mut self) {
        if let State::Ready(version) | State::Available(version) = &self.state {
            self.preferences.skipped_version = Some(version.clone());
            self.state = State::Idle;
            self.open = false;
            self.save_preferences();
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn run(requests: mpsc::Receiver<Request>, events: async_channel::Sender<Event>) {
    let mut candidate: Option<Candidate> = None;
    for request in requests {
        let result = (|| -> anyhow::Result<()> {
            match request {
                Request::Check {
                    manual,
                    preferences,
                } => {
                    candidate = Candidate::check()?;
                    if let Some(update) = &candidate {
                        if !manual
                            && preferences.skipped_version.as_deref() == Some(update.version())
                        {
                            events.send_blocking(Event::State(State::Idle))?;
                        } else if preferences.automatic_downloads {
                            download(update, &events)?;
                        } else {
                            events.send_blocking(Event::State(State::Available(
                                update.version().into(),
                            )))?;
                        }
                    } else {
                        events.send_blocking(Event::State(State::Idle))?;
                    }
                }
                Request::Download => {
                    if let Some(update) = &candidate {
                        download(update, &events)?;
                    }
                }
                Request::Install(args) => {
                    let update = candidate
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("No verified update is ready"))?;
                    update.install_after_exit(args)?;
                    events.send_blocking(Event::Exit)?;
                }
            }
            Ok(())
        })();
        if let Err(error) = result
            && events
                .send_blocking(Event::State(State::Failed(format!("{error:#}"))))
                .is_err()
        {
            break;
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn download(update: &Candidate, events: &async_channel::Sender<Event>) -> anyhow::Result<()> {
    events.send_blocking(Event::State(State::Downloading(0)))?;
    let (progress, incoming) = mpsc::channel();
    let output = events.clone();
    let forward = std::thread::spawn(move || {
        for percent in incoming {
            if output
                .send_blocking(Event::State(State::Downloading(percent)))
                .is_err()
            {
                break;
            }
        }
    });
    let result = update.download(progress);
    let _ = forward.join();
    result?;
    events.send_blocking(Event::State(State::Ready(update.version().into())))?;
    Ok(())
}
