// The pure `BFP1` codec seam of #79 (T2): encode / decode / `canvas_sha256`.
// Its production callers land with the export and log tickets (T80 / T81 /
// T82), so today only the unit tests drive it.
#[allow(dead_code)]
mod bfp;
mod canvas;
mod export;
mod palette;
mod pattern;
mod pixel_font;
mod schema;
mod server;
mod session_log;
mod shapes;

use std::ffi::OsStr;
use std::path::PathBuf;

use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::EnvFilter;

use crate::server::PixelDraw;

/// Usage text printed verbatim by `--help` / `-h`.
const USAGE: &str = "PixelDraw: stdio MCP pixel art server\n\nUsage: pixeldraw [--output-dir PATH]\n\nDefault output: ./output relative to the working directory.\nExisting files are never overwritten.";

/// What the command line asks for, decided without touching the filesystem.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Serve { output_dir: Option<PathBuf> },
}

/// What `main` runs once the command line is understood.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    Version,
    Serve { output_dir: PathBuf },
}

/// Parse `argv` (the arguments after the program name) into a [`Command`].
///
/// Pure: no environment, filesystem or working-directory access happens here,
/// so `--help`, `--version` and an explicit `--output-dir` are fully decided
/// before [`resolve_action`] ever runs. `--output-dir` keeps the caller's path
/// verbatim (`PathBuf::from`, no normalization: a relative path stays
/// relative), the first `--help` / `--version` wins immediately, a later
/// `--output-dir` overwrites an earlier one, and everything else is the
/// familiar `Unknown argument: <arg>` rejection.
fn parse_args<I, S>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut args = args.into_iter();
    let mut output_dir: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        let arg = arg.as_ref();
        match arg.to_str() {
            Some("--output-dir") => {
                let value = args.next().ok_or("--output-dir requires a path")?;
                let value = value.as_ref();
                if value.is_empty() {
                    return Err("--output-dir requires a nonempty path".into());
                }
                output_dir = Some(PathBuf::from(value));
            }
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version" | "-V") => return Ok(Command::Version),
            _ => return Err(format!("Unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(Command::Serve { output_dir })
}

/// Finish a [`Command`] into the [`Action`] `main` runs.
///
/// `current_dir` is the only place the working directory is read, and it is
/// called **only** on the default-output branch: `--help`, `--version` and a
/// `--output-dir` the caller supplied never touch it, so they keep working
/// when the working directory is inaccessible. Only the bare `pixeldraw`
/// serve with no `--output-dir` still resolves `<cwd>/output` (and still fails
/// up front when the working directory cannot be read).
fn resolve_action(
    command: Command,
    current_dir: impl FnOnce() -> std::io::Result<PathBuf>,
) -> std::io::Result<Action> {
    Ok(match command {
        Command::Help => Action::Help,
        Command::Version => Action::Version,
        Command::Serve {
            output_dir: Some(dir),
        } => Action::Serve { output_dir: dir },
        Command::Serve { output_dir: None } => Action::Serve {
            output_dir: current_dir()?.join("output"),
        },
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match resolve_action(
        parse_args(std::env::args_os().skip(1))?,
        std::env::current_dir,
    )? {
        Action::Help => {
            println!("{USAGE}");
        }
        Action::Version => {
            println!("pixeldraw {}", env!("CARGO_PKG_VERSION"));
        }
        Action::Serve { output_dir } => {
            // The built-in color-card pack is validated before the server
            // starts: a broken pack refuses startup with its clear reason
            // instead of surfacing mid-call (#78 (T1)).
            palette::load_mard_221()?;

            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_env_filter(EnvFilter::from_default_env())
                .init();

            eprintln!("pixeldraw mcp ready");

            let service = PixelDraw::new(output_dir).serve(stdio()).await?;
            service.waiting().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::Cell;
    use std::io::ErrorKind;

    /// A `current_dir` stand-in for an inaccessible working directory.
    fn inaccessible() -> std::io::Result<PathBuf> {
        Err(std::io::Error::new(
            ErrorKind::NotFound,
            "simulated inaccessible working directory",
        ))
    }

    /// #43 / User Story 14: `--help`, `--version` and an explicit
    /// `--output-dir` never read the working directory — `resolve_action`
    /// calls `current_dir` only on the default-output branch. Driving all
    /// three paths with a failing `current_dir` (the inaccessible-working-
    /// directory case) still succeeds, and the spy proves the call never
    /// happened.
    #[test]
    fn help_version_and_an_explicit_output_dir_ignore_the_working_directory() {
        let reads = Cell::new(0usize);
        let spy = || {
            reads.set(reads.get() + 1);
            inaccessible()
        };
        let explicit = PathBuf::from(r"C:\explicit\output");
        let cases: [(&[&str], Action); 6] = [
            (&["--help"], Action::Help),
            (&["-h"], Action::Help),
            (&["--version"], Action::Version),
            (&["-V"], Action::Version),
            (
                &["--output-dir", r"C:\explicit\output"],
                Action::Serve {
                    output_dir: explicit.clone(),
                },
            ),
            // `--help` after an explicit directory still short-circuits.
            (
                &["--output-dir", r"C:\explicit\output", "--help"],
                Action::Help,
            ),
        ];
        for (argv, expected) in cases {
            let command = parse_args(argv).expect("arguments parse");
            let action =
                resolve_action(command, spy).expect("no working directory read for this path");
            assert_eq!(action, expected, "{argv:?}");
        }
        assert_eq!(reads.get(), 0, "only the default branch may read the cwd");
    }

    /// The default branch is the single call site of `current_dir`: no
    /// `--output-dir` resolves `<cwd>/output`, reading the working directory
    /// exactly once.
    #[test]
    fn only_the_default_output_branch_reads_the_working_directory() {
        let reads = Cell::new(0usize);
        let command = parse_args(Vec::<&str>::new()).expect("no arguments");
        assert_eq!(command, Command::Serve { output_dir: None });
        let action = resolve_action(command, || {
            reads.set(reads.get() + 1);
            Ok(PathBuf::from(r"C:\work"))
        })
        .expect("working directory readable");
        assert_eq!(reads.get(), 1);
        assert_eq!(
            action,
            Action::Serve {
                output_dir: PathBuf::from(r"C:\work").join("output"),
            }
        );
    }

    /// Serving without `--output-dir` still reports an unreadable working
    /// directory (unchanged behavior) instead of silently picking a path.
    #[test]
    fn the_default_output_branch_reports_an_unreadable_working_directory() {
        let command = parse_args(Vec::<&str>::new()).expect("no arguments");
        let err = resolve_action(command, inaccessible).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }

    /// The CLI contract is frozen: the two `--output-dir` messages, the
    /// unknown-argument message, verbatim path passthrough (no
    /// normalization), the "flag value wins over a later `--help`" quirk and
    /// last-`--output-dir`-wins.
    #[test]
    fn parse_args_preserves_the_existing_cli_contract() {
        assert_eq!(
            parse_args(["--output-dir"]).unwrap_err(),
            "--output-dir requires a path"
        );
        assert_eq!(
            parse_args(["--output-dir", ""]).unwrap_err(),
            "--output-dir requires a nonempty path"
        );
        assert_eq!(
            parse_args(["--bogus"]).unwrap_err(),
            "Unknown argument: --bogus"
        );
        assert_eq!(
            parse_args(["positional"]).unwrap_err(),
            "Unknown argument: positional"
        );

        // A relative path is kept exactly as typed, never normalized.
        assert_eq!(
            parse_args(["--output-dir", "./rel/out"]).unwrap(),
            Command::Serve {
                output_dir: Some(PathBuf::from("./rel/out")),
            }
        );
        assert_eq!(
            parse_args(["--output-dir", "rel/out"])
                .unwrap()
                .unwrap_dir(),
            PathBuf::from("rel/out")
        );

        // `--output-dir` consumes the next argument as its value, even `--help`.
        assert_eq!(
            parse_args(["--output-dir", "--help"]).unwrap(),
            Command::Serve {
                output_dir: Some(PathBuf::from("--help")),
            }
        );
        // A later `--output-dir` replaces an earlier one; the default stays None.
        assert_eq!(
            parse_args(["--output-dir", "a", "--output-dir", "b"]).unwrap(),
            Command::Serve {
                output_dir: Some(PathBuf::from("b")),
            }
        );
    }

    /// The usage text printed by `--help` is frozen verbatim.
    #[test]
    fn usage_text_is_frozen() {
        assert_eq!(
            USAGE,
            "PixelDraw: stdio MCP pixel art server\n\nUsage: pixeldraw [--output-dir PATH]\n\nDefault output: ./output relative to the working directory.\nExisting files are never overwritten."
        );
    }

    impl Command {
        /// Test-only accessor for the explicit directory of a `Serve`.
        fn unwrap_dir(self) -> PathBuf {
            match self {
                Command::Serve {
                    output_dir: Some(dir),
                } => dir,
                other => panic!("expected Serve with a directory, got {other:?}"),
            }
        }
    }
}
