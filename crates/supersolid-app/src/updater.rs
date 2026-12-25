//! The updater worker owns all network, hashing, download and installer work.
//! Browser builds have no installed package to replace: there the updater
//! reports itself disabled and starts no worker.
#[cfg(not(target_family = "wasm"))]
use std::collections::VecDeque;
use std::{path::PathBuf, sync::mpsc};
#[cfg(not(target_family = "wasm"))]
use supersolid_update::{Candidate, Preferences};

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
    supersolid_update::installed_version().map(|_| ())
}

#[cfg(target_family = "wasm")]
fn installed() -> anyhow::Result<()> {
    anyhow::bail!("Updates are not available in the browser.")
}

#[cfg(not(target_family = "wasm"))]
pub(crate) use supersolid_update::{may_restart, other_copies_running};

#[cfg(target_family = "wasm")]
pub(crate) fn other_copies_running() -> bool {
    false
}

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
            Self::Available(version) => format!("Supersolid {version} is available"),
            Self::Downloading(progress) => format!("Downloading update · {progress}%"),
            Self::Ready(version) => format!("Supersolid {version} is ready to install"),
            Self::Installing => "Restarting Supersolid…".into(),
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
    /// Why the last check failed, while an earlier update is still on offer.
    pub check_error: Option<String>,
    busy: bool,
    /// The update on offer when the running check began. It stays on offer
    /// unless the check finds something else.
    offered: Option<State>,
    /// The user asked for the running check, which overrides a skipped version.
    manual: bool,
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
                std::thread::spawn(move || run(incoming, events, Candidate::check));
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
                check_error: None,
                busy: false,
                offered: None,
                manual: false,
                path,
                requests,
            },
            receiver,
        )
    }

    /// Look for a newer release, also while one is already on offer: that
    /// one may have been superseded.
    pub fn check(&mut self, manual: bool) {
        if self.busy || matches!(self.state, State::Disabled(_)) {
            return;
        }
        if !manual && (!self.preferences.automatic_checks || self.restart_pending) {
            return;
        }
        self.busy = true;
        self.manual = manual;
        self.check_error = None;
        if self.offer().is_some() {
            self.offered = Some(self.state.clone());
        }
        // A background check leaves the offer on screen.
        if manual || self.offered.is_none() {
            self.state = State::Checking;
        }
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

    /// The version on offer, whether or not it has been downloaded.
    fn offer(&self) -> Option<&str> {
        match &self.state {
            State::Ready(version) | State::Available(version) => Some(version),
            _ => None,
        }
    }

    /// The state in words, for the Updates dialog.
    pub fn status(&self) -> String {
        match &self.check_error {
            Some(error) => format!(
                "{} · Could not check for a newer version: {error}",
                self.state.label()
            ),
            None => self.state.label(),
        }
    }

    pub fn download(&mut self) {
        if !matches!(self.state, State::Available(_)) {
            return;
        }
        self.busy = true;
        self.state = State::Downloading(0);
        if self.requests.send(Request::Download).is_err() {
            self.receive(State::Failed("Updater is unavailable".into()));
        }
    }

    /// Install the update that is ready. A background check still running
    /// has nothing more to say: the worker drops its answer.
    pub fn install(&mut self, args: Vec<String>) {
        self.busy = true;
        self.offered = None;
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
        self.state = match (state, &self.offered) {
            (State::Failed(error), Some(offered)) => {
                self.check_error = Some(error);
                offered.clone()
            }
            (state, _) => state,
        };
        if !self.busy {
            self.offered = None;
        }
        // The user can skip the version while a background check finds it.
        if !self.manual
            && self.offer().is_some()
            && self.offer() == self.preferences.skipped_version.as_deref()
        {
            self.state = State::Idle;
        }
        if matches!(self.state, State::Failed(_)) {
            self.restart_pending = false;
        }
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
        if let Some(version) = self.offer().map(str::to_owned) {
            self.preferences.skipped_version = Some(version);
            self.state = State::Idle;
            self.open = false;
            self.save_preferences();
        }
    }
}

/// A release the worker can fetch and install.
#[cfg(not(target_family = "wasm"))]
trait Release {
    fn version(&self) -> &str;
    fn download(&self, progress: mpsc::Sender<i16>) -> anyhow::Result<()>;
    fn install_after_exit(&self, args: Vec<String>) -> anyhow::Result<()>;
}

#[cfg(not(target_family = "wasm"))]
impl Release for Candidate {
    fn version(&self) -> &str {
        Candidate::version(self)
    }

    fn download(&self, progress: mpsc::Sender<i16>) -> anyhow::Result<()> {
        Candidate::download(self, progress)
    }

    fn install_after_exit(&self, args: Vec<String>) -> anyhow::Result<()> {
        Candidate::install_after_exit(self, args)
    }
}

/// The worker. A release stays on offer until a check finds another one or
/// none: a failed check, or a failed download of a newer release, keeps it.
/// Only what has been downloaded can be installed, which is not always the
/// newest release known.
#[cfg(not(target_family = "wasm"))]
fn run<R: Release>(
    requests: mpsc::Receiver<Request>,
    events: async_channel::Sender<Event>,
    mut check: impl FnMut() -> anyhow::Result<Option<R>>,
) {
    let mut available: Option<R> = None;
    let mut ready: Option<R> = None;
    let mut waiting = VecDeque::new();
    while let Some(request) = waiting.pop_front().or_else(|| requests.recv().ok()) {
        let result = (|| -> anyhow::Result<()> {
            match request {
                Request::Check {
                    manual,
                    preferences,
                } => {
                    let found = check();
                    // The user chose to restart meanwhile, with the editor
                    // locked until it does: no time to fetch another release.
                    waiting.extend(requests.try_iter());
                    if waiting.iter().any(|r| matches!(r, Request::Install(_))) {
                        return Ok(());
                    }
                    let Some(update) = found? else {
                        available = None;
                        ready = None;
                        events.send_blocking(Event::State(State::Idle))?;
                        return Ok(());
                    };
                    let version = update.version().to_owned();
                    let skipped =
                        !manual && preferences.skipped_version.as_deref() == Some(&version);
                    let downloaded = ready.as_ref().is_some_and(|r| r.version() == version);
                    events.send_blocking(Event::State(if skipped {
                        available = Some(update);
                        State::Idle
                    } else if downloaded {
                        available = None;
                        State::Ready(version)
                    } else if preferences.automatic_downloads {
                        download(&update, &events)?;
                        available = None;
                        ready = Some(update);
                        State::Ready(version)
                    } else {
                        available = Some(update);
                        State::Available(version)
                    }))?;
                }
                Request::Download => {
                    if let Some(update) = &available {
                        download(update, &events)?;
                        ready = available.take();
                    }
                    if let Some(update) = &ready {
                        let version = update.version().into();
                        events.send_blocking(Event::State(State::Ready(version)))?;
                    }
                }
                Request::Install(args) => {
                    let update = ready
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
fn download(update: &impl Release, events: &async_channel::Sender<Event>) -> anyhow::Result<()> {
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
    result
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::{Event, Preferences, Release, State, Updater, run};
    use anyhow::{Result, bail};
    use std::sync::{Arc, Mutex, mpsc};

    /// What GitHub offers, and whether the network works.
    #[derive(Default)]
    struct Server {
        latest: Option<&'static str>,
        offline: bool,
        broken_downloads: bool,
        downloaded: Vec<&'static str>,
        installed: Option<String>,
    }

    struct Fake(&'static str, Arc<Mutex<Server>>);

    impl Release for Fake {
        fn version(&self) -> &str {
            self.0
        }

        fn download(&self, progress: mpsc::Sender<i16>) -> Result<()> {
            progress.send(50)?;
            let mut server = self.1.lock().unwrap();
            if server.broken_downloads {
                bail!("connection lost");
            }
            server.downloaded.push(self.0);
            Ok(())
        }

        fn install_after_exit(&self, _: Vec<String>) -> Result<()> {
            self.1.lock().unwrap().installed = Some(self.0.into());
            Ok(())
        }
    }

    /// An updater with its worker on a thread, as in the application.
    struct Session {
        updater: Updater,
        events: async_channel::Receiver<Event>,
        server: Arc<Mutex<Server>>,
    }

    impl Session {
        fn new(automatic_downloads: bool) -> Self {
            let server = Arc::new(Mutex::new(Server::default()));
            let (requests, incoming) = mpsc::channel();
            let (sender, events) = async_channel::unbounded();
            let source = server.clone();
            std::thread::spawn(move || {
                run(incoming, sender, || {
                    let server = source.lock().unwrap();
                    if server.offline {
                        bail!("no network");
                    }
                    Ok(server.latest.map(|version| Fake(version, source.clone())))
                })
            });
            Self {
                updater: Updater {
                    state: State::Idle,
                    preferences: Preferences {
                        automatic_downloads,
                        ..Default::default()
                    },
                    open: false,
                    restart_pending: false,
                    check_error: None,
                    busy: false,
                    offered: None,
                    manual: false,
                    path: None,
                    requests,
                },
                events,
                server,
            }
        }

        /// Publish `version`, check, and return every state shown until the
        /// updater is idle again.
        fn check(&mut self, version: &'static str, manual: bool) -> Vec<String> {
            self.server.lock().unwrap().latest = Some(version);
            self.updater.check(manual);
            self.settle()
        }

        fn settle(&mut self) -> Vec<String> {
            let mut shown = vec![format!("{:?}", self.updater.state)];
            while self.updater.busy {
                match self.events.recv_blocking().unwrap() {
                    Event::State(state) => self.updater.receive(state),
                    Event::Exit => break,
                }
                shown.push(format!("{:?}", self.updater.state));
            }
            shown.dedup();
            shown
        }
    }

    #[test]
    fn check_now_replaces_a_ready_update_with_a_newer_one() {
        let mut session = Session::new(true);
        session.check("0.3.0", false);
        assert!(matches!(&session.updater.state, State::Ready(v) if v == "0.3.0"));
        let shown = session.check("0.3.1", true);
        assert_eq!(shown.first().unwrap(), "Checking");
        assert_eq!(shown.last().unwrap(), "Ready(\"0.3.1\")");
        session.updater.install(Vec::new());
        session.settle();
        assert_eq!(
            session.server.lock().unwrap().installed.as_deref(),
            Some("0.3.1")
        );
    }

    #[test]
    fn a_background_check_finds_a_newer_release_without_hiding_the_offer() {
        for automatic_downloads in [true, false] {
            let mut session = Session::new(automatic_downloads);
            session.check("0.3.0", false);
            let offer = format!("{:?}", session.updater.state);
            // Nothing newer: the offer never leaves the screen.
            assert_eq!(session.check("0.3.0", false), [offer.as_str()]);
            session.server.lock().unwrap().offline = true;
            assert_eq!(session.check("0.3.0", false), [offer.as_str()]);
            assert!(session.updater.status().contains("no network"));
            session.server.lock().unwrap().offline = false;
            session.check("0.3.1", false);
            assert_eq!(
                format!("{:?}", session.updater.state),
                offer.replace("0.3.0", "0.3.1")
            );
            assert!(session.updater.check_error.is_none());
        }
    }

    #[test]
    fn a_newer_release_that_does_not_download_leaves_the_ready_one() {
        let mut session = Session::new(true);
        session.check("0.3.0", false);
        session.server.lock().unwrap().broken_downloads = true;
        session.check("0.3.1", true);
        assert!(matches!(&session.updater.state, State::Ready(v) if v == "0.3.0"));
        session.updater.install(Vec::new());
        session.settle();
        assert_eq!(
            session.server.lock().unwrap().installed.as_deref(),
            Some("0.3.0")
        );
    }

    #[test]
    fn downloads_and_skips_work_during_a_background_check() {
        let mut session = Session::new(false);
        session.check("0.3.0", false);
        session.updater.check(false);
        session.updater.download();
        assert!(matches!(session.updater.state, State::Downloading(_)));
        while !matches!(session.updater.state, State::Ready(_)) {
            if let Event::State(state) = session.events.recv_blocking().unwrap() {
                session.updater.receive(state);
            }
        }

        session.updater.check(false);
        session.updater.preferences.skipped_version = Some("0.3.0".into());
        session.updater.state = State::Idle;
        assert_eq!(session.settle(), ["Idle"]);
        // Asking for it brings the skipped version back.
        session.check("0.3.0", true);
        assert!(matches!(&session.updater.state, State::Ready(v) if v == "0.3.0"));
    }

    #[test]
    fn restarting_during_a_background_check_installs_what_is_ready_at_once() {
        for (automatic_downloads, online) in [(true, true), (false, true), (true, false)] {
            let mut session = Session::new(automatic_downloads);
            session.check("0.3.0", false);
            session.updater.download();
            session.settle();
            {
                // The check gets its answer only after the restart was chosen.
                let mut server = session.server.lock().unwrap();
                server.latest = Some("0.3.1");
                server.offline = !online;
                session.updater.check(false);
                session.updater.restart_pending = true;
                session.updater.install(Vec::new());
            }
            assert_eq!(session.settle(), ["Installing"]);
            let server = session.server.lock().unwrap();
            assert_eq!(server.installed.as_deref(), Some("0.3.0"));
            assert_eq!(server.downloaded, ["0.3.0"]);
        }
    }

    #[test]
    fn a_failed_install_unlocks_the_editor_although_a_check_was_running() {
        let mut session = Session::new(true);
        session.check("0.3.0", false);
        session.updater.check(false);
        session.updater.restart_pending = true;
        session.updater.install(Vec::new());
        session
            .updater
            .receive(State::Failed("cannot start the installer".into()));
        assert!(matches!(session.updater.state, State::Failed(_)));
        assert!(!session.updater.restart_pending);
    }

    #[test]
    fn background_checks_stop_once_a_restart_is_under_way() {
        let mut session = Session::new(true);
        session.check("0.3.0", false);
        session.updater.restart_pending = true;
        assert_eq!(session.check("0.3.1", false), ["Ready(\"0.3.0\")"]);
        assert!(!session.updater.busy);
        assert_eq!(session.server.lock().unwrap().downloaded, ["0.3.0"]);
    }

    #[test]
    fn a_withdrawn_release_is_no_longer_offered() {
        let mut session = Session::new(true);
        session.check("0.3.0", false);
        session.server.lock().unwrap().latest = None;
        session.updater.check(true);
        session.settle();
        assert!(matches!(session.updater.state, State::Idle));
    }

    #[test]
    fn a_failed_first_check_is_reported_as_before() {
        let mut session = Session::new(true);
        session.server.lock().unwrap().offline = true;
        session.updater.restart_pending = true;
        session.updater.check(true);
        session.settle();
        assert!(matches!(&session.updater.state, State::Failed(e) if e == "no network"));
        assert!(!session.updater.restart_pending);
    }
}
