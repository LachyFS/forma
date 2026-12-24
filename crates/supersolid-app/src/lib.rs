//! Supersolid's GPUI workspace as a library.
//!
//! The `supersolid` executable parses its command line, builds a GPUI
//! application with [`Assets`] and calls [`run_studio`] once it launches. A
//! browser crate can do the same with a web `gpui::Application`.
//!
//! Pieces that only make sense in a native process are compiled out on
//! `target_family = "wasm"`: the application menus, the updater worker, the
//! CAD worker process and the smoke and UI-capture harnesses.
// Helpers that only the native harnesses call are dead in the browser build.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

mod anim;
mod app;
mod cad;
mod cad_tools;
#[cfg(not(target_family = "wasm"))]
mod capture;
#[cfg(not(target_family = "wasm"))]
mod capture_shots;
mod code_editor;
#[cfg(target_os = "macos")]
mod drive;
mod edit_tools;
mod exchange;
mod frame_pacing;
#[cfg(not(target_family = "wasm"))]
mod latency;
mod material_editor;
mod mesh_commands;
mod modelling;
mod part_preview;
mod platform;
mod props;
// The browser has no threads to block: its worker is a task on the page's
// event loop with the same API.
#[cfg_attr(target_family = "wasm", path = "platform/render_worker_web.rs")]
mod render_worker;
mod sculpt;
mod shading_pie;
mod sketch;
#[cfg(not(target_family = "wasm"))]
mod smoke;
mod startup;
#[cfg(test)]
mod test_studio;
#[cfg(test)]
#[allow(dead_code)]
mod testing;
mod text_entry;
mod theme;
mod timeline;
#[cfg(target_os = "macos")]
mod trackpad;
mod transform;
mod ui;
mod updater;
mod viewport;
mod viewport_lights;

#[cfg(target_os = "macos")]
pub use drive::DriveOptions;
pub use supersolid_render::Backend;
pub use ui::assets::Assets;

/// Automation of the open Studio for agents (the browser's WebMCP tools),
/// and the session's agent call log. See [`run_studio_with`].
pub mod agent {
    pub use crate::app::agent::{
        AgentCall, AgentLog, InteractionMode, NamedView, SelectionInfo, StudioHandle, ViewportPng,
        ViewportStatus,
    };
    pub use supersolid_render::RenderMode;
}

use app::{Command, Studio};
#[cfg(not(target_family = "wasm"))]
use gpui::KeyBinding;
use gpui::{
    App, AppContext, Bounds, QuitMode, WindowBounds, WindowHandle, WindowOptions, px, size,
};
use std::path::PathBuf;

/// Application-wide actions, bound to the menus and the window shortcuts.
pub mod actions {
    gpui::actions!(
        supersolid,
        [
            NewProject,
            OpenProject,
            SaveProject,
            SaveProjectAs,
            ImportObj,
            ExportObj,
            ImportStl,
            ExportStl,
            ImportGltf,
            ExportGltf,
            ExportPng,
            Undo,
            Redo,
            Commands,
            ColorTheme,
            FrameAll,
            Measurements,
            BevelEdges,
            TriangulateFaces,
            FlipNormals,
            RecalculateNormals,
            ApplyScale,
            ApplyRotationScale,
            CenterOrigin,
            AddPartBox,
            AddPartCylinder,
            AddPartSphere,
            ExtrudeSketch,
            CombineJoin,
            CombineCut,
            CombineIntersect,
            ConvertToPart,
            ConvertToMesh,
            ImportStep,
            ExportStep,
            Help,
            CheckForUpdates,
            Quit
        ]
    );
}
use actions::*;

/// An unattended native run that drives the window and then quits.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug, PartialEq)]
pub enum Harness {
    /// The long-running regression walk (`--smoke-test`), writing evidence to the directory.
    Smoke(PathBuf),
    /// Full-window PNGs of named workspace states (`--ui-capture`); all states when empty.
    Capture {
        output: PathBuf,
        scenarios: Vec<String>,
    },
    /// Input-to-display latency of the real interactions (`--latency-bench`), in a hidden
    /// window, written to a JSON file; every scene and interaction when `filter` is empty.
    Latency {
        output: PathBuf,
        filter: Vec<String>,
    },
    /// A script works the window, which is never shown (`--drive`).
    #[cfg(target_os = "macos")]
    Drive(DriveOptions),
}

#[cfg(not(target_family = "wasm"))]
impl Harness {
    /// The harness's own theme preference, where it keeps one.
    fn theme_path(&self) -> Option<PathBuf> {
        match self {
            Self::Smoke(output) | Self::Capture { output, .. } => {
                Some(output.join("preferences/color-theme"))
            }
            Self::Latency { .. } => None,
            #[cfg(target_os = "macos")]
            Self::Drive(options) => Some(options.theme_path()),
        }
    }
}

/// What [`run_studio`] opens.
#[derive(Clone, Debug)]
pub struct StudioOptions {
    /// Renderer for the viewport and exports.
    pub backend: Backend,
    /// File that keeps the chosen color theme. `None` keeps theme changes for
    /// this session only. The default is the platform's configuration
    /// directory, where it has one.
    pub theme_path: Option<PathBuf>,
    /// Project to open once the window is up.
    pub project: Option<PathBuf>,
    /// Run a harness instead of an interactive session. Harnesses keep their
    /// theme preference inside their output directory.
    #[cfg(not(target_family = "wasm"))]
    pub harness: Option<Harness>,
}

impl Default for StudioOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            theme_path: theme::preference_path(),
            project: None,
            #[cfg(not(target_family = "wasm"))]
            harness: None,
        }
    }
}

/// Let quits that the system starts ask about unsaved work: the Dock's Quit,
/// logging out and shutting down on macOS, where GPUI has no hook for them.
/// Call it before `gpui::Application::run`.
pub fn guard_system_quit() {
    #[cfg(target_os = "macos")]
    platform::terminate::install();
}

/// Open the Supersolid window in a launched GPUI application and wire up its
/// actions. Call it from `gpui::Application::run`, after `with_assets(Assets)`.
///
/// GPUI 0.3 opens windows asynchronously, so the window, its actions and any
/// harness start on the next turn of the event loop. Failing to open the
/// window panics, as the native app always has.
pub fn run_studio(cx: &mut App, options: StudioOptions) {
    run_studio_with(cx, options, |_, _| {});
}

/// [`run_studio`], then `on_open` with a handle to the Studio once its window
/// is up (and, in the browser, once the autosave has been restored). The
/// browser build starts answering WebMCP tool calls here.
pub fn run_studio_with(
    cx: &mut App,
    options: StudioOptions,
    on_open: impl FnOnce(agent::StudioHandle, &mut App) + 'static,
) {
    platform::init(cx);
    ui::register_fonts(cx);
    #[cfg(target_family = "wasm")]
    ui::ask_in_window(cx);
    // Closing the only window ends the session on every platform.
    cx.set_quit_mode(QuitMode::LastWindowClosed);
    let StudioOptions {
        backend,
        theme_path,
        project,
        #[cfg(not(target_family = "wasm"))]
        harness,
    } = options;
    #[cfg(not(target_family = "wasm"))]
    let (unattended, theme_path) = match &harness {
        // Harnesses use an isolated preference file and never change the user's theme.
        Some(harness) => (true, harness.theme_path()),
        None => (false, theme_path),
    };
    #[cfg(target_family = "wasm")]
    let unattended = false;
    // The latency bench and a driven run draw the window themselves, on
    // their own clock.
    let usual_size = size(px(1512.), px(960.));
    #[cfg(not(target_family = "wasm"))]
    let (hidden, opening_size) = match &harness {
        Some(Harness::Latency { .. }) => (true, usual_size),
        #[cfg(target_os = "macos")]
        Some(Harness::Drive(options)) => (true, size(px(options.size.0), px(options.size.1))),
        _ => (false, usual_size),
    };
    #[cfg(target_family = "wasm")]
    let (hidden, opening_size) = (false, usual_size);
    let bounds = Bounds::centered(None, opening_size, cx);
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // GNOME keeps an unfocused new X11 window hidden, and GPUI stops
            // drawing a hidden window, so captures there need the focus.
            focus: !unattended || cfg!(target_os = "linux"),
            show: !hidden,
            window_min_size: Some(size(px(1000.), px(650.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Supersolid".into()),
                appears_transparent: true,
                // Center the 12-pixel macOS controls in our 40-pixel title bar.
                traffic_light_position: Some(gpui::point(px(14.), px(14.))),
            }),
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| Studio::new(backend, theme_path, window, cx)),
    );
    cx.spawn(async move |cx| {
        let window = opening.await.expect("could not open Supersolid window");
        cx.update(|cx| {
            register_actions(window, cx);
            #[cfg(target_os = "macos")]
            if !unattended {
                let mut app = cx.to_async();
                platform::terminate::before_quit(move || {
                    let may_quit = window.update(&mut app, |s, w, cx| {
                        let may_quit = s.should_close(w, cx);
                        if !may_quit {
                            // The question may be behind another app's windows.
                            cx.activate(true);
                        }
                        may_quit
                    });
                    // Without a window the user has already answered.
                    may_quit.unwrap_or(true)
                });
            }
            #[cfg(not(target_family = "wasm"))]
            set_menus(cx);
            #[cfg(not(target_family = "wasm"))]
            match harness {
                Some(Harness::Smoke(output)) => return smoke::start(window, output, cx),
                Some(Harness::Capture { output, scenarios }) => {
                    return capture::start(window, output, scenarios, cx);
                }
                Some(Harness::Latency { output, filter }) => {
                    return latency::start(window, output, filter, cx);
                }
                #[cfg(target_os = "macos")]
                Some(Harness::Drive(options)) => {
                    if let Some(path) = project {
                        let _ = window.update(cx, |s, _, cx| s.open_at_launch(path, cx));
                    }
                    return drive::start(window, options, cx);
                }
                None => {}
            }
            if let Some(path) = project {
                let _ = window.update(cx, |s, _, cx| s.open_at_launch(path, cx));
            }
            // In the browser, automation starts once the autosave has been
            // restored, so it never edits a scene the restore then replaces.
            #[cfg(target_family = "wasm")]
            if let Ok(restored) = window.update(cx, |s, w, cx| s.start_autosave(w, cx)) {
                cx.spawn(async move |cx| {
                    let _ = restored.await;
                    cx.update(|cx| on_open(agent::StudioHandle::new(window), cx));
                })
                .detach();
            }
            #[cfg(not(target_family = "wasm"))]
            on_open(agent::StudioHandle::new(window), cx);
            cx.activate(true);
        });
    })
    .detach();
}

/// Route the application actions to the Studio in `window`, and bind the
/// window-level shortcuts.
fn register_actions(window: WindowHandle<Studio>, cx: &mut App) {
    // Leave the GPU driver before its exit-time teardown runs.
    cx.on_app_quit(move |cx| {
        let _ = window.update(cx, |s, _, _| {
            s.shutdown_renderer();
            s.shutdown_cad();
        });
        async {}
    })
    .detach();
    // The menu bar and the bound keys reach us while GPUI has the window in
    // hand for them, when it cannot be updated. It can right after.
    macro_rules! register {
        ($action:ty, $command:expr) => {
            cx.on_action(move |_: &$action, cx| {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |s, w, cx| s.execute($command, w, cx));
                });
            });
        };
    }
    register!(NewProject, Command::New);
    register!(OpenProject, Command::Open);
    register!(SaveProject, Command::Save);
    register!(SaveProjectAs, Command::SaveAs);
    register!(ImportObj, Command::ImportObj);
    register!(ExportObj, Command::ExportObj);
    register!(ImportStl, Command::ImportStl);
    register!(ExportStl, Command::ExportStl);
    register!(ImportGltf, Command::ImportGltf);
    register!(ExportGltf, Command::ExportGltf);
    register!(ExportPng, Command::ExportImage);
    register!(Undo, Command::Undo);
    register!(Redo, Command::Redo);
    register!(Commands, Command::TogglePalette);
    register!(ColorTheme, Command::ToggleTheme);
    register!(FrameAll, Command::FrameAll);
    register!(Measurements, Command::ToggleMeasurements);
    register!(BevelEdges, Command::Bevel);
    register!(TriangulateFaces, Command::Triangulate);
    register!(FlipNormals, Command::FlipNormals);
    register!(RecalculateNormals, Command::RecalculateNormals);
    register!(ApplyScale, Command::ApplyScale);
    register!(ApplyRotationScale, Command::ApplyRotationScale);
    register!(CenterOrigin, Command::CenterOrigin);
    {
        use cad::{CadCommand, PartShape};
        use supersolid_core::FeatureOperation;
        register!(
            AddPartBox,
            Command::Cad(CadCommand::AddPart(PartShape::Box))
        );
        register!(
            AddPartCylinder,
            Command::Cad(CadCommand::AddPart(PartShape::Cylinder))
        );
        register!(
            AddPartSphere,
            Command::Cad(CadCommand::AddPart(PartShape::Sphere))
        );
        register!(ExtrudeSketch, Command::Cad(CadCommand::ExtrudeSketch));
        register!(
            CombineJoin,
            Command::Cad(CadCommand::Combine(FeatureOperation::Join))
        );
        register!(
            CombineCut,
            Command::Cad(CadCommand::Combine(FeatureOperation::Cut))
        );
        register!(
            CombineIntersect,
            Command::Cad(CadCommand::Combine(FeatureOperation::Intersect))
        );
        register!(ConvertToPart, Command::Cad(CadCommand::ConvertToPart));
        register!(ConvertToMesh, Command::Cad(CadCommand::ConvertToMesh));
        register!(ImportStep, Command::Cad(CadCommand::ImportStep));
        register!(ExportStep, Command::Cad(CadCommand::ExportStep));
    }
    register!(Help, Command::ToggleHelp);
    register!(CheckForUpdates, Command::CheckForUpdates);
    cx.on_action(move |_: &Quit, cx| {
        cx.defer(move |cx| {
            let _ = window.update(cx, |s, w, cx| {
                if s.should_close(w, cx) {
                    w.remove_window();
                }
            });
        });
    });
    // A page cannot close its tab, and ⌘W / Ctrl+W belong to the browser.
    #[cfg(not(target_family = "wasm"))]
    cx.bind_keys([
        KeyBinding::new(platform_shortcut("cmd-q", "ctrl-q"), Quit, None),
        KeyBinding::new(platform_shortcut("cmd-w", "ctrl-w"), Quit, None),
    ]);
}

/// The native application menu bar. Browsers have none.
#[cfg(not(target_family = "wasm"))]
fn set_menus(cx: &mut App) {
    use gpui::{Menu, MenuItem};
    cx.set_menus([
        Menu::new("Supersolid").items([
            MenuItem::action("Keyboard shortcuts", Help),
            MenuItem::action("Check for updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Quit Supersolid", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New project", NewProject),
            MenuItem::action("Open…", OpenProject),
            MenuItem::action("Save", SaveProject),
            MenuItem::action("Save as…", SaveProjectAs),
            MenuItem::separator(),
            MenuItem::action("Import OBJ…", ImportObj),
            MenuItem::action("Export OBJ…", ExportObj),
            MenuItem::action("Import STL…", ImportStl),
            MenuItem::action("Export STL…", ExportStl),
            MenuItem::action("Import STEP…", ImportStep),
            MenuItem::action("Export STEP…", ExportStep),
            MenuItem::action("Import glTF…", ImportGltf),
            MenuItem::action("Export glTF…", ExportGltf),
            MenuItem::action("Export image…", ExportPng),
        ]),
        Menu::new("Edit").items([
            MenuItem::action("Undo", Undo),
            MenuItem::action("Redo", Redo),
        ]),
        Menu::new("Object").items([
            MenuItem::action("Apply scale", ApplyScale),
            MenuItem::action("Apply rotation and scale", ApplyRotationScale),
            MenuItem::action("Origin to geometry center", CenterOrigin),
        ]),
        Menu::new("Part").items([
            MenuItem::action("Box", AddPartBox),
            MenuItem::action("Cylinder", AddPartCylinder),
            MenuItem::action("Sphere", AddPartSphere),
            MenuItem::action("Extrude sketch", ExtrudeSketch),
            MenuItem::separator(),
            MenuItem::action("Join", CombineJoin),
            MenuItem::action("Cut", CombineCut),
            MenuItem::action("Intersect", CombineIntersect),
            MenuItem::separator(),
            MenuItem::action("Convert to part", ConvertToPart),
            MenuItem::action("Convert to mesh", ConvertToMesh),
        ]),
        Menu::new("Mesh").items([
            MenuItem::action("Bevel convex mesh edges…", BevelEdges),
            MenuItem::action("Triangulate faces", TriangulateFaces),
            MenuItem::separator(),
            MenuItem::action("Recalculate normals outside", RecalculateNormals),
            MenuItem::action("Flip normals", FlipNormals),
        ]),
        Menu::new("View").items([
            MenuItem::action("Frame all visible geometry", FrameAll),
            MenuItem::action("Selection measurements", Measurements),
            MenuItem::separator(),
            MenuItem::action("Commands", Commands),
            MenuItem::action("Color theme…", ColorTheme),
            MenuItem::action("Keyboard shortcuts", Help),
        ]),
    ]);
}

/// Product shortcuts follow Command on macOS and Control on Windows/Linux.
/// In the browser that is the visitor's OS, as GPUI reports it.
pub(crate) fn platform_shortcut(mac: &'static str, other: &'static str) -> &'static str {
    if platform::mac_shortcuts() {
        mac
    } else {
        other
    }
}

/// The key that applies a value, named as on the platform's keyboards.
pub(crate) fn return_key() -> &'static str {
    platform_shortcut("Return", "Enter")
}

/// How to end typing or adjusting a value, after what it is.
macro_rules! apply_hint {
    ($what:literal) => {
        crate::platform_shortcut(
            concat!($what, " · Return applies · Esc cancels"),
            concat!($what, " · Enter applies · Esc cancels"),
        )
    };
}
pub(crate) use apply_hint;

pub(crate) fn command_modifier(modifiers: gpui::Modifiers) -> bool {
    if platform::mac_shortcuts() {
        modifiers.platform
    } else {
        modifiers.control
    }
}

/// Whether the key for the second meaning of a pointer gesture is held: to
/// snap a transform, subtract from a box selection or carve with a brush. On
/// macOS that is ⌘, because GPUI turns a click with Ctrl held into a right
/// click there. Ctrl counts everywhere, as it does while drawing.
pub(crate) fn gesture_modifier(modifiers: gpui::Modifiers) -> bool {
    modifiers.control || modifiers.platform
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_shortcuts_use_the_platform_modifier() {
        let command = gpui::Modifiers {
            platform: true,
            ..Default::default()
        };
        let control = gpui::Modifiers {
            control: true,
            ..Default::default()
        };
        assert_eq!(command_modifier(command), cfg!(target_os = "macos"));
        assert_eq!(command_modifier(control), !cfg!(target_os = "macos"));
    }

    /// GPUI hands an action to these listeners while it holds the window, and
    /// then nothing in the menu bar did anything, nor did cmd-Q.
    #[gpui::test]
    fn the_menu_bar_reaches_the_window_that_hands_it_on(cx: &mut gpui::TestAppContext) {
        let f = test_studio::Fixture::new(cx);
        f.cx.update(|window, cx| {
            register_actions(window.window_handle().downcast().unwrap(), cx);
        });
        f.cx.dispatch_action(Commands);
        assert!(f.read(|s| s.palette_open));
        f.cx.dispatch_action(Commands);
        assert!(f.read(|s| !s.palette_open));
        f.cx.dispatch_action(Quit);
        assert!(f.cx.windows().is_empty());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn harnesses_keep_their_theme_inside_the_output_directory() {
        let smoke = Harness::Smoke("artifacts/smoke".into());
        let theme = |harness: Harness| harness.theme_path();
        assert_eq!(
            theme(smoke),
            Some("artifacts/smoke/preferences/color-theme".into())
        );
        let capture = Harness::Capture {
            output: "artifacts/ui".into(),
            scenarios: vec!["timeline".into()],
        };
        assert_eq!(
            theme(capture),
            Some("artifacts/ui/preferences/color-theme".into())
        );
        // The latency bench reads and writes no preferences at all.
        let latency = Harness::Latency {
            output: "artifacts/latency.json".into(),
            filter: vec![],
        };
        assert_eq!(theme(latency), None);
    }
}
