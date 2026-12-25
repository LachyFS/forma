//! Document life cycle tests. A real Studio runs in GPUI's test window with a
//! renderer that cannot start and, unless a test needs it, a CAD kernel that
//! has shut down, so these need neither a GPU nor a worker process.
use super::{Command, EditMode, Field, Studio};
use crate::ui::timeline_dock::Grip;
use gpui::{AnyWindowHandle, MouseButton, TestAppContext, WindowHandle, px, size};
use std::path::{Path, PathBuf};
use std::time::Duration;
use supersolid_core::{Primitive, Scene};
use supersolid_render::Backend;

type Window = WindowHandle<Studio>;

fn studio(cx: &mut TestAppContext) -> Window {
    open(cx, false)
}

/// Parts regenerate, in this process and before the test goes on.
fn studio_with_kernel(cx: &mut TestAppContext) -> Window {
    open(cx, true)
}

fn open(cx: &mut TestAppContext, kernel: bool) -> Window {
    // No native build has the browser's backend: the render thread gives up,
    // and says so from outside GPUI's scheduler.
    cx.executor().allow_parking();
    let window = cx.open_window(size(px(1512.), px(960.)), |window, cx| {
        let studio = Studio::new(Backend::WebGpu, None, window, cx);
        if !kernel {
            studio.shutdown_cad();
        }
        studio
    });
    for _ in 0..1000 {
        cx.run_until_parked();
        if get(window, cx, |s| s.render_error.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    window
        .update(cx, |s, _, _| s.status = "Ready".into())
        .unwrap();
    window
}

fn get<R>(window: Window, cx: &mut TestAppContext, read: impl FnOnce(&Studio) -> R) -> R {
    window.update(cx, |s, _, _| read(s)).unwrap()
}

fn run(window: Window, cx: &mut TestAppContext, command: Command) {
    window
        .update(cx, |s, w, cx| s.execute(command, w, cx))
        .unwrap();
}

/// Press keys, with `cmd-` as the platform's command modifier.
fn press(window: Window, cx: &mut TestAppContext, keys: &str) {
    let keys = if cfg!(target_os = "macos") {
        keys.to_owned()
    } else {
        keys.replace("cmd-", "ctrl-")
    };
    let window: AnyWindowHandle = window.into();
    cx.simulate_keystrokes(window, &keys);
}

/// Ask to close the window as the window manager does. Returns whether it is
/// still open once everything has settled.
fn close(window: Window, cx: &mut TestAppContext) -> bool {
    window
        .update(cx, |s, w, cx| {
            if s.should_close(w, cx) {
                w.remove_window();
            }
        })
        .unwrap();
    is_open(cx)
}

fn is_open(cx: &mut TestAppContext) -> bool {
    !cx.windows().is_empty()
}

/// An empty folder that goes away with the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("supersolid-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A saved project holding one cube called `name`.
    fn project(&self, name: &str) -> PathBuf {
        let path = self.file(&format!("{name}.supersolid"));
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        scene.object_mut(id).unwrap().name = name.into();
        scene.save(&path).unwrap();
        path
    }

    fn obj(&self) -> PathBuf {
        let path = self.file("wedge.obj");
        std::fs::write(&path, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn names(scene: &Scene) -> Vec<String> {
    scene.objects.iter().map(|o| o.name.clone()).collect()
}

fn saved_names(path: &Path) -> Vec<String> {
    names(&Scene::load(path).unwrap())
}

#[gpui::test]
fn closing_waits_for_a_running_save(cx: &mut TestAppContext) {
    let folder = Folder::new("close-save");
    let path = folder.file("kept.supersolid");
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Torus));
    let names = get(window, cx, |s| names(&s.scene));
    window
        .update(cx, |s, w, cx| {
            s.save_to(path.clone(), cx);
            assert!(!s.should_close(w, cx), "closed before the file was written");
        })
        .unwrap();
    assert!(!cx.has_pending_prompt(), "asked about work being saved");
    cx.run_until_parked();
    assert!(!is_open(cx), "the window stayed after the save");
    assert_eq!(saved_names(&path), names);
}

#[gpui::test]
fn closing_after_a_failed_save_keeps_the_window(cx: &mut TestAppContext) {
    let folder = Folder::new("close-failed");
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Torus));
    window
        .update(cx, |s, w, cx| {
            s.save_to(folder.file("missing/part.supersolid"), cx);
            assert!(!s.should_close(w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(is_open(cx));
    assert!(get(window, cx, |s| s.dirty
        && s.status.starts_with("Save failed")));
}

#[gpui::test]
fn cancelling_the_question_about_a_save_keeps_the_window(cx: &mut TestAppContext) {
    let folder = Folder::new("close-cancel");
    let path = folder.file("kept.supersolid");
    let window = studio(cx);
    window
        .update(cx, |s, w, cx| {
            // A save that takes long enough to ask twice.
            s.saving = true;
            assert!(!s.should_close(w, cx));
            assert!(!s.should_close(w, cx));
        })
        .unwrap();
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    window
        .update(cx, |s, _, cx| {
            assert_eq!(s.status, "Saving project…");
            s.saving = false;
            s.save_to(path.clone(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(path.exists());
    assert!(is_open(cx), "the window closed though the user cancelled");
}

#[gpui::test]
fn closing_asks_while_an_export_runs(cx: &mut TestAppContext) {
    let window = studio(cx);
    window
        .update(cx, |s, _, _| s.exporting_gltf = true)
        .unwrap();
    assert!(close(window, cx));
    let (_, detail) = cx.pending_prompt().expect("no prompt for a running export");
    assert!(detail.contains("export is still running"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(is_open(cx));
    assert!(close(window, cx));
    cx.simulate_prompt_answer("Stop export and quit");
    cx.run_until_parked();
    assert!(!is_open(cx));
}

#[gpui::test]
fn an_unchanged_project_closes_without_a_question(cx: &mut TestAppContext) {
    let window = studio(cx);
    assert!(!close(window, cx));
}

#[gpui::test]
fn a_save_as_is_written_though_the_viewport_redrew(cx: &mut TestAppContext) {
    let folder = Folder::new("save-redraw");
    let path = folder.file("redrawn.supersolid");
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    run(window, cx, Command::Save);
    // A part finishing, playback and orbiting all redraw behind the dialog.
    window
        .update(cx, |s, _, cx| s.invalidate(true, cx))
        .unwrap();
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    assert!(path.exists(), "nothing was written");
    get(window, cx, |s| {
        assert_eq!(s.status, "Project saved");
        assert!(!s.dirty);
        assert_eq!(s.project_name, "redrawn");
    });
}

#[gpui::test]
fn exports_are_written_though_the_viewport_redrew(cx: &mut TestAppContext) {
    let folder = Folder::new("export-redraw");
    let window = studio(cx);
    for (command, name) in [
        (Command::ExportObj, "out.obj"),
        (Command::ExportGltf, "out.glb"),
    ] {
        run(window, cx, command);
        window
            .update(cx, |s, _, cx| s.invalidate(true, cx))
            .unwrap();
        let path = folder.file(name);
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert!(path.exists(), "{name} was not written");
    }
    run(window, cx, Command::Add(Primitive::Cube));
    run(window, cx, Command::ExportStl);
    window
        .update(cx, |s, _, cx| {
            s.confirm_stl_dialog(cx);
            s.invalidate(true, cx);
        })
        .unwrap();
    let path = folder.file("out.stl");
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    assert!(path.exists(), "the STL was not written");
}

#[gpui::test]
fn a_dialog_for_another_project_says_why_nothing_was_saved(cx: &mut TestAppContext) {
    let folder = Folder::new("save-stale");
    let path = folder.file("late.supersolid");
    let window = studio(cx);
    run(window, cx, Command::SaveAs);
    run(window, cx, Command::New);
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    assert!(!path.exists());
    assert!(get(window, cx, |s| s.status.starts_with("Save cancelled")));
}

#[gpui::test]
fn an_import_chosen_for_another_project_is_left_out(cx: &mut TestAppContext) {
    let folder = Folder::new("import-stale");
    let path = folder.obj();
    let window = studio(cx);
    for import in [
        Command::ImportObj,
        Command::ImportGltf,
        Command::Cad(crate::cad::CadCommand::ImportStep),
    ] {
        run(window, cx, import);
        run(window, cx, Command::New);
        let count = get(window, cx, |s| s.scene.objects.len());
        cx.simulate_path_prompt_response(|_| Some(vec![path.clone()]));
        cx.run_until_parked();
        get(window, cx, |s| {
            assert!(s.status.starts_with("Import cancelled"), "{}", s.status);
            assert_eq!(s.scene.objects.len(), count);
        });
    }
}

/// Typed shader code in the Code tab that no material holds yet.
fn type_shader_code(window: Window, cx: &mut TestAppContext, code: &str) {
    run(window, cx, Command::EditShader);
    cx.run_until_parked();
    let editor = get(window, cx, |s| s.shader_editor.clone()).expect("no code editor");
    editor.update(cx, |editor, cx| editor.set_text(code, cx));
    cx.run_until_parked();
}

fn editor_text(window: Window, cx: &mut TestAppContext) -> String {
    let editor = get(window, cx, |s| s.shader_editor.clone()).unwrap();
    editor.read_with(cx, |editor, _| editor.text.clone())
}

#[gpui::test]
fn closing_and_new_ask_about_unapplied_shader_code(cx: &mut TestAppContext) {
    let window = studio(cx);
    type_shader_code(window, cx, "not finished yet");
    assert!(!get(window, cx, |s| s.dirty), "typing changed the project");
    assert!(close(window, cx), "closed over typed code");
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains("shader code"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    run(window, cx, Command::New);
    assert_eq!(editor_text(window, cx), "not finished yet");
    cx.simulate_prompt_answer("Discard changes");
    cx.run_until_parked();
    // The new project's materials have the same ids as the old one's.
    get(window, cx, |s| assert_eq!(s.status, "New studio scene"));
    assert_ne!(editor_text(window, cx), "not finished yet");
    assert!(!close(window, cx));
}

#[gpui::test]
fn code_left_on_another_material_counts_as_unapplied(cx: &mut TestAppContext) {
    let window = studio(cx);
    type_shader_code(window, cx, "left behind");
    let other = get(window, cx, |s| {
        let mut meshes = s.scene.objects.iter();
        meshes.find(|o| o.data.is_editable_mesh()).unwrap().id
    });
    run(window, cx, Command::Select(other));
    cx.run_until_parked();
    assert_ne!(editor_text(window, cx), "left behind");
    assert!(close(window, cx));
    assert!(cx.has_pending_prompt());
}

#[gpui::test]
fn saving_says_when_shader_code_is_not_in_the_file(cx: &mut TestAppContext) {
    let folder = Folder::new("save-draft");
    let window = studio(cx);
    type_shader_code(window, cx, "left out");
    let path = folder.file("draft.supersolid");
    window.update(cx, |s, _, cx| s.save_to(path, cx)).unwrap();
    cx.run_until_parked();
    let status = get(window, cx, |s| s.status.clone());
    assert!(status.contains("shader code"), "{status}");
}

/// Select the startup part's first feature.
fn select_feature(s: &mut Studio) {
    let object = s.selected.unwrap();
    let feature = s.scene.object_part(object).unwrap().features[0].id;
    s.panels
        .timeline
        .select(crate::timeline::Selection { object, feature });
}

#[gpui::test]
fn an_edit_made_during_a_save_stays_unsaved(cx: &mut TestAppContext) {
    let folder = Folder::new("edit-during-save");
    let path = folder.file("early.supersolid");
    let window = studio(cx);
    window
        .update(cx, |s, _, cx| {
            s.save_to(path.clone(), cx);
            // A rename redraws nothing, as sketching and moving nodes do not.
            select_feature(s);
            let redraws = s.generation;
            s.commit_feature_field(crate::timeline::FeatureField::Name, "Late", cx);
            assert_eq!(s.generation, redraws);
        })
        .unwrap();
    cx.run_until_parked();
    get(window, cx, |s| {
        assert!(s.dirty, "the late edit counts as saved");
        assert_eq!(s.status, "Project saved · Newer changes remain unsaved");
    });
}

#[gpui::test]
fn a_redraw_or_playback_during_a_save_is_no_edit(cx: &mut TestAppContext) {
    let folder = Folder::new("redraw-during-save");
    let path = folder.file("played.supersolid");
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    run(
        window,
        cx,
        Command::Anim(crate::anim::AnimCommand::TogglePlay),
    );
    window
        .update(cx, |s, _, cx| {
            s.save_to(path.clone(), cx);
            s.go_to_frame(7., cx);
        })
        .unwrap();
    cx.run_until_parked();
    get(window, cx, |s| {
        assert!(s.is_playing());
        assert_eq!(s.status, "Project saved");
        assert!(!s.dirty);
    });
    // Moving the playhead by hand is saved with the project.
    run(window, cx, Command::Anim(crate::anim::AnimCommand::JumpEnd));
    assert!(get(window, cx, |s| s.dirty));
}

#[gpui::test]
fn a_save_asked_for_during_a_save_follows_it(cx: &mut TestAppContext) {
    let folder = Folder::new("save-twice");
    let (first, second, third) = (
        folder.file("first.supersolid"),
        folder.file("second.supersolid"),
        folder.file("third.supersolid"),
    );
    let window = studio(cx);
    window
        .update(cx, |s, w, cx| {
            s.save_to(first.clone(), cx);
            s.execute(Command::Add(Primitive::Plane), w, cx);
            s.save_to(second.clone(), cx);
            s.save_to(third.clone(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    // Every file that was chosen is written, the last one included.
    assert_eq!(saved_names(&third), saved_names(&second));
    assert_eq!(
        saved_names(&second).len(),
        saved_names(&first).len() + 1,
        "the second save missed the edit before it"
    );
    get(window, cx, |s| {
        assert!(!s.dirty);
        assert_eq!(s.path.as_deref(), Some(third.as_path()));
    });
}

#[gpui::test]
fn saving_during_a_save_as_leaves_the_old_file_alone(cx: &mut TestAppContext) {
    let folder = Folder::new("save-as-save");
    let old = folder.project("old");
    let new = folder.file("new.supersolid");
    let window = studio(cx);
    window
        .update(cx, |s, _, cx| s.open_from(old.clone(), false, cx))
        .unwrap();
    cx.run_until_parked();
    run(window, cx, Command::Add(Primitive::Torus));
    let save_as = |cx: &mut TestAppContext, path: PathBuf| {
        window
            .update(cx, |s, w, cx| {
                s.save_to(path, cx);
                s.execute(Command::Add(Primitive::Plane), w, cx);
                s.execute(Command::Save, w, cx);
            })
            .unwrap();
        cx.run_until_parked();
    };
    save_as(cx, new.clone());
    assert_eq!(saved_names(&old), ["old"]);
    assert_eq!(saved_names(&new), ["old", "Torus", "Plane"]);
    get(window, cx, |s| {
        assert_eq!(s.path.as_deref(), Some(new.as_path()));
        assert!(!s.dirty);
    });
    // When the new file cannot be written, neither save falls back to the
    // file the project came from.
    save_as(cx, folder.file("missing/new.supersolid"));
    assert_eq!(saved_names(&new).len(), 3);
    assert!(get(window, cx, |s| s.dirty
        && s.status.starts_with("Save failed")));
}

#[gpui::test]
fn saving_during_the_first_save_does_not_ask_for_a_file_again(cx: &mut TestAppContext) {
    let folder = Folder::new("save-first");
    let path = folder.file("first.supersolid");
    let window = studio(cx);
    window
        .update(cx, |s, w, cx| {
            s.save_to(path.clone(), cx);
            s.execute(Command::Add(Primitive::Torus), w, cx);
            s.execute(Command::Save, w, cx);
        })
        .unwrap();
    assert!(!cx.did_prompt_for_new_path());
    cx.run_until_parked();
    assert!(!cx.did_prompt_for_new_path());
    get(window, cx, |s| {
        assert!(!s.dirty);
        assert_eq!(saved_names(&path), names(&s.scene));
    });
}

#[gpui::test]
fn a_name_without_extension_asks_before_replacing_a_file(cx: &mut TestAppContext) {
    let folder = Folder::new("save-replace");
    let path = folder.project("bracket");
    let window = studio(cx);
    for (answer, replaced) in [("Cancel", false), ("Replace", true)] {
        run(window, cx, Command::SaveAs);
        cx.simulate_new_path_selection(|_| Some(folder.file("bracket")));
        cx.run_until_parked();
        let (title, _) = cx.pending_prompt().expect("replaced a file unasked");
        assert_eq!(title, "Replace bracket.supersolid?");
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(saved_names(&path) != ["bracket"], replaced);
    }
    // A name the dialog has seen in full is not asked about again.
    run(window, cx, Command::SaveAs);
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
fn an_import_lands_beside_what_was_done_meanwhile(cx: &mut TestAppContext) {
    let folder = Folder::new("import-merge");
    let path = folder.obj();
    let window = studio(cx);
    let (count, moved) = window
        .update(cx, |s, _, cx| {
            s.open_from(path.clone(), true, cx);
            // Orbiting, and an edit that adds nothing to the scene.
            s.scene.camera.yaw += 1.;
            s.invalidate(false, cx);
            let id = s.scene.objects[0].id;
            s.scene.object_mut(id).unwrap().transform.translation.x = 5.;
            s.mark_edited();
            (s.scene.objects.len(), id)
        })
        .unwrap();
    let view = get(window, cx, |s| s.scene.camera);
    cx.run_until_parked();
    get(window, cx, |s| {
        assert!(s.status.starts_with("Imported"), "{}", s.status);
        assert_eq!(s.scene.objects.len(), count + 1);
        assert_eq!(s.scene.object(moved).unwrap().transform.translation.x, 5.);
        assert_eq!(s.scene.camera, view, "the view jumped away");
        let imported = s.selected.and_then(|id| s.scene.object(id)).unwrap();
        assert_eq!(imported.name, "wedge");
        s.scene.validate().unwrap();
    });
    run(window, cx, Command::Undo);
    get(window, cx, |s| {
        assert_eq!(s.scene.objects.len(), count);
        assert_eq!(s.scene.object(moved).unwrap().transform.translation.x, 5.);
    });
}

#[gpui::test]
fn undoing_an_import_takes_its_view_back(cx: &mut TestAppContext) {
    let folder = Folder::new("import-view");
    let path = folder.obj();
    let window = studio(cx);
    let import = |cx: &mut TestAppContext| {
        let path = path.clone();
        window
            .update(cx, |s, _, cx| s.open_from(path, true, cx))
            .unwrap();
        cx.run_until_parked();
        get(window, cx, |s| s.scene.camera)
    };
    let before = get(window, cx, |s| s.scene.camera);
    let framed = import(cx);
    assert_ne!(framed, before);
    run(window, cx, Command::Undo);
    assert_eq!(get(window, cx, |s| s.scene.camera), before);
    run(window, cx, Command::Redo);
    assert_eq!(get(window, cx, |s| s.scene.camera), framed);
    // A view the user has moved since is theirs to keep.
    run(window, cx, Command::ViewTop);
    let view = get(window, cx, |s| s.scene.camera);
    run(window, cx, Command::Undo);
    assert_eq!(get(window, cx, |s| s.scene.camera), view);
}

#[gpui::test]
fn an_import_keeps_objects_added_meanwhile(cx: &mut TestAppContext) {
    let folder = Folder::new("import-ids");
    let path = folder.obj();
    let window = studio(cx);
    let count = get(window, cx, |s| s.scene.objects.len());
    window
        .update(cx, |s, w, cx| {
            s.open_from(path, true, cx);
            // This takes the ids the import was going to use.
            s.execute(Command::Add(Primitive::Torus), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    get(window, cx, |s| {
        s.scene.validate().unwrap();
        assert_eq!(s.scene.objects.len(), count + 2, "{}", s.status);
    });
}

#[gpui::test]
fn an_import_waits_for_a_transform_to_end(cx: &mut TestAppContext) {
    let folder = Folder::new("import-drag");
    let path = folder.obj();
    let window = studio(cx);
    let count = get(window, cx, |s| s.scene.objects.len());
    window
        .update(cx, |s, _, cx| {
            s.open_from(path, true, cx);
            s.start_transform(super::Tool::Move, None, true, cx);
            assert!(s.transform_drag.is_some());
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(get(window, cx, |s| s.scene.objects.len()), count);
    window
        .update(cx, |s, _, cx| s.finish_transform(true, cx))
        .unwrap();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(get(window, cx, |s| s.scene.objects.len()), count + 1);
}

/// Key `id`'s location along X at two frames.
fn key_location(scene: &mut Scene, id: u64) {
    use supersolid_core::animation::{KeyOptions, insert_key};
    for (frame, x) in [(20., 0.), (40., 2.)] {
        let options = KeyOptions::default();
        insert_key(scene, id, "transform.translation.x", frame, x, options).unwrap();
    }
}

/// Add a cube with keys, which shows the timeline, to a project that then
/// counts as saved.
fn add_keyed_cube(window: Window, cx: &mut TestAppContext) {
    run(window, cx, Command::Add(Primitive::Cube));
    window
        .update(cx, |s, _, cx| {
            let id = s.selected.unwrap();
            key_location(&mut s.scene, id);
            s.dirty = false;
            cx.notify();
        })
        .unwrap();
    cx.run_until_parked();
}

/// Take hold of `grip` in the timeline and pull it to the left. Returns the
/// window and the pointer, to go on from there.
fn drag_in_timeline(
    window: Window,
    cx: &mut TestAppContext,
    grip: Grip,
) -> (gpui::VisualTestContext, gpui::Point<gpui::Pixels>) {
    window
        .update(cx, |s, _, cx| {
            s.anim.dock.curves = matches!(grip, Grip::CurveKey | Grip::CurveHandle);
            cx.notify();
        })
        .unwrap();
    cx.run_until_parked();
    let before = get(window, cx, |s| s.scene.animation.clone());
    let from = get(window, cx, |s| s.grip_position(grip));
    let to = from - gpui::point(px(40.), px(0.));
    let mut view = gpui::VisualTestContext::from_window(window.into(), cx);
    view.simulate_mouse_down(from, MouseButton::Left, Default::default());
    view.simulate_mouse_move(to, MouseButton::Left, Default::default());
    assert!(
        get(window, cx, |s| s.scene.animation != before),
        "{grip:?} did not follow the pointer"
    );
    (view, to)
}

#[gpui::test]
fn an_import_waits_for_a_timeline_drag_to_end(cx: &mut TestAppContext) {
    let folder = Folder::new("import-key-drag");
    let path = folder.file("bounce.glb");
    let mut bounce = Scene::empty();
    let id = bounce.add(Primitive::Cube);
    key_location(&mut bounce, id);
    let options = supersolid_core::GltfExportOptions::for_file_name("bounce.glb");
    bounce.export_gltf(&path, &options).unwrap();
    for grip in [
        Grip::KeyRow,
        Grip::CurveKey,
        Grip::CurveHandle,
        Grip::RangeEnd,
    ] {
        let window = studio(cx);
        add_keyed_cube(window, cx);
        let count = get(window, cx, |s| s.scene.objects.len());
        let before = get(window, cx, |s| s.scene.animation.clone());
        let (mut view, at) = drag_in_timeline(window, cx, grip);
        window
            .update(cx, |s, _, cx| s.open_gltf_from(path.clone(), cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(get(window, cx, |s| s.scene.objects.len()), count);
        let at = at - gpui::point(px(20.), px(0.));
        view.simulate_mouse_move(at, MouseButton::Left, Default::default());
        view.simulate_mouse_up(at, MouseButton::Left, Default::default());
        let dragged = get(window, cx, |s| s.scene.animation.clone());
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        get(window, cx, |s| {
            assert!(s.status.starts_with("Imported"), "{grip:?}: {}", s.status);
            assert_eq!(s.scene.objects.len(), count + 1);
            assert_eq!(s.scene.animation.actions.len(), 2);
            s.scene.validate().unwrap();
        });
        // The import and the drag are a step each.
        run(window, cx, Command::Undo);
        assert!(get(window, cx, |s| s.scene.animation == dragged));
        assert_eq!(get(window, cx, |s| s.scene.objects.len()), count);
        run(window, cx, Command::Undo);
        assert!(get(window, cx, |s| s.scene.animation == before));
    }
}

#[gpui::test]
fn saving_in_the_middle_of_a_timeline_drag_finishes_it(cx: &mut TestAppContext) {
    let folder = Folder::new("save-key-drag");
    let path = folder.file("keyed.supersolid");
    let window = studio(cx);
    add_keyed_cube(window, cx);
    run(window, cx, Command::SaveAs);
    let (mut view, at) = drag_in_timeline(window, cx, Grip::KeyRow);
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    view.simulate_mouse_up(at, MouseButton::Left, Default::default());
    get(window, cx, |s| {
        assert!(!s.dirty, "the drag changed the project after the save");
        let saved = Scene::load(&path).unwrap();
        assert!(saved.animation == s.scene.animation);
    });
}

#[gpui::test]
fn an_agent_waits_for_a_timeline_drag_to_end(cx: &mut TestAppContext) {
    let window = studio(cx);
    add_keyed_cube(window, cx);
    let (mut view, at) = drag_in_timeline(window, cx, Grip::KeyRow);
    let handle = crate::agent::StudioHandle::new(window);
    let error = cx.update(|cx| handle.apply(cx, &[add_sphere()]));
    let error = error.unwrap_err().to_string();
    assert!(error.contains("try again when they finish"), "{error}");
    view.simulate_mouse_up(at, MouseButton::Left, Default::default());
    cx.update(|cx| handle.apply(cx, &[add_sphere()])).unwrap();
}

fn add_sphere() -> supersolid_core::ops::Op {
    supersolid_core::ops::Op::Add(supersolid_core::ops::AddOp {
        kind: supersolid_core::ops::AddKind::Sphere,
        ..Default::default()
    })
}

/// Type into `field`, let `arrival` bring in another object, and press
/// Return. Returns the object the field was opened for.
fn type_through(
    window: Window,
    cx: &mut TestAppContext,
    field: Field,
    text: &str,
    arrival: impl FnOnce(&mut TestAppContext),
) -> supersolid_core::Object {
    let id = get(window, cx, |s| s.selected.unwrap());
    let count = get(window, cx, |s| s.scene.objects.len());
    type_value(window, cx, field, text);
    arrival(cx);
    cx.run_until_parked();
    get(window, cx, |s| {
        assert_eq!(s.scene.objects.len(), count + 1, "{}", s.status);
        assert!(s.field_is_active(field), "the typing was interrupted");
    });
    press(window, cx, "enter");
    get(window, cx, |s| {
        assert_eq!(s.selected, Some(id));
        s.scene.object(id).unwrap().clone()
    })
}

#[gpui::test]
fn what_is_typed_while_an_import_lands_goes_where_it_was_meant(cx: &mut TestAppContext) {
    let folder = Folder::new("import-typing");
    let path = folder.obj();
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    let import = |cx: &mut TestAppContext| {
        window
            .update(cx, |s, _, cx| s.open_from(path.clone(), true, cx))
            .unwrap();
    };
    let cube = type_through(window, cx, Field::Translation(0), "3", import);
    assert_eq!(cube.transform.translation.x, 3.);
    let cube = type_through(window, cx, Field::Name, "Mine", import);
    assert_eq!(cube.name, "Mine");
    get(window, cx, |s| {
        let imported = s
            .scene
            .objects
            .iter()
            .filter(|o| o.name.starts_with("wedge"));
        let at: Vec<f32> = imported.map(|o| o.transform.translation.x).collect();
        assert_eq!(at, [0., 0.]);
    });
    // The same for an object an agent adds.
    let handle = crate::agent::StudioHandle::new(window);
    let cube = type_through(window, cx, Field::Translation(0), "4", |cx| {
        cx.update(|cx| handle.apply(cx, &[add_sphere()])).unwrap();
    });
    assert_eq!(cube.transform.translation.x, 4.);
}

#[gpui::test]
fn what_is_typed_while_a_part_import_lands_goes_where_it_was_meant(cx: &mut TestAppContext) {
    let folder = Folder::new("step-typing");
    let path = folder.file("bracket.step");
    let window = studio_with_kernel(cx);
    run(window, cx, Command::Cad(crate::cad::CadCommand::ExportStep));
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    let part = type_through(window, cx, Field::Translation(0), "3", |cx| {
        window
            .update(cx, |s, _, cx| s.import_step_from(path, cx))
            .unwrap();
    });
    assert_eq!(part.transform.translation.x, 3.);
    get(window, cx, |s| {
        let imported = s.scene.objects.last().unwrap();
        assert_ne!(imported.transform.translation.x, 3.);
    });
}

#[gpui::test]
fn a_project_opens_though_a_part_finished_meanwhile(cx: &mut TestAppContext) {
    let folder = Folder::new("open-redraw");
    let path = folder.project("Opened");
    let window = studio(cx);
    window
        .update(cx, |s, _, cx| {
            s.open_from(path.clone(), false, cx);
            s.invalidate(true, cx);
        })
        .unwrap();
    cx.run_until_parked();
    get(window, cx, |s| {
        assert_eq!(s.status, "Project opened");
        assert_eq!(names(&s.scene), ["Opened"]);
    });
    window
        .update(cx, |s, w, cx| {
            s.open_from(path, false, cx);
            s.execute(Command::Add(Primitive::Cube), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    get(window, cx, |s| {
        assert!(s.status.starts_with("Open skipped"), "{}", s.status);
        assert_eq!(s.scene.objects.len(), 2, "the edit was replaced");
    });
}

#[gpui::test]
fn an_edit_behind_the_open_dialog_is_kept(cx: &mut TestAppContext) {
    let folder = Folder::new("open-dialog");
    let path = folder.project("Other");
    let window = studio(cx);
    run(window, cx, Command::Open);
    assert!(cx.did_prompt_for_paths());
    run(window, cx, Command::Add(Primitive::Torus));
    let edited = get(window, cx, |s| names(&s.scene));
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.run_until_parked();
    get(window, cx, |s| {
        assert!(s.status.starts_with("Open skipped"), "{}", s.status);
        assert_eq!(names(&s.scene), edited);
        assert!(s.dirty);
    });
}

/// Select a mesh with every face chosen, in Face mode.
fn edit_faces(window: Window, cx: &mut TestAppContext) -> u64 {
    run(window, cx, Command::Add(Primitive::Cube));
    run(window, cx, Command::SetEditMode(EditMode::Face));
    run(window, cx, Command::SelectAll);
    window
        .update(cx, |s, _, _| {
            s.dirty = false;
            s.selected.unwrap()
        })
        .unwrap()
}

fn drop_file(window: Window, cx: &mut TestAppContext, path: PathBuf) {
    window
        .update(cx, |s, _, cx| {
            s.open_dropped(&gpui::ExternalPaths([path].into_iter().collect()), cx)
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn dropping_a_project_ends_a_running_mesh_tool(cx: &mut TestAppContext) {
    let folder = Folder::new("drop-tool");
    let window = studio(cx);
    edit_faces(window, cx);
    run(
        window,
        cx,
        Command::Model(crate::edit_tools::ModelCommand::Tool(
            crate::edit_tools::tool::ToolKind::Inset,
        )),
    );
    assert!(get(window, cx, |s| s.model.tool.is_some()));
    drop_file(window, cx, folder.project("Dropped"));
    window
        .update(cx, |s, _, cx| {
            assert_eq!(names(&s.scene), ["Dropped"], "{}", s.status);
            assert!(s.model.tool.is_none() && s.model.last.is_none());
            assert_eq!(s.edit_mode, EditMode::Object);
            let opened = s.scene.clone();
            s.tool_pointer(glam::Vec2::new(300., 200.), cx);
            assert!(s.scene == opened, "the old tool reached the new project");
        })
        .unwrap();
}

#[gpui::test]
fn a_tool_ends_when_its_object_is_gone(cx: &mut TestAppContext) {
    use crate::edit_tools::{ModelCommand, tool::ToolKind};
    for kind in [ToolKind::Knife, ToolKind::LoopCut] {
        let window = studio(cx);
        let id = edit_faces(window, cx);
        run(window, cx, Command::Model(ModelCommand::Tool(kind)));
        window
            .update(cx, |s, _, cx| {
                if kind == ToolKind::Knife {
                    let points = &mut s.model.tool.as_mut().unwrap().points;
                    points.extend([glam::Vec3::ZERO, glam::Vec3::X]);
                    return;
                }
                let cage = s.selected_cage().unwrap();
                let at = |v: u32| {
                    let position = cage.mesh.positions[v as usize];
                    cage.world_transform.transform_point3(position)
                };
                let edges = cage.mesh.edges();
                let middles: Vec<_> = edges
                    .iter()
                    .filter_map(|edge| s.world_to_screen((at(edge[0]) + at(edge[1])) / 2.))
                    .collect();
                for middle in middles {
                    s.tool_pointer(middle, cx);
                    if s.model.tool.as_ref().unwrap().preview.is_some() {
                        return;
                    }
                }
                panic!("no edge ring under the pointer");
            })
            .unwrap();
        // What an agent's edit does. Whether it may while a tool runs is not
        // the point here.
        window
            .update(cx, |s, _, cx| {
                supersolid_core::ops::remove_objects(&mut s.scene, &[id]);
                s.select_objects(Default::default(), None);
                s.invalidate(true, cx);
            })
            .unwrap();
        press(window, cx, "enter");
        get(window, cx, |s| {
            assert!(s.model.tool.is_none());
            assert!(s.scene.object(id).is_none());
            assert!(s.status.ends_with("cancelled"), "{}", s.status);
        });
    }
}

#[gpui::test]
fn dropping_a_project_ends_sculpt_and_draw(cx: &mut TestAppContext) {
    let folder = Folder::new("drop-modes");
    let window = studio(cx);
    edit_faces(window, cx);
    window.update(cx, |s, _, cx| s.enter_sculpt(cx)).unwrap();
    assert!(get(window, cx, |s| s.is_sculpting()));
    drop_file(window, cx, folder.project("One"));
    get(window, cx, |s| {
        assert_eq!(names(&s.scene), ["One"]);
        assert!(!s.is_sculpting());
        assert!(!s.settings.sculpt_matcap);
    });
    run(
        window,
        cx,
        Command::Draw(crate::sketch::DrawCommand::NewSketch),
    );
    assert!(get(window, cx, |s| s.is_drawing()));
    drop_file(window, cx, folder.project("Two"));
    get(window, cx, |s| {
        assert_eq!(names(&s.scene), ["Two"]);
        assert!(!s.is_drawing());
    });
}

#[gpui::test]
fn an_agent_replacing_the_scene_ends_draw_and_late_dialogs(cx: &mut TestAppContext) {
    let folder = Folder::new("agent-replace");
    let path = folder.file("mine.supersolid");
    let window = studio(cx);
    run(
        window,
        cx,
        Command::Draw(crate::sketch::DrawCommand::NewSketch),
    );
    run(window, cx, Command::SaveAs);
    let handle = crate::agent::StudioHandle::new(window);
    cx.update(|cx| handle.new_scene(cx, true)).unwrap();
    assert!(!get(window, cx, |s| s.is_drawing()));
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    assert!(!path.exists(), "wrote the agent's scene to the user's file");
    // One undo step brings the user's scene and view back.
    run(window, cx, Command::Undo);
    assert!(get(window, cx, |s| !s.scene.objects.is_empty()));
}

#[gpui::test]
fn an_agent_cannot_replace_a_scene_with_unsaved_code_or_a_running_save(cx: &mut TestAppContext) {
    let folder = Folder::new("agent-refused");
    let window = studio(cx);
    type_shader_code(window, cx, "fifty lines of mine");
    let handle = crate::agent::StudioHandle::new(window);
    let before = get(window, cx, |s| s.scene.clone());
    let error = cx.update(|cx| handle.new_scene(cx, false)).unwrap_err();
    assert!(error.to_string().contains("shader code"), "{error}");
    assert_eq!(editor_text(window, cx), "fifty lines of mine");
    assert!(get(window, cx, |s| s.scene == before));
    let window = studio(cx);
    let path = folder.file("running.supersolid");
    window.update(cx, |s, _, cx| s.save_to(path, cx)).unwrap();
    let handle = crate::agent::StudioHandle::new(window);
    let error = cx.update(|cx| handle.new_scene(cx, false)).unwrap_err();
    assert!(error.to_string().contains("being saved"), "{error}");
    cx.run_until_parked();
    cx.update(|cx| handle.new_scene(cx, false)).unwrap();
}

/// Open `field` and type `text` into it, without Return.
fn type_value(window: Window, cx: &mut TestAppContext, field: Field, text: &str) {
    window
        .update(cx, |s, w, cx| {
            s.begin_field(field, w, cx);
            s.insert_field_text(text, cx);
        })
        .unwrap();
}

fn location_x(s: &Studio) -> f32 {
    let object = s.selected.and_then(|id| s.scene.object(id)).unwrap();
    object.transform.translation.x
}

#[gpui::test]
fn a_typed_value_is_saved_from_the_menu_and_the_keyboard(cx: &mut TestAppContext) {
    let folder = Folder::new("save-field");
    let path = folder.file("typed.supersolid");
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    window
        .update(cx, |s, _, _| s.path = Some(path.clone()))
        .unwrap();
    let saved_x = |path: &Path| {
        let scene = Scene::load(path).unwrap();
        scene.objects.last().unwrap().transform.translation.x
    };
    type_value(window, cx, Field::Translation(0), "25mm");
    run(window, cx, Command::Save);
    cx.run_until_parked();
    assert_eq!(saved_x(&path), 0.025);
    type_value(window, cx, Field::Translation(0), "40mm");
    press(window, cx, "cmd-s");
    assert_eq!(saved_x(&path), 0.04);
    assert_eq!(get(window, cx, |s| s.status.clone()), "Project saved");
    // A value that is wrong stops the save and stays open to be put right.
    type_value(window, cx, Field::Translation(0), "40mm+");
    press(window, cx, "cmd-s");
    get(window, cx, |s| {
        assert!(s.field_is_active(Field::Translation(0)));
        assert!(s.status.starts_with("Enter a distance"), "{}", s.status);
        assert!(!s.saving);
    });
}

#[gpui::test]
fn leaving_a_field_applies_it_and_escape_or_undo_drops_it(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    let field = Field::Translation(0);
    type_value(window, cx, field, "1");
    run(window, cx, Command::ToggleGrid);
    assert_eq!(get(window, cx, location_x), 1.);
    type_value(window, cx, field, "2");
    window
        .update(cx, |s, w, cx| {
            let press = gpui::MouseDownEvent {
                button: gpui::MouseButton::Middle,
                ..Default::default()
            };
            s.mouse_down(&press, w, cx);
        })
        .unwrap();
    assert_eq!(get(window, cx, location_x), 2.);
    // Text that is no value goes, and the message outlives the command's.
    type_value(window, cx, field, "3+");
    run(window, cx, Command::SetTool(super::Tool::Move));
    get(window, cx, |s| {
        assert!(s.active_field.is_none());
        assert!(s.status.starts_with("Value not applied"), "{}", s.status);
        assert_eq!(location_x(s), 2.);
    });
    type_value(window, cx, field, "4");
    press(window, cx, "cmd-z");
    get(window, cx, |s| {
        assert!(s.active_field.is_none());
        assert_eq!(location_x(s), 2., "undo went past the typing");
    });
    type_value(window, cx, field, "5");
    press(window, cx, "escape");
    assert_eq!(get(window, cx, location_x), 2.);
    // Nothing typed: undo means the last edit.
    window
        .update(cx, |s, w, cx| s.begin_field(field, w, cx))
        .unwrap();
    press(window, cx, "cmd-z");
    assert_eq!(get(window, cx, location_x), 1.);
}

#[gpui::test]
fn a_typed_value_counts_as_unsaved_work(cx: &mut TestAppContext) {
    let window = studio(cx);
    type_value(window, cx, Field::Translation(0), "3");
    assert!(close(window, cx));
    assert!(cx.has_pending_prompt());
}

#[gpui::test]
fn workspace_shortcuts_reach_past_the_code_editor(cx: &mut TestAppContext) {
    let folder = Folder::new("code-keys");
    let path = folder.file("shader.supersolid");
    let window = studio(cx);
    run(window, cx, Command::EditShader);
    cx.run_until_parked();
    let focused = |s: &Studio, w: &gpui::Window, cx: &gpui::App| s.code_editor_focused(w, cx);
    window
        .update(cx, |s, w, cx| {
            s.path = Some(path.clone());
            assert!(focused(s, w, cx));
        })
        .unwrap();
    press(window, cx, "cmd-s");
    assert!(path.exists(), "the shortcut did nothing");
    window
        .update(cx, |s, w, cx| {
            assert!(focused(s, w, cx), "saving took the keyboard")
        })
        .unwrap();
    press(window, cx, "cmd-k");
    assert!(get(window, cx, |s| s.palette_open));
    press(window, cx, "escape");
    window
        .update(cx, |s, w, cx| {
            assert!(!s.palette_open);
            assert!(focused(s, w, cx), "the palette kept the keyboard");
        })
        .unwrap();
}

#[gpui::test]
fn overlays_give_the_keyboard_back_to_the_node_canvas(cx: &mut TestAppContext) {
    let window = studio(cx);
    // Without a graph the tab shows no canvas to focus.
    window
        .update(cx, |s, _, cx| {
            let material = s.active_material_id().unwrap();
            s.edit_graph(material, true, cx, |_, _| {})
        })
        .unwrap();
    let nodes = Command::Dock(crate::ui::dock::DockCommand::Show("nodes"));
    run(window, cx, nodes);
    cx.run_until_parked();
    let on_canvas = |window: Window, cx: &mut TestAppContext| {
        window
            .update(cx, |s, w, _| s.material_editor.nodes.focus.is_focused(w))
            .unwrap()
    };
    assert!(on_canvas(window, cx));
    for (open, shut) in [
        ("cmd-k", "escape"),
        ("cmd-k", "cmd-k"),
        ("cmd-shift-t", "enter"),
    ] {
        press(window, cx, open);
        assert!(!on_canvas(window, cx), "{open} was not heard");
        press(window, cx, shut);
        assert!(on_canvas(window, cx), "{open}, {shut}");
    }
    // Saving closes the palette, and leaves the keyboard where it was.
    let folder = Folder::new("palette-save");
    let path = folder.file("saved.supersolid");
    window
        .update(cx, |s, _, _| s.path = Some(path.clone()))
        .unwrap();
    press(window, cx, "cmd-k");
    press(window, cx, "cmd-s");
    assert!(path.exists() && !get(window, cx, |s| s.palette_open));
    assert!(on_canvas(window, cx), "saving took the keyboard");
    choose_in_palette(window, cx, "Save project");
    assert!(on_canvas(window, cx), "saving took the keyboard");
    // So does an overlay that opens from the palette, once it closes.
    choose_in_palette(window, cx, "Color theme…");
    assert!(!on_canvas(window, cx));
    press(window, cx, "escape");
    assert!(on_canvas(window, cx), "the themes took the keyboard");
    // Any other command leaves the keyboard with the viewport, also after
    // the next overlay.
    choose_in_palette(window, cx, "Frame all visible geometry");
    assert!(!on_canvas(window, cx));
    press(window, cx, "cmd-k");
    press(window, cx, "escape");
    assert!(!on_canvas(window, cx));
}

/// Open the palette, search for `label` and run it.
fn choose_in_palette(window: Window, cx: &mut TestAppContext, label: &str) {
    press(window, cx, "cmd-k");
    window
        .update(cx, |s, _, _| {
            s.palette_query = label.into();
            assert_eq!(s.palette_items()[0].0, label);
        })
        .unwrap();
    press(window, cx, "enter");
    assert!(!get(window, cx, |s| s.palette_open));
}

#[gpui::test]
fn overlays_never_give_the_keyboard_to_an_editor_that_is_gone(cx: &mut TestAppContext) {
    let window = studio(cx);
    let check = |cx: &mut TestAppContext, what: &str| {
        press(window, cx, "cmd-k");
        press(window, cx, "escape");
        window
            .update(cx, |s, w, cx| {
                assert!(s.focus.is_focused(w), "after {what}");
                assert!(!s.code_editor_focused(w, cx), "after {what}");
            })
            .unwrap();
    };
    run(window, cx, Command::EditShader);
    press(window, cx, "cmd-k");
    press(window, cx, "cmd-j");
    assert!(!get(window, cx, |s| s.panels.dock.open));
    check(cx, "hiding the dock");
    run(window, cx, Command::EditShader);
    choose_in_palette(window, cx, "Show or hide the bottom dock");
    assert!(!get(window, cx, |s| s.panels.dock.open));
    window
        .update(cx, |s, w, _| assert!(s.focus.is_focused(w)))
        .unwrap();
    run(window, cx, Command::EditShader);
    press(window, cx, "cmd-k");
    window
        .update(cx, |s, _, cx| {
            s.open_menu(crate::ui::MenuKind::Add, crate::ui::Anchor::ToolRail, cx)
        })
        .unwrap();
    press(window, cx, "escape");
    check(cx, "a menu");
}

#[gpui::test]
fn dock_shortcuts_close_what_was_being_typed_into(cx: &mut TestAppContext) {
    let window = studio(cx);
    press(window, cx, "cmd-k");
    assert!(get(window, cx, |s| s.palette_open));
    press(window, cx, "cmd-alt-2");
    get(window, cx, |s| {
        assert!(s.panels.dock.shows("code"));
        assert!(!s.palette_open);
    });
    run(window, cx, Command::Add(Primitive::Cube));
    type_value(window, cx, Field::Translation(0), "7");
    press(window, cx, "cmd-j");
    get(window, cx, |s| {
        assert!(s.active_field.is_none());
        assert_eq!(location_x(s), 7.);
    });
}

#[gpui::test]
fn undo_never_selects_an_object_nobody_chose(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    run(window, cx, Command::SetEditMode(EditMode::Face));
    run(window, cx, Command::Undo);
    get(window, cx, |s| {
        assert_eq!(s.selected, None);
        assert!(s.selected_ids().is_empty());
        assert_eq!(s.edit_mode, EditMode::Object);
    });
    let count = get(window, cx, |s| s.scene.objects.len());
    run(window, cx, Command::Delete);
    get(window, cx, |s| {
        assert_eq!(s.scene.objects.len(), count);
        assert_eq!(s.status, "Select an object first");
    });
    // What a step brings back is selected again.
    run(window, cx, Command::Redo);
    let added = get(window, cx, |s| s.selected).expect("redo selected nothing");
    assert_eq!(
        get(window, cx, |s| s.scene.objects.last().unwrap().id),
        added
    );
    run(window, cx, Command::SelectAll);
    let all = get(window, cx, |s| s.selected_ids());
    assert!(all.len() > 1);
    run(window, cx, Command::Delete);
    run(window, cx, Command::Undo);
    assert_eq!(get(window, cx, |s| s.selected_ids()), all);
}

#[gpui::test]
fn undo_keeps_the_selected_faces_while_the_mesh_has_them(cx: &mut TestAppContext) {
    let window = studio(cx);
    edit_faces(window, cx);
    let one = supersolid_core::MeshElement::Face(1);
    let chosen = |cx: &mut TestAppContext| get(window, cx, |s| s.component_elements());
    let center = |cx: &mut TestAppContext| get(window, cx, |s| s.shown_center());
    window
        .update(cx, |s, _, _| s.set_components([one].into()))
        .unwrap();
    let start = center(cx).unwrap();
    window
        .update(cx, |s, _, cx| s.move_selection_median(0, start.x + 0.5, cx))
        .unwrap();
    let moved = center(cx).unwrap();
    assert!((moved.x - start.x - 0.5).abs() < 1e-5);
    run(window, cx, Command::Undo);
    assert_eq!(chosen(cx), [one].into());
    assert_eq!(center(cx), Some(start));
    run(window, cx, Command::Redo);
    assert_eq!(chosen(cx), [one].into());
    assert_eq!(center(cx), Some(moved));
    // The numbers of other faces say nothing about these.
    run(window, cx, Command::Triangulate);
    assert_eq!(chosen(cx).len(), 2);
    run(window, cx, Command::Undo);
    assert!(chosen(cx).is_empty());
    assert_eq!(center(cx), None);
}

#[gpui::test]
fn undo_leaves_the_view_where_it_is(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    run(window, cx, Command::ViewTop);
    let view = get(window, cx, |s| s.scene.camera);
    run(window, cx, Command::Undo);
    assert_eq!(get(window, cx, |s| s.scene.camera), view);
    run(window, cx, Command::Redo);
    assert_eq!(get(window, cx, |s| s.scene.camera), view);
    // An agent sets the view as an edit of its own.
    let handle = crate::agent::StudioHandle::new(window);
    let op = supersolid_core::ops::Op::View(supersolid_core::ops::ViewOp {
        yaw: Some(40.),
        ..Default::default()
    });
    cx.update(|cx| handle.apply(cx, &[op])).unwrap();
    assert_ne!(get(window, cx, |s| s.scene.camera), view);
    run(window, cx, Command::Undo);
    assert_eq!(get(window, cx, |s| s.scene.camera), view);
}

#[gpui::test]
fn undoing_a_rename_leaves_the_view_where_it_is(cx: &mut TestAppContext) {
    let folder = Folder::new("undo-rename");
    let path = folder.project("plate");
    let window = studio(cx);
    window
        .update(cx, |s, _, cx| s.open_from(path, false, cx))
        .unwrap();
    cx.run_until_parked();
    type_value(window, cx, Field::Name, "bracket");
    press(window, cx, "enter");
    run(window, cx, Command::ViewTop);
    let view = get(window, cx, |s| s.scene.camera);
    run(window, cx, Command::Undo);
    get(window, cx, |s| {
        assert_eq!(names(&s.scene), ["plate"]);
        assert_eq!(s.scene.camera, view);
    });
}

#[gpui::test]
fn undoing_an_agents_new_scene_brings_the_view_back(cx: &mut TestAppContext) {
    let folder = Folder::new("undo-agent-scene");
    let path = folder.obj();
    let window = studio(cx);
    let camera = |cx: &mut TestAppContext| get(window, cx, |s| s.scene.camera);
    run(window, cx, Command::ViewTop);
    let top = camera(cx);
    window
        .update(cx, |s, _, cx| s.open_from(path, true, cx))
        .unwrap();
    cx.run_until_parked();
    let framed = camera(cx);
    let handle = crate::agent::StudioHandle::new(window);
    // Its starter objects are the ones the project began with.
    cx.update(|cx| handle.new_scene(cx, false)).unwrap();
    let theirs = camera(cx);
    assert!(top != framed && framed != theirs);
    run(window, cx, Command::Undo);
    assert_eq!(camera(cx), framed);
    // The steps before it still know the views they set.
    run(window, cx, Command::Undo);
    assert_eq!(camera(cx), top);
    run(window, cx, Command::Redo);
    run(window, cx, Command::Redo);
    assert_eq!(camera(cx), theirs);
}

#[gpui::test]
fn hidden_and_locked_objects_say_why_they_cannot_be_edited(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    let id = get(window, cx, |s| s.selected.unwrap());
    let count = get(window, cx, |s| s.scene.objects.len());
    run(window, cx, Command::ToggleVisible(id));
    for command in [Command::Delete, Command::Duplicate, Command::Subdivide] {
        run(window, cx, command);
        get(window, cx, |s| {
            assert_eq!(s.status, "Show or unlock the object first");
            assert_eq!(s.command_unavailable(command), Some(s.status.as_str()));
            assert_eq!(s.scene.objects.len(), count);
        });
    }
    press(window, cx, "g");
    get(window, cx, |s| {
        assert!(s.transform_drag.is_none());
        assert_eq!(s.status, "Show or unlock the object first");
        // The outliner still shows it as selected, so it can be deselected.
        assert!(s.listed_ids().contains(&id));
    });
}

#[gpui::test]
fn deleting_an_object_frees_its_data(cx: &mut TestAppContext) {
    let window = studio(cx);
    let blocks = |s: &Studio| (s.scene.meshes.len(), s.scene.materials.len());
    let before = get(window, cx, blocks);
    run(window, cx, Command::Add(Primitive::Sphere));
    let with = get(window, cx, blocks);
    assert_ne!(before, with);
    run(window, cx, Command::Delete);
    assert_eq!(get(window, cx, blocks), before);
    run(window, cx, Command::Undo);
    assert_eq!(get(window, cx, blocks), with);
    get(window, cx, |s| s.scene.validate().unwrap());
}

#[gpui::test]
fn texture_fields_show_the_slot_they_edit(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    window
        .update(cx, |s, w, cx| {
            let id = s.selected.unwrap();
            assert!(s.key_field(Field::Roughness, cx));
            let first = s.scene.material_slots(id)[0];
            s.scene
                .material_mut(first)
                .unwrap()
                .material
                .texture_scale
                .x = 2.;
            let field = Field::TextureScale(0);
            assert!(s.field_keyable(field) && s.field_keyable(Field::Roughness));
            let material = supersolid_core::Material::default();
            let second = s.scene.create_material_data("Second", material).unwrap();
            if let supersolid_core::ObjectData::Mesh { materials, .. } =
                &mut s.scene.object_mut(id).unwrap().data
            {
                materials.push(second);
            }
            s.execute(
                Command::Prop(crate::props::PropCommand::Slot(
                    crate::ui::material_slots::SlotCommand::Activate(1),
                )),
                w,
                cx,
            );
            assert_eq!(s.active_material_id(), Some(second));
            assert_eq!(s.field_numeric_value(field), Some(1.));
            // The first slot's value is a change here, not "unchanged".
            s.begin_field(field, w, cx);
            s.insert_field_text("2", cx);
            s.commit_field(cx);
            assert_eq!(s.active_material().unwrap().texture_scale.x, 2.);
            // Keys belong to the first slot.
            for field in [field, Field::Roughness] {
                assert!(!s.field_keyable(field), "{field:?}");
                let keys = s.scene.animation.clone();
                let frame = s.scene.animation.frame;
                s.delete_selection_keys(Some(frame), Some(field), cx);
                assert_eq!(s.status, "That value cannot be keyed");
                assert!(s.scene.animation == keys, "deleted the first slot's key");
            }
        })
        .unwrap();
}

#[gpui::test]
fn typed_rotations_stay_as_typed(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(window, cx, Command::Add(Primitive::Cube));
    let field = Field::Rotation(1);
    window
        .update(cx, |s, w, cx| {
            let mut enter = |s: &mut Studio, text: &str| {
                s.begin_field(field, w, cx);
                s.insert_field_text(text, cx);
                s.commit_field(cx);
            };
            enter(s, "-90");
            assert_eq!(s.field_value(field), "-90");
            enter(s, "0");
        })
        .unwrap();
    // A full turn keyed by typing it is a full turn.
    window
        .update(cx, |s, w, cx| {
            s.key_field(field, cx);
            s.go_to_frame(24., cx);
            s.begin_field(field, w, cx);
            s.insert_field_text("360", cx);
            s.commit_field(cx);
            assert_eq!(
                s.field_key_state(field),
                Some(crate::anim::KeyState::Changed)
            );
            s.key_field(field, cx);
            let id = s.selected.unwrap();
            let curve = s.scene.animation.curve(id, "transform.rotation.y").unwrap();
            assert_eq!(curve.evaluate(24.), std::f32::consts::TAU);
        })
        .unwrap();
}

#[gpui::test]
fn a_shader_error_is_reported_once(cx: &mut TestAppContext) {
    let window = studio(cx);
    window
        .update(cx, |s, _, _| {
            s.note_shader_error(Some("bad shader".into()));
            assert_eq!(s.status, "bad shader");
            s.status = "Project saved".into();
            s.note_shader_error(Some("bad shader".into()));
            assert_eq!(s.status, "Project saved");
            s.note_shader_error(None);
            s.note_shader_error(Some("bad shader".into()));
            assert_eq!(s.status, "bad shader");
        })
        .unwrap();
}

#[gpui::test]
fn mesh_letters_do_nothing_behind_draw(cx: &mut TestAppContext) {
    let window = studio(cx);
    run(
        window,
        cx,
        Command::Draw(crate::sketch::DrawCommand::NewSketch),
    );
    let before = get(window, cx, |s| s.scene.clone());
    for key in ["g", "r", "s", "e", "i", "b", "l", "d"] {
        for modifier in ["shift", "alt"] {
            press(window, cx, &format!("{modifier}-{key}"));
            get(window, cx, |s| {
                assert!(s.is_drawing(), "{modifier}-{key} left Draw");
                assert!(s.transform_drag.is_none(), "{modifier}-{key}");
            });
        }
    }
    assert!(get(window, cx, |s| s.scene == before));
}

#[test]
fn every_edit_is_counted() {
    // Setting the flag alone would let a save that is running mark the edit
    // as saved. The smoke walk may: it puts states up, not edits.
    fn visit(folder: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if !path.to_string_lossy().contains("smoke") {
                let text = std::fs::read_to_string(&path).unwrap();
                let set = concat!(".dirty", " = true");
                let count = text.matches(set).count();
                let allowed = usize::from(path.ends_with("app/document.rs"));
                if count > allowed {
                    found.push(path.display().to_string());
                }
            }
        }
    }
    let mut found = Vec::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    visit(&source, &mut found);
    assert!(found.is_empty(), "use `mark_edited` in {found:?}");
}

#[gpui::test]
fn names_take_composed_text(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let window = studio(cx);
    window
        .update(cx, |s, w, cx| s.begin_field(Field::Name, w, cx))
        .unwrap();
    // The first frame with the field open hands typing to the system.
    cx.run_until_parked();
    assert!(get(window, cx, |s| s.system_types_into_field()));
    press(window, cx, "a");
    let text = |window: Window, cx: &mut TestAppContext| {
        get(window, cx, |s| s.active_field.clone().unwrap().1)
    };
    assert_eq!(text(window, cx), "a");
    window
        .update(cx, |s, w, cx| {
            // A dead key, then its letter.
            s.replace_and_mark_text_in_range(None, "´", None, w, cx);
            assert_eq!(s.marked_text_range(w, cx), Some(1..2));
            s.replace_text_in_range(None, "é", w, cx);
            assert_eq!(s.marked_text_range(w, cx), None);
            // An input method composing, and an emoji.
            s.replace_and_mark_text_in_range(None, "はこ", None, w, cx);
            s.replace_text_in_range(None, "箱", w, cx);
            s.replace_text_in_range(None, "🙂", w, cx);
            // The accent menu replaces the letter before the caret.
            s.replace_text_in_range(None, "e", w, cx);
            let end = s.selected_text_range(false, w, cx).unwrap().range.end;
            s.replace_text_in_range(Some(end - 1..end), "è", w, cx);
        })
        .unwrap();
    assert_eq!(text(window, cx), "aé箱🙂è");
    press(window, cx, "enter");
    let name = get(window, cx, |s| {
        s.scene.object(s.selected.unwrap()).unwrap().name.clone()
    });
    assert_eq!(name, "aé箱🙂è");
}

#[gpui::test]
fn values_and_names_too_long_keep_what_was_there(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let window = studio(cx);
    window
        .update(cx, |s, w, cx| {
            s.begin_field(Field::Name, w, cx);
            s.replace_text_in_range(None, &"x".repeat(120), w, cx);
            s.replace_text_in_range(None, "too long by a bit", w, cx);
            assert_eq!(s.active_field.as_ref().unwrap().1, "x".repeat(120));
            assert_eq!(s.status, "That name is too long");
            s.replace_and_mark_text_in_range(None, "abc", None, w, cx);
            s.replace_text_in_range(None, "", w, cx);
            assert_eq!(s.active_field.as_ref().unwrap().1, "x".repeat(120));
        })
        .unwrap();
}

#[gpui::test]
fn repaints_share_one_component_selection(cx: &mut TestAppContext) {
    let window = studio(cx);
    edit_faces(window, cx);
    window
        .update(cx, |s, _, cx| {
            let shown = s.shown_components();
            assert_eq!(shown.elements.len(), 6);
            assert_eq!(shown.vertices.len(), 8);
            assert_eq!(shown.center, s.selection_center());
            assert_eq!(shown.faces(s), &s.selected_faces());
            assert!(std::rc::Rc::ptr_eq(&shown, &s.shown_components()));
            // Another selection, and the same one after the mesh moved.
            s.set_components([supersolid_core::MeshElement::Face(0)].into());
            assert_eq!(s.shown_components().vertices, s.component_vertices());
            let id = s.selected.unwrap();
            for position in &mut s.scene.object_mesh_mut(id).unwrap().positions {
                position.x += 3.;
            }
            s.invalidate(true, cx);
            assert_eq!(s.shown_components().center, s.selection_center());
            assert!(s.shown_center().unwrap().x > 1.);
        })
        .unwrap();
}

/// Compositors that draw no title bar leave the window's buttons to us, as
/// Windows does.
#[cfg(target_os = "linux")]
#[gpui::test]
fn the_title_bar_has_window_buttons_where_the_system_draws_none(cx: &mut TestAppContext) {
    let window = studio(cx);
    let any: AnyWindowHandle = window.into();
    let mut view = gpui::VisualTestContext::from_window(any, cx);
    assert!(view.debug_bounds("window-close").is_none());
    cx.simulate_window_decorations_change(
        any,
        gpui::Decorations::Client {
            tiling: gpui::Tiling::default(),
        },
    );
    window.update(cx, |_, _, cx| cx.notify()).unwrap();
    cx.run_until_parked();
    // Also in the smallest window: they never slide off the edge.
    for width in [px(1512.), px(1000.)] {
        view.simulate_resize(size(width, px(650.)));
        let mut right = width;
        for button in ["window-close", "window-maximize", "window-minimize"] {
            let bounds = view.debug_bounds(button).expect(button);
            assert_eq!(bounds.right(), right, "{button}");
            right = bounds.left();
        }
    }
}

#[gpui::test]
fn projects_always_get_an_extension_the_app_opens(cx: &mut TestAppContext) {
    let folder = Folder::new("save-extension");
    let window = studio(cx);
    for (typed, saved) in [
        ("bracket", "bracket.supersolid"),
        ("bracket v1.2", "bracket v1.2.supersolid"),
        ("old.mallow", "old.mallow"),
    ] {
        run(window, cx, Command::SaveAs);
        cx.simulate_new_path_selection(|_| Some(folder.file(typed)));
        cx.run_until_parked();
        assert!(folder.file(saved).exists(), "{typed}");
    }
}

#[gpui::test]
fn a_running_step_export_counts_as_an_export(cx: &mut TestAppContext) {
    let folder = Folder::new("step-export");
    let path = folder.file("bracket.step");
    let window = studio_with_kernel(cx);
    run(window, cx, Command::Cad(crate::cad::CadCommand::ExportStep));
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    // One step at a time: the kernel answers long after the dialog closes.
    while !get(window, cx, |s| s.cad.exporting()) {
        assert!(cx.executor().tick());
    }
    assert!(close(window, cx) && cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(path.exists());
    assert!(!close(window, cx));
}

#[gpui::test]
fn a_part_import_waits_for_a_transform_to_end(cx: &mut TestAppContext) {
    let folder = Folder::new("step-import");
    let path = folder.file("bracket.step");
    let window = studio_with_kernel(cx);
    run(window, cx, Command::Cad(crate::cad::CadCommand::ExportStep));
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    let count = get(window, cx, |s| s.scene.objects.len());
    window
        .update(cx, |s, _, cx| {
            s.import_step_from(path, cx);
            s.start_transform(super::Tool::Move, None, true, cx);
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |s, _, cx| s.finish_transform(true, cx))
        .unwrap();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    get(window, cx, |s| {
        assert_eq!(s.scene.objects.len(), count + 1, "{}", s.status);
    });
}

#[gpui::test]
fn closing_in_the_middle_of_an_edit_asks(cx: &mut TestAppContext) {
    let window = studio(cx);
    press(window, cx, "g");
    assert!(get(window, cx, |s| s.transform_drag.is_some() && !s.dirty));
    assert!(close(window, cx));
    assert!(cx.has_pending_prompt());
}

#[gpui::test]
fn closing_in_the_middle_of_a_timeline_drag_asks(cx: &mut TestAppContext) {
    let window = studio(cx);
    add_keyed_cube(window, cx);
    drag_in_timeline(window, cx, Grip::KeyRow);
    assert!(!get(window, cx, |s| s.dirty));
    assert!(close(window, cx), "closed over keys being moved");
    assert!(cx.has_pending_prompt());
}

#[gpui::test]
fn an_import_leaves_units_sizes_and_the_section_alone(cx: &mut TestAppContext) {
    use supersolid_core::{LengthUnit, SectionView, Units};
    let own = |scene: &Scene| (scene.units, scene.parameters.clone(), scene.section);
    let folder = Folder::new("import-fields");
    let saved = folder.file("kept.supersolid");
    let window = studio(cx);
    let before = window
        .update(cx, |s, _, cx| {
            let inches = Units::new(LengthUnit::Inch);
            s.scene.units = inches;
            s.scene.parameters.add("wall", "1/8", inches).unwrap();
            s.scene.section = SectionView::new(glam::Vec3::ZERO, glam::Vec3::X);
            s.open_from(folder.obj(), true, cx);
            own(&s.scene)
        })
        .unwrap();
    cx.run_until_parked();
    let count = get(window, cx, |s| s.scene.objects.len());
    assert!(get(window, cx, |s| own(&s.scene)) == before);
    window
        .update(cx, |s, _, cx| s.save_to(saved.clone(), cx))
        .unwrap();
    cx.run_until_parked();
    let file = Scene::load(&saved).unwrap();
    assert!(own(&file) == before && file.objects.len() == count);
    run(window, cx, Command::Undo);
    get(window, cx, |s| {
        assert_eq!(s.scene.objects.len(), count - 1);
        assert!(own(&s.scene) == before);
    });
}

/// Stepping the playhead makes the changes follow each other as in a drag, so
/// a slow viewport is drawn smaller for the moment.
#[gpui::test]
fn an_image_of_a_moving_view_has_the_full_size(cx: &mut TestAppContext) {
    use supersolid_render::RenderMode;
    let folder = Folder::new("export-size");
    let window = studio(cx);
    window
        .update(cx, |s, w, cx| {
            s.execute(Command::SetMode(RenderMode::Rendered), w, cx);
            let (width, height) = (s.settings.width, s.settings.height);
            let pixels = u64::from(width) * u64::from(height);
            s.pacing.measured(RenderMode::Rendered, pixels, 40.);
            for frame in [2., 3.] {
                s.go_to_frame(frame, cx);
            }
            assert!(s.request().settings.width < width, "the view is not slow");
            s.export_image_to(folder.file("view.png"), cx);
            let size = format!("{width} × {height} px");
            assert!(s.status.contains(&size), "{} is not {size}", s.status);
        })
        .unwrap();
}

#[gpui::test]
fn a_part_is_not_drawn_as_the_last_documents_part(cx: &mut TestAppContext) {
    use supersolid_core::{
        FeatureKind, FeatureOperation, PartData, Placement, PrimitiveFeature, PrimitiveShape,
    };
    let block = |height: f32| {
        let mut part = PartData::new(1, "Block");
        part.push_feature(
            "Block",
            FeatureKind::Primitive(PrimitiveFeature {
                shape: PrimitiveShape::Box {
                    size: glam::Vec3::new(1., height, 1.),
                },
                placement: Placement::default(),
                operation: FeatureOperation::Join,
            }),
        );
        let mut scene = Scene::empty();
        scene.add_part("Block", part).unwrap();
        scene
    };
    let [old, new] = [block(1.), block(2.)];
    let id = old.parts[0].id;
    assert_eq!(id, new.parts[0].id, "ids start over in every document");
    let window = studio_with_kernel(cx);
    window
        .update(cx, |s, _, cx| {
            s.adopt_restored_scene(old, "Old", &[], false, cx)
        })
        .unwrap();
    cx.run_until_parked();
    assert!(get(window, cx, |s| s
        .scene
        .part(id)
        .unwrap()
        .is_evaluated()));
    // From here on no kernel answers, so the new part has no shape yet.
    window
        .update(cx, |s, _, cx| {
            s.shutdown_cad();
            s.adopt_restored_scene(new, "New", &[], false, cx);
        })
        .unwrap();
    cx.run_until_parked();
    get(window, cx, |s| {
        assert!(s.scene.part(id).unwrap().is_pending());
        assert!(s.scene_snapshot.scene.part(id).unwrap().is_pending());
        assert!(s.scene_snapshot.edits.is_empty(), "drew the old block");
    });
}
