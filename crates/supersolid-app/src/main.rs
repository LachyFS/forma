//! The native `supersolid` executable: the command line, the CAD worker and
//! updater entry points, and the GPUI platform around
//! [`supersolid::run_studio`]. Browser builds start the studio from their own
//! crate instead.

#[cfg(not(target_family = "wasm"))]
use anyhow::{Context as _, Result};
#[cfg(not(target_family = "wasm"))]
use supersolid::{Backend, Harness, StudioOptions};

#[cfg(not(target_family = "wasm"))]
const USAGE: &str = "Supersolid: 3D modelling and GPU rendering\n\nUsage: supersolid [PROJECT] [--open PROJECT] [--renderer BACKEND] [--smoke-test [DIRECTORY]]\n             [--ui-capture DIRECTORY [SCENARIO...]]\n\nBackends: auto, wgpu, native-metal, metal, dx12, vulkan\n  auto          wgpu: Metal on macOS, DX12 on Windows, Vulkan on Linux\n  wgpu          wgpu using the platform's default GPU backend\n  native-metal  Legacy native Metal renderer (macOS; no new features)\n  metal         wgpu Metal (macOS)\n  dx12          wgpu DirectX 12 (Windows)\n  vulkan        wgpu Vulkan (Windows/Linux)\n\nSUPERSOLID_RENDERER sets the default backend; --renderer overrides it.\n";

#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct LaunchOptions {
    backend: Backend,
    harness: Option<Harness>,
    help: bool,
    project: Option<std::path::PathBuf>,
}

#[cfg(not(target_family = "wasm"))]
impl LaunchOptions {
    fn parse(args: impl IntoIterator<Item = String>, environment: Option<&str>) -> Result<Self> {
        let mut args = args.into_iter().peekable();
        let mut backend = None;
        let mut harness = None;
        let mut help = false;
        let mut project = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--renderer" => {
                    let value = args.next().context("--renderer requires a backend name")?;
                    backend = Some(value.parse().context("invalid --renderer backend")?);
                }
                "--smoke-test" => {
                    harness = Some(Harness::Smoke(
                        if args.peek().is_some_and(|arg| !arg.starts_with('-')) {
                            args.next().unwrap().into()
                        } else {
                            "artifacts/native-smoke".into()
                        },
                    ));
                }
                "--ui-capture" => {
                    let output = args
                        .next()
                        .context("--ui-capture requires an output directory")?
                        .into();
                    let mut scenarios = Vec::new();
                    while args.peek().is_some_and(|arg| !arg.starts_with('-')) {
                        scenarios.push(args.next().unwrap());
                    }
                    harness = Some(Harness::Capture { output, scenarios });
                }
                // A developer tool, left out of --help; see docs/PERFORMANCE.md.
                "--latency-bench" => {
                    let output = args
                        .next()
                        .context("--latency-bench requires an output file")?
                        .into();
                    let mut filter = Vec::new();
                    while args.peek().is_some_and(|arg| !arg.starts_with('-')) {
                        filter.push(args.next().unwrap());
                    }
                    harness = Some(Harness::Latency { output, filter });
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
                // File managers pass the file to open on its own.
                _ if project.is_none() && !arg.starts_with('-') && !arg.is_empty() => {
                    project = Some(arg.into());
                }
                _ => anyhow::bail!("unknown argument {arg:?}; use --help for available options"),
            }
        }
        let backend = match backend {
            Some(backend) => backend,
            None if help => Backend::Auto,
            None => match environment {
                Some(value) => value
                    .parse()
                    .context("invalid SUPERSOLID_RENDERER backend")?,
                None => Backend::Auto,
            },
        };
        Ok(Self {
            backend,
            harness,
            help,
            project,
        })
    }
}

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<()> {
    // The CAD worker is this executable in a child process; it must not
    // start the updater or a window.
    if std::env::args().nth(1).as_deref() == Some("--cad-worker") {
        supersolid_cad::worker::serve_stdio();
    }
    supersolid_update::startup();
    let environment = std::env::var("SUPERSOLID_RENDERER").ok();
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    // A developer tool, left out of --help; see docs/DRIVING.md.
    #[cfg(target_os = "macos")]
    let drive = supersolid::DriveOptions::take(&mut arguments)?;
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut options = LaunchOptions::parse(arguments, environment.as_deref())?;
    if options.help {
        print!("{USAGE}");
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if let Some(drive) = drive {
        drive.prepare()?;
        options.harness = Some(Harness::Drive(drive));
    }
    let options = StudioOptions {
        backend: options.backend,
        project: options.project,
        harness: options.harness,
        ..Default::default()
    };
    supersolid::guard_system_quit();
    gpui_platform::application()
        .with_assets(supersolid::Assets)
        .run(move |cx| supersolid::run_studio(cx, options));
    Ok(())
}

/// The browser starts the studio from its own crate through
/// `supersolid::run_studio`; this binary has nothing to do there.
#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(all(test, not(target_family = "wasm")))]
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
            parsed.harness.unwrap(),
            Harness::Smoke("artifacts/native-smoke".into())
        );
        let parsed = options(
            &["--renderer=vulkan", "--smoke-test", "artifacts/linux"],
            None,
        )
        .unwrap();
        assert_eq!(parsed.backend, Backend::Vulkan);
        assert_eq!(
            parsed.harness.unwrap(),
            Harness::Smoke("artifacts/linux".into())
        );
        assert_eq!(options(&[], Some("dx12")).unwrap().backend, Backend::Dx12);
        assert_eq!(options(&[], None).unwrap().backend, Backend::Auto);
    }

    #[test]
    fn ui_capture_takes_a_directory_and_optional_scenarios() {
        assert_eq!(
            options(&["--ui-capture", "out", "timeline", "draw"], None)
                .unwrap()
                .harness
                .unwrap(),
            Harness::Capture {
                output: "out".into(),
                scenarios: vec!["timeline".into(), "draw".into()],
            }
        );
        assert!(options(&["--ui-capture"], None).is_err());
    }

    #[test]
    fn latency_bench_takes_a_file_and_optional_filters() {
        assert_eq!(
            options(&["--latency-bench", "out.json", "orbit"], None)
                .unwrap()
                .harness
                .unwrap(),
            Harness::Latency {
                output: "out.json".into(),
                filter: vec!["orbit".into()],
            }
        );
        assert!(options(&["--latency-bench"], None).is_err());
    }

    #[test]
    fn a_file_on_its_own_is_the_project_to_open() {
        for path in ["part.supersolid", "/home/me/my parts/plate.step"] {
            let parsed = options(&[path], None).unwrap();
            assert_eq!(parsed.project, Some(std::path::PathBuf::from(path)));
        }
        let parsed = options(&["--renderer", "vulkan", "part.supersolid"], None).unwrap();
        assert_eq!(parsed.project, Some("part.supersolid".into()));
    }

    #[test]
    fn invalid_backends_and_unknown_arguments_report_errors_before_opening_a_window() {
        assert!(options(&["--renderer"], None).is_err());
        assert!(options(&["--renderer", "bogus"], None).is_err());
        assert!(options(&[], Some("bogus")).is_err());
        assert!(options(&["--unknown"], None).is_err());
        assert!(options(&["--help"], Some("bogus")).unwrap().help);
        assert!(options(&["--open"], None).is_err());
        assert!(options(&["one.supersolid", "two.supersolid"], None).is_err());
        assert_eq!(
            options(
                &[
                    "--open",
                    "project with spaces.supersolid",
                    "--renderer",
                    "vulkan"
                ],
                None
            )
            .unwrap()
            .project,
            Some(std::path::PathBuf::from("project with spaces.supersolid"))
        );
    }
}
