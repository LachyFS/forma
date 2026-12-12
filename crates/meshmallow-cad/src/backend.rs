//! A backend-agnostic CAD host API.
//!
//! Applications queue [`Job`]s and receive [`HostEvent`]s through a sink,
//! whichever backend answers them:
//!
//! - [`CadHost`](crate::host::CadHost), the native default: a host thread
//!   drives an isolated worker process with timeouts and restarts, so a
//!   kernel crash or hang costs one feature, not the editor.
//! - [`InProcessHost`]: the same requests answered in this process by the
//!   same handler ([`crate::worker::handle`]) and turned into the same
//!   events by the same host logic, without threads. The browser uses it;
//!   natively it suits tests and command-line tools.
//!
//! [`default_backend`] picks the process host natively and the in-process
//! host in the browser.
//!
//! # In-process limits
//!
//! There is no isolation. A kernel panic is caught and reported natively,
//! but in the browser (`wasm32-unknown-unknown` builds abort on panic) it
//! traps the WebAssembly instance and the page must be reloaded. A kernel
//! hang freezes the calling thread, and no timeout can interrupt it. Each
//! job runs to completion once started: the host yields to the event loop
//! between jobs (with a scheduler), not inside one, so a long regeneration
//! blocks the page while it runs. The test-only failure injections that
//! would hang or exit the process are ignored.
use crate::host::{HostEvent, Job, Runner};
use crate::protocol::{DebugAction, RegenRequest};
use meshmallow_core::PartData;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

/// What an application needs from a CAD host. Results arrive through the
/// sink the backend was created with, in submission order.
pub trait CadBackend {
    /// Queue a job without blocking. A queued regeneration of the same part
    /// is replaced by the newer one.
    fn submit(&self, job: Job);

    /// Queue a regeneration of `part`, reported under `part_id`.
    fn regenerate(&self, part_id: u64, part: PartData) {
        self.submit(Job::Regenerate(RegenRequest {
            part_id,
            part,
            skip: Vec::new(),
        }));
    }

    /// Jobs waiting behind the current one.
    fn pending(&self) -> usize;

    /// Drop queued work and release the backend's resources. Safe to call
    /// more than once; later submissions are ignored.
    fn shutdown(&self);
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
impl CadBackend for crate::host::CadHost {
    fn submit(&self, job: Job) {
        crate::host::CadHost::submit(self, job);
    }

    fn pending(&self) -> usize {
        crate::host::CadHost::pending(self)
    }

    fn shutdown(&self) {
        crate::host::CadHost::shutdown(self);
    }
}

/// Defers a task to the embedder's event loop; see
/// [`InProcessHost::with_scheduler`].
pub type Scheduler = Box<dyn Fn(Box<dyn FnOnce()>)>;

/// Answers jobs in this process, on the thread that drives it. See the
/// [module documentation](self) for what that gives up.
///
/// Without a scheduler, nothing runs until [`step`](Self::step) or
/// [`run_until_idle`](Self::run_until_idle) is called. With one, the host
/// runs one job per scheduled task and reschedules itself while work
/// remains, so the event loop gets a turn between jobs.
pub struct InProcessHost {
    inner: Rc<Inner>,
}

struct Inner {
    queue: RefCell<VecDeque<Job>>,
    runner: RefCell<Runner>,
    sink: Box<dyn Fn(HostEvent)>,
    scheduler: Option<Scheduler>,
    /// A task is scheduled and has not run yet.
    scheduled: Cell<bool>,
    stopped: Cell<bool>,
}

impl InProcessHost {
    /// A host driven by explicit [`step`](Self::step) calls.
    pub fn new(sink: impl Fn(HostEvent) + 'static) -> Self {
        Self::build(Box::new(sink), None)
    }

    /// A host that runs itself through `schedule`, which must run the task
    /// it is given later, from the event loop (for example with
    /// `setTimeout(task, 0)` in the browser), never before returning.
    pub fn with_scheduler(
        sink: impl Fn(HostEvent) + 'static,
        schedule: impl Fn(Box<dyn FnOnce()>) + 'static,
    ) -> Self {
        Self::build(Box::new(sink), Some(Box::new(schedule)))
    }

    fn build(sink: Box<dyn Fn(HostEvent)>, scheduler: Option<Scheduler>) -> Self {
        Self {
            inner: Rc::new(Inner {
                queue: RefCell::new(VecDeque::new()),
                runner: RefCell::new(Runner::in_process()),
                sink,
                scheduler,
                scheduled: Cell::new(false),
                stopped: Cell::new(false),
            }),
        }
    }

    /// Run the next queued job to completion. Returns whether more jobs
    /// are queued. A call from inside the sink, while a job is running,
    /// does nothing.
    pub fn step(&self) -> bool {
        Inner::step(&self.inner)
    }

    /// Run queued jobs, including any the sink submits, until none remain.
    pub fn run_until_idle(&self) {
        while self.step() {}
    }
}

impl Inner {
    fn step(this: &Rc<Self>) -> bool {
        let Ok(mut runner) = this.runner.try_borrow_mut() else {
            return true;
        };
        let job = this.queue.borrow_mut().pop_front();
        if let Some(job) = job {
            // The queue is not borrowed here, so the sink may submit more.
            runner.dispatch(job, &*this.sink);
        }
        drop(runner);
        !this.stopped.get() && !this.queue.borrow().is_empty()
    }

    fn schedule(this: &Rc<Self>) {
        let Some(scheduler) = &this.scheduler else {
            return;
        };
        if this.stopped.get() || this.scheduled.replace(true) {
            return;
        }
        // A weak handle: a task that outlives the host does nothing.
        let weak: Weak<Self> = Rc::downgrade(this);
        scheduler(Box::new(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.scheduled.set(false);
            if Self::step(&inner) {
                Self::schedule(&inner);
            }
        }));
    }
}

impl CadBackend for InProcessHost {
    fn submit(&self, job: Job) {
        if self.inner.stopped.get() {
            return;
        }
        // These would hang or exit the process the editor itself runs in.
        if let Job::Debug {
            action: DebugAction::Hang { .. } | DebugAction::Abort { .. } | DebugAction::BadFrame,
            ..
        } = job
        {
            return;
        }
        {
            let mut queue = self.inner.queue.borrow_mut();
            if let Job::Regenerate(request) = &job {
                queue.retain(|queued| {
                    !matches!(queued, Job::Regenerate(old) if old.part_id == request.part_id)
                });
            }
            queue.push_back(job);
        }
        Inner::schedule(&self.inner);
    }

    fn pending(&self) -> usize {
        self.inner.queue.borrow().len()
    }

    fn shutdown(&self) {
        self.inner.stopped.set(true);
        self.inner.queue.borrow_mut().clear();
    }
}

impl Drop for InProcessHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The backend Meshmallow uses on this target: the crash-isolated worker
/// process (`meshmallow --cad-worker`, the current executable) natively.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub fn default_backend(
    sink: impl Fn(HostEvent) + Send + 'static,
) -> std::io::Result<Box<dyn CadBackend>> {
    use crate::host::{CadHost, HostConfig, WorkerMode};
    let mode = WorkerMode::current_exe()?;
    Ok(Box::new(CadHost::new(HostConfig::new(mode), sink)))
}

/// The backend Meshmallow uses on this target: in the browser, an
/// [`InProcessHost`] that runs one job per `setTimeout(…, 0)` task on the
/// page's main thread.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub fn default_backend(
    sink: impl Fn(HostEvent) + Send + 'static,
) -> std::io::Result<Box<dyn CadBackend>> {
    Ok(Box::new(InProcessHost::with_scheduler(sink, set_timeout)))
}

/// Run `task` from a zero-delay timer, so rendering and input get a turn
/// first. Works in pages, workers and Node.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
fn set_timeout(task: Box<dyn FnOnce()>) {
    use wasm_bindgen::JsCast;
    let global = js_sys::global();
    let set_timeout = js_sys::Reflect::get(&global, &"setTimeout".into())
        .ok()
        .and_then(|function| function.dyn_into::<js_sys::Function>().ok());
    let Some(set_timeout) = set_timeout else {
        // No event loop to defer to: run now rather than never.
        return task();
    };
    let callback = wasm_bindgen::closure::Closure::once_into_js(task);
    let _ = set_timeout.call2(&global, &callback, &0.into());
}
