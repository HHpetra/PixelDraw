// The pure `BFP1` codec seam: encode / decode / `canvas_sha256`.
// All three entries have production callers (session-log hashing, export,
// `verify-log` decoding).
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
mod verify;

use std::ffi::OsStr;
use std::path::PathBuf;

use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::EnvFilter;

use crate::export::OutputDirConfig;
use crate::server::PixelDraw;

/// Usage text printed verbatim by `--help` / `-h`.
const USAGE: &str = "PixelDraw: stdio MCP pixel art server\n\nUsage: pixeldraw [--output-dir PATH]\n       pixeldraw verify-log <log-path> [--bfp <bfp-path>]\n\nDefault output: ./output relative to the working directory.\nExisting files are never overwritten.";

/// What the command line asks for, decided without touching the filesystem.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Serve {
        output_dir: Option<PathBuf>,
    },
    /// 离线校验一份会话日志（可选交叉核对成品 `.bfp`）。
    VerifyLog {
        log_path: PathBuf,
        bfp: Option<PathBuf>,
    },
}

/// What `main` runs once the command line is understood.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    Version,
    Serve {
        output_dir: OutputDirConfig,
    },
    /// 离线校验一份会话日志（可选交叉核对成品 `.bfp`）。
    VerifyLog {
        log_path: PathBuf,
        bfp: Option<PathBuf>,
    },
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
    // `verify-log` is a subcommand: it is recognized as the first argument
    // only, and everything after it belongs to its own parser.
    let first = args.next();
    if matches!(first.as_ref(), Some(arg) if arg.as_ref() == OsStr::new("verify-log")) {
        return parse_verify_args(args);
    }
    let mut args = first.into_iter().chain(args);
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

/// Parse the arguments after the `verify-log` subcommand.
///
/// The log path is the one required positional argument and `--bfp` consumes
/// the next argument verbatim — exactly like `--output-dir` does, so a later
/// `--bfp` wins over an earlier one and its value swallows even a `--help`.
/// `--help` / `--version` still short-circuit like the root parser. Every
/// rejection is a Chinese one-line reason plus the same usage hint.
fn parse_verify_args<I, S>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    const USAGE_HINT: &str = "用法：pixeldraw verify-log <log-path> [--bfp <bfp-path>]";
    let mut log_path: Option<PathBuf> = None;
    let mut bfp: Option<PathBuf> = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_ref();
        match arg.to_str() {
            Some("--bfp") => {
                let value = args.next().ok_or(format!(
                    "verify-log 的 --bfp 需要一个 .bfp 文件路径。\n{USAGE_HINT}"
                ))?;
                let value = value.as_ref();
                if value.is_empty() {
                    return Err(format!("verify-log 的 --bfp 需要非空路径。\n{USAGE_HINT}"));
                }
                bfp = Some(PathBuf::from(value));
            }
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version" | "-V") => return Ok(Command::Version),
            _ => {
                if arg.to_string_lossy().starts_with('-') {
                    return Err(format!(
                        "verify-log 不认识参数「{}」。\n{USAGE_HINT}",
                        arg.to_string_lossy()
                    ));
                }
                if log_path.is_some() {
                    return Err(format!(
                        "verify-log 只接受一个日志文件路径，多余的位置参数「{}」。\n{USAGE_HINT}",
                        arg.to_string_lossy()
                    ));
                }
                log_path = Some(PathBuf::from(arg));
            }
        }
    }
    let log_path = log_path.ok_or(format!("verify-log 需要一个日志文件路径。\n{USAGE_HINT}"))?;
    Ok(Command::VerifyLog { log_path, bfp })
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
        } => Action::Serve {
            output_dir: OutputDirConfig::Explicit(dir),
        },
        Command::Serve { output_dir: None } => Action::Serve {
            output_dir: OutputDirConfig::Default(current_dir()?.join("output")),
        },
        // `verify-log` 是纯只读校验，不碰工作目录 —— 与 `--help` /
        // `--version` / 显式 `--output-dir` 同级，`current_dir` 一次都不调用。
        Command::VerifyLog { log_path, bfp } => Action::VerifyLog { log_path, bfp },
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
            // instead of surfacing mid-call.
            palette::load_mard_221()?;

            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_env_filter(EnvFilter::from_default_env())
                .init();

            eprintln!("pixeldraw mcp ready");

            let service = PixelDraw::from_output_config(output_dir)
                .serve(stdio())
                .await?;
            service.waiting().await?;
        }
        // CLI 层只做文本输出与退出码，校验逻辑全在
        // [`verify::verify_log`] 里。
        Action::VerifyLog { log_path, bfp } => {
            match verify::verify_log(&log_path, bfp.as_deref()) {
                Ok(report) => {
                    for warning in &report.warnings {
                        println!("{warning}");
                    }
                    let mut text = format!(
                        "校验通过：重放 {} 步操作，每步 after_sha256 与最终 canvas_sha256 全部一致（canvas_sha256={}）。",
                        report.op_count, report.canvas_sha256
                    );
                    if report.bfp_checked {
                        text.push_str("\n.bfp 交叉核对一致：文件字节哈希与解码矩阵都与日志一致。");
                    }
                    println!("{text}");
                }
                Err(failure) => {
                    // 版本警告是「日志事实」，与校验结论无关：失败也必须先打印，
                    // 否则版本不一致的旧日志一失败就再也看不到版本提示。
                    for warning in &failure.warnings {
                        println!("{warning}");
                    }
                    eprintln!("{}", failure.message());
                    std::process::exit(1);
                }
            }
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
                    output_dir: OutputDirConfig::Explicit(explicit.clone()),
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
                output_dir: OutputDirConfig::Default(PathBuf::from(r"C:\work").join("output")),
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

    /// `verify-log` 子命令解析为独立的 [`Command::VerifyLog`] ——
    /// 日志路径是唯一必填的位置参数，`--bfp` 可选且消耗下一个参数作为 `.bfp`
    /// 路径；两个路径都逐字保留（不规范化），`--bfp` 后给覆盖先给，`--help` /
    /// `--version` 仍然随时短路（与根解析器一致）。
    #[test]
    fn verify_log_subcommand_parses_the_log_path_and_the_optional_bfp() {
        assert_eq!(
            parse_args(["verify-log", "session.bflog.jsonl"]).unwrap(),
            Command::VerifyLog {
                log_path: PathBuf::from("session.bflog.jsonl"),
                bfp: None,
            }
        );
        assert_eq!(
            parse_args([
                "verify-log",
                "session.bflog.jsonl.zst",
                "--bfp",
                "session.bfp"
            ])
            .unwrap(),
            Command::VerifyLog {
                log_path: PathBuf::from("session.bflog.jsonl.zst"),
                bfp: Some(PathBuf::from("session.bfp")),
            }
        );
        // 路径逐字保留；`--bfp` 在前也行（位置参数与选项可交错）。
        assert_eq!(
            parse_args([
                "verify-log",
                "--bfp",
                r".\logs\session.bfp",
                r"./logs/session.bflog.jsonl"
            ])
            .unwrap(),
            Command::VerifyLog {
                log_path: PathBuf::from(r"./logs/session.bflog.jsonl"),
                bfp: Some(PathBuf::from(r".\logs\session.bfp")),
            }
        );
        // 后给的 `--bfp` 覆盖先给的；`--help` 仍像根解析器一样随时短路。
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "--bfp", "x.bfp", "--bfp", "y.bfp"]).unwrap(),
            Command::VerifyLog {
                log_path: PathBuf::from("a.jsonl"),
                bfp: Some(PathBuf::from("y.bfp")),
            }
        );
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "--help"]).unwrap(),
            Command::Help
        );
    }

    /// `verify-log` 的参数错误 —— 缺日志路径、`--bfp` 缺值 / 空值、
    /// 未知选项与多余位置参数 —— 全部返回可读的中文原因加同一行用法提示；
    /// `--bfp` 的值照旧吞掉下一个参数（含 `--help`），与 `--output-dir` 的
    /// 既有怪癖一致。
    #[test]
    fn verify_log_argument_errors_carry_a_readable_usage_hint() {
        const HINT: &str = "\n用法：pixeldraw verify-log <log-path> [--bfp <bfp-path>]";
        assert_eq!(
            parse_args(["verify-log"]).unwrap_err(),
            format!("verify-log 需要一个日志文件路径。{HINT}")
        );
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "--bfp"]).unwrap_err(),
            format!("verify-log 的 --bfp 需要一个 .bfp 文件路径。{HINT}")
        );
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "--bfp", ""]).unwrap_err(),
            format!("verify-log 的 --bfp 需要非空路径。{HINT}")
        );
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "--wtf"]).unwrap_err(),
            format!("verify-log 不认识参数「--wtf」。{HINT}")
        );
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "b.jsonl"]).unwrap_err(),
            format!("verify-log 只接受一个日志文件路径，多余的位置参数「b.jsonl」。{HINT}")
        );
        // `--bfp` 的值吞掉下一个参数，哪怕那是 `--help`（`--output-dir` 同款）。
        assert_eq!(
            parse_args(["verify-log", "a.jsonl", "--bfp", "--help"]).unwrap(),
            Command::VerifyLog {
                log_path: PathBuf::from("a.jsonl"),
                bfp: Some(PathBuf::from("--help")),
            }
        );
    }

    /// `verify-log` 是纯只读校验，`resolve_action` 不读工作目录 ——
    /// 与 `--help` / `--version` / 显式 `--output-dir` 同级（spy 计数为 0），
    /// 不可读 cwd 下照样能跑。
    #[test]
    fn verify_log_resolves_without_reading_the_working_directory() {
        let reads = Cell::new(0usize);
        let spy = || {
            reads.set(reads.get() + 1);
            inaccessible()
        };
        let command = parse_args(["verify-log", "a.bflog.jsonl.zst", "--bfp", "a.bfp"])
            .expect("arguments parse");
        let action = resolve_action(command, spy).expect("verify-log never reads the cwd");
        assert_eq!(
            action,
            Action::VerifyLog {
                log_path: PathBuf::from("a.bflog.jsonl.zst"),
                bfp: Some(PathBuf::from("a.bfp")),
            }
        );
        assert_eq!(reads.get(), 0, "verify-log must not read the cwd");
    }

    /// The usage text printed by `--help` is frozen verbatim. adds the
    /// `verify-log` synopsis as one new line; the four existing text lines stay
    /// byte-identical (an explicit frozen-contract assertion update, nothing
    /// deleted or relaxed).
    #[test]
    fn usage_text_is_frozen() {
        assert_eq!(
            USAGE,
            "PixelDraw: stdio MCP pixel art server\n\nUsage: pixeldraw [--output-dir PATH]\n       pixeldraw verify-log <log-path> [--bfp <bfp-path>]\n\nDefault output: ./output relative to the working directory.\nExisting files are never overwritten."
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
