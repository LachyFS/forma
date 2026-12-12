//! The in-process CAD backend, on every target including the browser build.
//! On `wasm32-unknown-unknown` these run under Node through wasm-bindgen-test
//! (see `scripts/test-wasm.sh`), which exercises truck itself in WebAssembly.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test as test;

use glam::{Mat4, Vec3};
use meshmallow_cad::protocol::DebugAction;
use meshmallow_cad::{CadBackend, HostEvent, InProcessHost, Job, RegenResult, StepPart};
use meshmallow_core::studio;
use std::cell::RefCell;
use std::rc::Rc;

type Events = Rc<RefCell<Vec<HostEvent>>>;
type Tasks = Rc<RefCell<Vec<Box<dyn FnOnce()>>>>;

fn host() -> (InProcessHost, Events) {
    let events = Events::default();
    let sink = events.clone();
    let host = InProcessHost::new(move |event| sink.borrow_mut().push(event));
    (host, events)
}

fn regenerated(events: &Events) -> Vec<RegenResult> {
    events
        .borrow()
        .iter()
        .filter_map(|event| match event {
            HostEvent::Regenerated(result) => Some(result.clone()),
            HostEvent::RegenFailed { issue, .. } => panic!("regeneration failed: {issue:?}"),
            _ => None,
        })
        .collect()
}

/// The checks the app's startup test makes on the bracket, in process.
fn check_bracket(result: &RegenResult) {
    // No warnings either: a fallback result would flag "Check" on launch.
    assert!(result.issues.is_empty(), "{:?}", result.issues);
    let mesh = result.mesh.as_ref().expect("tessellation");
    mesh.validate().unwrap();
    assert!(mesh.has_groups());
    let (min, max) = mesh.positions.iter().fold(
        (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
        |(min, max), &p| (min.min(p), max.max(p)),
    );
    assert!((max - min - studio::BRACKET_SIZE).abs().max_element() < 1.0e-3);
    assert!(min.y.abs() < 1.0e-4, "the bracket rests on the plinth");
    // The L prism's 8 faces, the gusset's 3, a wall per hole and a face per
    // chamfered edge.
    assert!(
        result.faces.len() >= 8 + 3 + 4 + 4,
        "{}",
        result.faces.len()
    );
}

#[test]
fn the_studio_bracket_regenerates_in_process() {
    let (host, events) = host();
    let part = studio::bracket();
    host.regenerate(7, part.clone());
    assert_eq!(host.pending(), 1);
    assert!(events.borrow().is_empty(), "nothing runs before a step");
    assert!(!host.step());
    assert!(matches!(
        events.borrow()[0],
        HostEvent::Started { part_id: 7, stamp } if stamp == part.stamp
    ));
    let results = regenerated(&events);
    assert_eq!(results.len(), 1);
    assert_eq!((results[0].part_id, results[0].stamp), (7, part.stamp));
    check_bracket(&results[0]);
}

#[test]
fn every_job_kind_is_answered_in_process() {
    let (host, events) = host();
    let mut part = studio::bracket();
    // A queued regeneration of the same part is replaced by the newer one.
    host.regenerate(1, part.clone());
    part.features.pop();
    part.restamp();
    host.regenerate(1, part.clone());
    assert_eq!(host.pending(), 1);
    host.submit(Job::PartToMesh {
        ticket: 2,
        part: part.clone(),
    });
    host.submit(Job::ExportStep {
        ticket: 3,
        parts: vec![StepPart {
            name: "Bracket".into(),
            part: part.clone(),
            transform: Mat4::IDENTITY,
        }],
    });
    host.submit(Job::Debug {
        ticket: 4,
        action: DebugAction::Echo,
    });
    // Injections that would hang or exit this process are refused.
    host.submit(Job::Debug {
        ticket: 5,
        action: DebugAction::Hang { feature: 1 },
    });
    assert_eq!(host.pending(), 4);
    host.run_until_idle();
    let results = regenerated(&events);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].stamp, part.stamp);
    let step = {
        let events = events.borrow();
        let mesh = events.iter().find_map(|event| match event {
            HostEvent::Mesh { ticket: 2, result } => Some(result.clone()),
            _ => None,
        });
        assert!(mesh.expect("a baked mesh").unwrap().faces.len() > 10);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, HostEvent::Echo { ticket: 4 }))
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            HostEvent::Echo { ticket: 5 } | HostEvent::WorkerRestarted { .. }
        )));
        events
            .iter()
            .find_map(|event| match event {
                HostEvent::Step { ticket: 3, result } => Some(result.clone()),
                _ => None,
            })
            .expect("a STEP export")
            .unwrap()
    };
    assert!(step.starts_with("ISO-10303-21;"));
    // The exported STEP reads back as a part.
    host.submit(Job::ImportStep {
        ticket: 6,
        name: "Bracket".into(),
        text: step,
    });
    host.run_until_idle();
    let imported = events.borrow().iter().find_map(|event| match event {
        HostEvent::Imported { ticket: 6, result } => Some(result.clone()),
        _ => None,
    });
    imported.expect("an import").unwrap().validate().unwrap();
}

#[test]
fn a_scheduled_host_runs_one_job_per_task() {
    let tasks = Tasks::default();
    let queue = tasks.clone();
    let events = Events::default();
    let sink = events.clone();
    let host = InProcessHost::with_scheduler(
        move |event| sink.borrow_mut().push(event),
        move |task| queue.borrow_mut().push(task),
    );
    for ticket in 1..=3 {
        host.submit(Job::Debug {
            ticket,
            action: DebugAction::Echo,
        });
    }
    // One task is outstanding however many jobs are queued.
    assert_eq!(tasks.borrow().len(), 1);
    let mut turns = 0;
    loop {
        // Release the borrow first: running a task schedules the next one.
        let Some(task) = tasks.borrow_mut().pop() else {
            break;
        };
        task();
        turns += 1;
        let echoes = events.borrow().len();
        assert_eq!(echoes, turns, "each turn answers exactly one job");
    }
    assert_eq!(turns, 3);
    assert_eq!(host.pending(), 0);
    // After shutdown nothing is queued or scheduled.
    host.shutdown();
    host.submit(Job::Debug {
        ticket: 9,
        action: DebugAction::Echo,
    });
    assert!(tasks.borrow().is_empty());
    assert_eq!(host.pending(), 0);
}

/// Natively the process host answers through the same trait.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[test]
fn both_backends_share_one_api() {
    use meshmallow_cad::host::{CadHost, HostConfig, WorkerMode};
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let (sender, receiver) = channel();
    let threaded: Box<dyn CadBackend> = Box::new(CadHost::new(
        HostConfig::new(WorkerMode::InProcess),
        move |event| {
            let _ = sender.send(event);
        },
    ));
    let (in_process, events) = host();
    let part = studio::bracket();
    for backend in [&*threaded, &in_process as &dyn CadBackend] {
        backend.regenerate(3, part.clone());
    }
    in_process.run_until_idle();
    let threaded_result = loop {
        match receiver.recv_timeout(Duration::from_secs(60)).unwrap() {
            HostEvent::Regenerated(result) => break result,
            HostEvent::Started { .. } => {}
            other => panic!("{other:?}"),
        }
    };
    // Tessellation order follows hash-map iteration, so compare the shape
    // rather than the exact vertex order.
    let in_process_result = &regenerated(&events)[0];
    check_bracket(&threaded_result);
    check_bracket(in_process_result);
    assert_eq!(threaded_result.faces.len(), in_process_result.faces.len());
    threaded.shutdown();
}

/// In the browser the default backend runs itself from `setTimeout` tasks.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn the_browser_default_backend_runs_on_timers() {
    use std::sync::mpsc::channel;
    let (sender, receiver) = channel();
    let backend = meshmallow_cad::default_backend(move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    backend.regenerate(11, studio::bracket());
    assert!(receiver.try_recv().is_err(), "nothing runs synchronously");
    for _ in 0..600 {
        sleep(50).await;
        while let Ok(event) = receiver.try_recv() {
            if let HostEvent::Regenerated(result) = event {
                check_bracket(&result);
                return;
            }
        }
    }
    panic!("the bracket did not regenerate within 30 s");
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
async fn sleep(milliseconds: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let global = js_sys::global();
        let set_timeout: js_sys::Function = js_sys::Reflect::get(&global, &"setTimeout".into())
            .unwrap()
            .into();
        set_timeout
            .call2(&global, &resolve, &milliseconds.into())
            .unwrap();
    });
    wasm_bindgen_futures::JsFuture::from(promise).await.unwrap();
}
