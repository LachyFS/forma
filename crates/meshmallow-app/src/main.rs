mod app;
mod cad;
mod cad_tools;
mod capture;
mod code_editor;
mod exchange;
mod mesh_commands;
mod modelling;
mod render_worker;
mod shading_pie;
mod sketch;
mod smoke;
mod startup;
mod text_entry;
mod theme;
mod timeline;
#[cfg(target_os = "macos")]
mod trackpad;
mod transform;
mod ui;
mod updater;
mod viewport;

use anyhow::{Context as _, Result};
use app::{Command, Studio};
use meshmallow_render::Backend;
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, Menu, MenuItem, WindowBounds, WindowOptions,
    actions, px, size,
};

actions!(
    meshmallow,
    [
        NewProject,
        OpenProject,
        SaveProject,
        SaveProjectAs,
        ImportObj,
        ExportObj,
        ImportStl,
        ExportStl,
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

const USAGE: &str = "Meshmallow — 3D modelling and GPU rendering\n\nUsage: meshmallow [--open PROJECT] [--renderer BACKEND] [--smoke-test [DIRECTORY]]\n             [--ui-capture DIRECTORY [SCENARIO...]]\n\nBackends: auto, wgpu, native-metal, metal, dx12, vulkan\n  auto          wgpu: Metal on macOS, DX12 on Windows, Vulkan on Linux\n  wgpu          wgpu using the platform's default GPU backend\n  native-metal  Legacy native Metal renderer (macOS; no new features)\n  metal         wgpu Metal (macOS)\n  dx12          wgpu DirectX 12 (Windows)\n  vulkan        wgpu Vulkan (Windows/Linux)\n\nMESHMALLOW_RENDERER sets the default backend; --renderer overrides it.\n";

#[derive(Debug)]
struct LaunchOptions {
    backend: Backend,
    smoke_output: Option<std::path::PathBuf>,
    capture: Option<(std::path::PathBuf, Vec<String>)>,
    help: bool,
    project: Option<std::path::PathBuf>,
}

impl LaunchOptions {
    fn parse(args: impl IntoIterator<Item = String>, environment: Option<&str>) -> Result<Self> {
        let mut args = args.into_iter().peekable();
        let mut backend = None;
        let mut smoke_output = None;
        let mut capture = None;
        let mut help = false;
        let mut project = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--renderer" => {
                    let value = args.next().context("--renderer requires a backend name")?;
                    backend = Some(value.parse().context("invalid --renderer backend")?);
                }
                "--smoke-test" => {
                    smoke_output = Some(if args.peek().is_some_and(|arg| !arg.starts_with('-')) {
                        args.next().unwrap().into()
                    } else {
                        "artifacts/native-smoke".into()
                    });
                }
                "--ui-capture" => {
                    let directory = args
                        .next()
                        .context("--ui-capture requires an output directory")?;
                    let mut scenarios = Vec::new();
                    while args.peek().is_some_and(|arg| !arg.starts_with('-')) {
                        scenarios.push(args.next().unwrap());
                    }
                    capture = Some((directory.into(), scenarios));
                }
                "--help" | "-h" => help = true,
                "--open" => {
                    project = Some(
                        args.next()
                            .context("--open requires a project path")?
                            .into(),
                    )
                }
                _ if arg.starts_with("--renderer=") => {
                    backend = Some(
                        arg["--renderer=".len()..]
                            .parse()
                            .context("invalid --renderer backend")?,
                    );
                }
                _ => anyhow::bail!("unknown argument {arg:?}; use --help for available options"),
            }
        }
        let backend = match backend {
            Some(backend) => backend,
            None if help => Backend::Auto,
            None => match environment {
                Some(value) => value.parse().context("invalid MESHMALLOW_RENDERER backend")?,
                None => Backend::Auto,
            },
        };
        Ok(Self {
            backend,
            smoke_output,
            capture,
            help,
            project,
        })
    }
}

/// Product shortcuts follow Command on macOS and Control on Windows/Linux.
pub(crate) fn platform_shortcut(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

pub(crate) fn command_modifier(modifiers: gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

fn main() -> Result<()> {
    // The CAD worker is this executable in a child process; it must not
    // start the updater or a window.
    if std::env::args().nth(1).as_deref() == Some("--cad-worker") {
        meshmallow_cad::worker::serve_stdio();
    }
    meshmallow_update::startup();
    let environment = std::env::var("MESHMALLOW_RENDERER").ok();
    let options = LaunchOptions::parse(std::env::args().skip(1), environment.as_deref())?;
    if options.help {
        print!("{USAGE}");
        return Ok(());
    }
    let smoke_output = options.smoke_output;
    let capture = options.capture;
    let unattended = smoke_output.is_some() || capture.is_some();
    let backend = options.backend;
    let project = options.project;
    Application::new()
        .with_assets(ui::Assets)
        .run(move |cx: &mut App| {
            ui::register_fonts(cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            // Smoke tests use an isolated preference file and never change the user's theme.
            let theme_path = smoke_output
                .as_ref()
                .or(capture.as_ref().map(|(output, _)| output))
                .map(|output| output.join("preferences/color-theme"))
                .or_else(theme::preference_path);
            let bounds = Bounds::centered(None, size(px(1512.), px(960.)), cx);
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        focus: !unattended,
                        window_min_size: Some(size(px(1000.), px(650.))),
                        titlebar: Some(gpui::TitlebarOptions {
                            title: Some("Meshmallow".into()),
                            appears_transparent: true,
                            // Center the 12-pixel macOS controls in our 40-pixel title bar.
                            traffic_light_position: Some(gpui::point(px(14.), px(14.))),
                        }),
                        ..Default::default()
                    },
                    |window, cx| cx.new(|cx| Studio::new(backend, theme_path, window, cx)),
                )
                .expect("could not open Meshmallow window");
            // Leave the GPU driver before its exit-time teardown runs.
            cx.on_app_quit(move |cx| {
                let _ = window.update(cx, |s, _, _| {
                    s.shutdown_renderer();
                    s.shutdown_cad();
                });
                async {}
            })
            .detach();
            macro_rules! register {
                ($action:ty, $command:expr) => {
                    cx.on_action(move |_: &$action, cx| {
                        let _ = window.update(cx, |s, w, cx| s.execute($command, w, cx));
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
                use meshmallow_core::FeatureOperation;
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
                let _ = window.update(cx, |s, w, cx| {
                    if s.should_close(w, cx) {
                        w.remove_window();
                    }
                });
            });
            cx.bind_keys([
                KeyBinding::new(platform_shortcut("cmd-q", "ctrl-q"), Quit, None),
                KeyBinding::new(platform_shortcut("cmd-w", "ctrl-w"), Quit, None),
            ]);
            cx.set_menus(vec![
                Menu {
                    name: "Meshmallow".into(),
                    items: vec![
                        MenuItem::action("Keyboard shortcuts", Help),
                        MenuItem::action("Check for updates…", CheckForUpdates),
                        MenuItem::separator(),
                        MenuItem::action("Quit Meshmallow", Quit),
                    ],
                },
                Menu {
                    name: "File".into(),
                    items: vec![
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
                        MenuItem::action("Export image…", ExportPng),
                    ],
                },
                Menu {
                    name: "Edit".into(),
                    items: vec![
                        MenuItem::action("Undo", Undo),
                        MenuItem::action("Redo", Redo),
                    ],
                },
                Menu {
                    name: "Object".into(),
                    items: vec![
                        MenuItem::action("Apply scale", ApplyScale),
                        MenuItem::action("Apply rotation and scale", ApplyRotationScale),
                        MenuItem::action("Origin to geometry center", CenterOrigin),
                    ],
                },
                Menu {
                    name: "Part".into(),
                    items: vec![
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
                    ],
                },
                Menu {
                    name: "Mesh".into(),
                    items: vec![
                        MenuItem::action("Bevel convex mesh edges…", BevelEdges),
                        MenuItem::action("Triangulate faces", TriangulateFaces),
                        MenuItem::separator(),
                        MenuItem::action("Recalculate normals outside", RecalculateNormals),
                        MenuItem::action("Flip normals", FlipNormals),
                    ],
                },
                Menu {
                    name: "View".into(),
                    items: vec![
                        MenuItem::action("Frame all visible geometry", FrameAll),
                        MenuItem::action("Selection measurements", Measurements),
                        MenuItem::separator(),
                        MenuItem::action("Commands", Commands),
                        MenuItem::action("Color theme…", ColorTheme),
                        MenuItem::action("Keyboard shortcuts", Help),
                    ],
                },
            ]);
            if let Some(output) = smoke_output {
                smoke::start(window, output, cx);
            } else if let Some((output, scenarios)) = capture {
                capture::start(window, output, scenarios, cx);
            } else {
                let _ = window.update(cx, |s, _, cx| {
                    if let Some(path) = project {
                        s.open_from(path, false, cx);
                    }
                });
                cx.activate(true);
            }
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str], environment: Option<&str>) -> Result<LaunchOptions> {
        LaunchOptions::parse(args.iter().map(|arg| (*arg).to_owned()), environment)
    }

    #[test]
    fn renderer_cli_overrides_environment_and_smoke_flags_do_not_become_paths() {
        let parsed = options(&["--smoke-test", "--renderer", "wgpu"], Some("invalid")).unwrap();
        assert_eq!(parsed.backend, Backend::Wgpu);
        assert_eq!(
            parsed.smoke_output.unwrap(),
            std::path::PathBuf::from("artifacts/native-smoke")
        );
        let parsed = options(
            &["--renderer=vulkan", "--smoke-test", "artifacts/linux"],
            None,
        )
        .unwrap();
        assert_eq!(parsed.backend, Backend::Vulkan);
        assert_eq!(
            parsed.smoke_output.unwrap(),
            std::path::PathBuf::from("artifacts/linux")
        );
        assert_eq!(options(&[], Some("dx12")).unwrap().backend, Backend::Dx12);
        assert_eq!(options(&[], None).unwrap().backend, Backend::Auto);
    }

    #[test]
    fn invalid_backends_and_unknown_arguments_report_errors_before_opening_a_window() {
        assert!(options(&["--renderer"], None).is_err());
        assert!(options(&["--renderer", "bogus"], None).is_err());
        assert!(options(&[], Some("bogus")).is_err());
        assert!(options(&["--unknown"], None).is_err());
        assert!(options(&["--help"], Some("bogus")).unwrap().help);
        assert!(options(&["--open"], None).is_err());
        assert_eq!(
            options(
                &[
                    "--open",
                    "project with spaces.mallow",
                    "--renderer",
                    "vulkan"
                ],
                None
            )
            .unwrap()
            .project,
            Some(std::path::PathBuf::from("project with spaces.mallow"))
        );
    }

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
}
