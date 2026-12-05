use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(10);
/// Xiaohongshu's export limit from the pattern-sheet spec: both sides of an
/// exported sheet must stay at or below this many pixels.
const SHEET_CAP: u32 = 2048;

struct Process {
    child: Child,
    stdout: Receiver<io::Result<String>>,
}

impl Process {
    fn spawn(cwd: &Path, args: &[&std::ffi::OsStr]) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_pixeldraw"))
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn pixeldraw");
        let (sender, stdout) = mpsc::channel();
        // Install the guard before any further operation can panic.
        let mut process = Self { child, stdout };
        let pipe = process.child.stdout.take().expect("stdout pipe");
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        process
    }

    fn send(&mut self, message: Value) {
        let stdin = self.child.stdin.as_mut().expect("stdin pipe");
        serde_json::to_writer(&mut *stdin, &message).expect("write JSON-RPC");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush JSON-RPC");
    }

    fn exchange(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let line = self
                .stdout
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("JSON-RPC response timed out or stdout closed")
                .expect("read stdout");
            let response: Value = serde_json::from_str(&line).expect("stdout must be JSON-RPC");
            assert_eq!(response["jsonrpc"], "2.0", "{response}");
            if response.get("id").is_none() && response["method"].is_string() {
                continue;
            }
            assert_eq!(response["id"], id, "{response}");
            return response;
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        let response = self.exchange(id, method, params);
        assert!(response.get("error").is_none(), "{response}");
        response.get("result").expect("JSON-RPC result").clone()
    }

    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll child") {
                return status;
            }
            assert!(Instant::now() < deadline, "pixeldraw did not exit in time");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn tool_png(result: &Value) -> Vec<u8> {
    assert_ne!(result["isError"], true, "{result}");
    let images: Vec<_> = result["content"]
        .as_array()
        .expect("tool content")
        .iter()
        .filter(|block| block["type"] == "image")
        .collect();
    assert_eq!(images.len(), 1, "{result}");
    let png = STANDARD
        .decode(images[0]["data"].as_str().expect("base64 image"))
        .expect("valid base64");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    png
}

fn response_png(result: &Value) -> Vec<u8> {
    assert!(
        result["content"]
            .as_array()
            .expect("tool content")
            .iter()
            .any(|block| block["type"] == "text")
    );
    assert_eq!(
        result["content"]
            .as_array()
            .expect("tool content")
            .iter()
            .find(|block| block["type"] == "image")
            .expect("image")["mimeType"],
        "image/png"
    );
    let png = tool_png(result);
    let image =
        image::load_from_memory_with_format(&png, image::ImageFormat::Png).expect("valid PNG");
    assert_eq!((image.width(), image.height()), (64, 64));
    png
}

#[test]
fn stdio_draws_and_saves_outside_the_working_directory() {
    let output = tempfile::tempdir().expect("output directory");
    let cwd = tempfile::tempdir().expect("separate working directory");
    assert_ne!(output.path(), cwd.path());
    let mut process = Process::spawn(
        cwd.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );

    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "pixeldraw-integration-test", "version": "1.0.0"}
        }),
    );
    assert_eq!(initialized["protocolVersion"], "2024-11-05");
    assert_eq!(initialized["serverInfo"]["name"], "pixeldraw");
    assert!(initialized["capabilities"]["tools"].is_object());
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let listed = process.request(2, "tools/list", json!({}));
    let mut names: Vec<_> = listed["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "create_canvas",
            "draw_batch",
            "list_colors",
            "match_colors",
            "save_image",
            "undo"
        ]
    );

    let created = process.request(
        3,
        "tools/call",
        json!({
            "name": "create_canvas", "arguments": {"width": 8, "height": 8, "palette": "221", "preview": "pixel"}
        }),
    );
    let blank = image::load_from_memory(&response_png(&created))
        .unwrap()
        .to_rgb8();
    assert!(blank.pixels().all(|pixel| pixel.0 == [254, 255, 255]));

    let drawn = process.request(
        4,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [{"type": "pixels", "pixels": "0 0 C4\n4 0 A4\n0 4 B5\n4 4 F5", "brush": 4}]}
        }),
    );
    let painted_png = response_png(&drawn);
    let painted = image::load_from_memory(&painted_png).unwrap().to_rgb8();
    let colors = [
        [0x41, 0xCC, 0xFF],
        [0xFB, 0xED, 0x56],
        [0x35, 0xE3, 0x52],
        [0xE7, 0x00, 0x2F],
    ];
    for (x, y, pixel) in painted.enumerate_pixels() {
        assert_eq!(
            pixel.0,
            colors[((y / 32) * 2 + x / 32) as usize],
            "at {x},{y}"
        );
    }

    let saved = process.request(
        5,
        "tools/call",
        // #81 (T4): the default `output` moved to `bfp`; this test pins the
        // pixel-art PNG landing in `--output-dir`, so it names the mode.
        json!({
            "name": "save_image", "arguments": {"filename": "first-icon.png", "output": "pixel"}
        }),
    );
    let saved_png = response_png(&saved);
    assert_eq!(saved_png, painted_png);
    let path = output.path().join("first-icon.png");
    assert_eq!(
        std::fs::read(&path).expect("saved PNG in configured output"),
        saved_png
    );
    assert!(saved["content"].as_array().unwrap().iter().any(|block| {
        block["text"]
            .as_str()
            .is_some_and(|text| text.contains(path.to_str().unwrap()))
    }));
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0);
}

#[test]
fn cli_help_and_unknown_argument_exit_without_a_handshake() {
    let cwd = tempfile::tempdir().expect("working directory");
    let mut help = Process::spawn(cwd.path(), &[std::ffi::OsStr::new("--help")]);
    let first_line = help
        .stdout
        .recv_timeout(TIMEOUT)
        .expect("help stdout timed out or closed")
        .expect("read help");
    assert!(first_line.contains("PixelDraw"), "{first_line}");
    assert!(help.wait().success());

    let mut unknown = Process::spawn(cwd.path(), &[std::ffi::OsStr::new("--unknown-test-option")]);
    assert!(!unknown.wait().success());
}

/// #82 (T5)：`pixeldraw verify-log` 的 CLI 边界 —— 真实导出的 bfp 三件套重放
/// 通过（退出码 0），正文被改一个字节后非 0 退出并报正文哈希与期望 / 实际值；
/// 缺日志路径、未知选项、`--bfp` 缺值与日志缺失都非 0 退出，参数错误带可读
/// 用法提示。
#[test]
fn verify_log_cli_replays_an_exported_trio_and_exits_nonzero_on_tampering() {
    let output = tempfile::tempdir().expect("output directory");
    let cwd = tempfile::tempdir().expect("separate working directory");
    let mut process = Process::spawn(
        cwd.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "verify-log-test", "version": "1.0.0"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":2,"height":2,"ops":[{"type":"pixels","pixels":"0 0 正红"}],"preview":"none"}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{
            "ops":[{"type":"pixels","pixels":"1 1 纯黑"}],"preview":"none"}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let undone = process.request(
        4,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":1}}),
    );
    assert_ne!(undone["isError"], true, "{undone}");
    // `output` 省略走默认 bfp 三件套（线上的真实默认值路径）。
    let saved = process.request(
        5,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"session","return_preview":"none"}}),
    );
    assert_ne!(saved["isError"], true, "{saved}");

    let binary = env!("CARGO_BIN_EXE_pixeldraw");
    let zst = output.path().join("session.bflog.jsonl.zst");
    let bfp = output.path().join("session.bfp");

    // 三件套 + `--bfp` 全对：退出码 0，stdout 报校验通过。
    let pass = std::process::Command::new(binary)
        .args([
            "verify-log",
            zst.to_str().unwrap(),
            "--bfp",
            bfp.to_str().unwrap(),
        ])
        .output()
        .expect("run verify-log");
    assert!(
        pass.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&pass.stderr)
    );
    assert!(
        String::from_utf8_lossy(&pass.stdout).contains("校验通过"),
        "{}",
        String::from_utf8_lossy(&pass.stdout)
    );

    // 正文改一个字节（header 的时间年份首位）：非 0 退出 + 期望 / 实际哈希。
    let mut body = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
    let marker = b"\"created_at_utc\":\"";
    let at = body
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("header 时间字段")
        + marker.len();
    assert_eq!(body[at], b'2', "年份首位应为 2");
    body[at] = b'1';
    let tampered = output.path().join("tampered.bflog.jsonl");
    std::fs::write(&tampered, &body).unwrap();
    let fail = std::process::Command::new(binary)
        .args(["verify-log", tampered.to_str().unwrap()])
        .output()
        .expect("run verify-log");
    assert!(!fail.status.success());
    let stderr = String::from_utf8_lossy(&fail.stderr);
    assert!(stderr.contains("正文哈希不符"), "{stderr}");
    assert!(
        stderr.contains("期望") && stderr.contains("实际"),
        "{stderr}"
    );

    // 版本不一致 + 正文被改：版本警告仍要打印（stdout），错误照旧进 stderr、
    // 退出码 1 —— 校验失败不能把版本提示一起丢掉。
    let mut versioned = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
    let marker = b"\"pixeldraw_version\":\"";
    let at = versioned
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("header 版本字段")
        + marker.len();
    let current = env!("CARGO_PKG_VERSION").as_bytes();
    assert_eq!(&versioned[at..at + current.len()], current);
    versioned[at..at + current.len()].copy_from_slice(b"9.9.9");
    let versioned_path = output.path().join("version-mismatch.bflog.jsonl");
    std::fs::write(&versioned_path, &versioned).unwrap();
    let failed = std::process::Command::new(binary)
        .args(["verify-log", versioned_path.to_str().unwrap()])
        .output()
        .expect("run verify-log");
    assert!(!failed.status.success(), "版本不一致 + 篡改必须退出非 0");
    let stdout = String::from_utf8_lossy(&failed.stdout);
    assert!(
        stdout.contains("版本警告") && stdout.contains("9.9.9"),
        "失败时也必须打印版本警告：{stdout}"
    );
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("正文哈希不符"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );

    // 参数错误：非 0 退出 + 同一行用法提示。
    for args in [
        vec!["verify-log"],
        vec!["verify-log", "a.jsonl", "--bfp"],
        vec!["verify-log", "a.jsonl", "--wtf"],
    ] {
        let bad = std::process::Command::new(binary)
            .args(&args)
            .output()
            .expect("run verify-log");
        assert!(!bad.status.success(), "{args:?}");
        let out = format!(
            "{}{}",
            String::from_utf8_lossy(&bad.stdout),
            String::from_utf8_lossy(&bad.stderr)
        );
        assert!(
            out.contains("用法：pixeldraw verify-log <log-path> [--bfp <bfp-path>]"),
            "{args:?} → {out}"
        );
    }

    // 日志缺失：非 0 退出 + 点名路径。
    let missing = std::process::Command::new(binary)
        .args([
            "verify-log",
            output.path().join("nope.jsonl").to_str().unwrap(),
        ])
        .output()
        .expect("run verify-log");
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("无法读取日志文件"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
}

#[test]
fn stdio_exports_both_with_empty_background_and_clear() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"export-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let schema = process.request(2, "tools/list", json!({}));
    let save = schema["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "save_image")
        .unwrap();
    let output_property = &save["inputSchema"]["properties"]["output"];
    // #81 (T4): the enum grew `bfp` / `all` and the default moved to `bfp`.
    assert_eq!(output_property["default"], "bfp", "{output_property}");
    let reference = output_property["$ref"].as_str().unwrap();
    let output_schema = save["inputSchema"]
        .pointer(reference.trim_start_matches('#'))
        .unwrap();
    assert_eq!(
        output_schema["enum"],
        json!(["bfp", "pixel", "pattern", "both", "all"])
    );
    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"background":"empty","preview":"pixel"}}),
    );
    let blank = image::load_from_memory(&response_png(&created))
        .unwrap()
        .to_rgba8();
    assert!(blank.pixels().all(|p| p.0[3] == 0));
    process.request(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[{"type":"pixels","pixels":"0 0 H2 1 0 H7 2 0 A1 2 0 -"}]}}),
    );
    let saved = process.request(
        5,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"test","output":"both","return_preview":"all"}}),
    );
    assert_ne!(saved["isError"], true);
    let images: Vec<_> = saved["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["type"] == "image")
        .collect();
    assert_eq!(images.len(), 2);
    for (block, name) in images.iter().zip(["test.png", "test-pattern.png"]) {
        assert_eq!(
            std::fs::read(output.path().join(name)).unwrap(),
            STANDARD.decode(block["data"].as_str().unwrap()).unwrap()
        );
    }
    let pixels = image::open(output.path().join("test.png"))
        .unwrap()
        .to_rgba8();
    assert_eq!(pixels.get_pixel(0, 0).0, [254, 255, 255, 255]);
    assert_eq!(pixels.get_pixel(8, 0).0, [0, 0, 0, 255]);
    assert_eq!(pixels.get_pixel(16, 0).0[3], 0);
    let chart = image::open(output.path().join("test-pattern.png"))
        .unwrap()
        .to_rgb8();
    assert!(chart.width() > pixels.width());
    assert!(chart.width() <= SHEET_CAP, "sheet width {}", chart.width());
    assert!(
        chart.height() <= SHEET_CAP,
        "sheet height {}",
        chart.height()
    );
}

#[test]
fn stdio_batch_shape_ops_export_the_same_state_as_pixels() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1, "initialize", json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"drawing-state-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let mut id = 1;
    let mut call = |name: &str, arguments: Value| {
        id += 1;
        let result = process.request(id, "tools/call", json!({"name":name,"arguments":arguments}));
        assert_ne!(result["isError"], true, "{result}");
        result
    };
    for background in ["white", "empty"] {
        call(
            "create_canvas",
            json!({"width":8,"height":8,"background":background}),
        );
        let preview = call(
            "draw_batch",
            json!({"ops":[
                {"type":"line","x0":0,"y0":0,"x1":7,"y1":0,"color":"f5"},
                {"type":"rect","x0":0,"y0":1,"x1":3,"y1":3,"color":"H7","fill":true},
                {"type":"flood_fill","x":7,"y":7,"color":"A4"},
                {"type":"pixels","pixels":"0 0 -"}
            ]}),
        );
        let name = format!("{background}-batch");
        call("save_image", json!({"filename":name,"output":"both"}));
        call(
            "create_canvas",
            json!({"width":8,"height":8,"background":background}),
        );
        let pixels = (0..8)
            .flat_map(|y| {
                (0..8).map(move |x| {
                    let color = if x == 0 && y == 0 {
                        "-"
                    } else if y == 0 {
                        "F5"
                    } else if x < 4 && y <= 3 {
                        "H7"
                    } else {
                        "A4"
                    };
                    format!("{x} {y} {color}")
                })
            })
            .collect::<Vec<_>>()
            .join(" ");
        let expected = call(
            "draw_batch",
            json!({"ops":[{"type":"pixels","pixels":pixels}]}),
        );
        assert_eq!(response_png(&preview), response_png(&expected));
        let control = format!("{name}-control");
        call("save_image", json!({"filename":control,"output":"both"}));
        for suffix in [".png", "-pattern.png"] {
            assert_eq!(
                std::fs::read(output.path().join(format!("{name}{suffix}"))).unwrap(),
                std::fs::read(output.path().join(format!("{control}{suffix}"))).unwrap(),
                "{background}, {suffix}"
            );
        }
    }
}

/// #57: `create_canvas`'s `background` / `background_color` only choose the
/// initial cell fill — `white` lays H2 beads, `empty` leaves empty cells and
/// `background_color` lays that bead over the whole sheet. The creation fill is
/// ordinary cell state: a drawing op rewrites it like any other cell, `undo`
/// restores the creation grid exactly, and no response ever reports a
/// remembered background.
#[test]
fn stdio_create_canvas_initial_fills_are_cells_and_responses_report_no_background() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "initial-fill-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let schema = process.request(2, "tools/list", json!({}));
    let tool = schema["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "create_canvas")
        .expect("create_canvas tool");
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("background_color"));
    let properties = &tool["inputSchema"]["properties"];
    assert!(properties["background_color"].is_object(), "{properties}");
    let required = tool["inputSchema"]["required"].as_array();
    assert!(
        required.is_none_or(|names| !names.iter().any(|name| name == "background_color")),
        "background_color must stay optional: {required:?}"
    );

    // background_color lays that bead over the whole sheet.
    let created = process.request(
        3,
        "tools/call",
        json!({
            "name": "create_canvas",
            "arguments": {"width": 8, "height": 8, "palette": "221", "background_color": "正红", "preview": "pixel"}
        }),
    );
    assert_ne!(created["isError"], true, "{created}");
    let created_text = created["content"][0]["text"].as_str().unwrap();
    assert!(
        created_text.contains("已锁定色卡包 mard-221（pack_id=1）"),
        "{created_text}"
    );
    assert!(!created_text.contains("背景"), "{created_text}");
    let filled = response_png(&created);
    let red = image::load_from_memory(&filled).unwrap().to_rgb8();
    assert!(red.pixels().all(|pixel| pixel.0 == [0xFC, 0x3D, 0x46]));

    // The fill is plain cells: a drawing op rewrites it and one undo restores
    // the creation grid exactly.
    let replaced = process.request(
        4,
        "tools/call",
        one_op("replace_color", json!({"from": "正红", "to": "纯黑"})),
    );
    let replaced_text = replaced["content"][0]["text"].as_str().unwrap();
    assert!(replaced_text.contains("共绘制 64 个格"), "{replaced_text}");
    assert!(!replaced_text.contains("背景"), "{replaced_text}");
    let black = image::load_from_memory(&response_png(&replaced))
        .unwrap()
        .to_rgb8();
    assert!(black.pixels().all(|pixel| pixel.0 == [0, 0, 0]));
    let undone = process.request(5, "tools/call", json!({"name": "undo", "arguments": {}}));
    let undone_text = undone["content"][0]["text"].as_str().unwrap();
    assert!(undone_text.contains("已撤回 1 步"), "{undone_text}");
    assert!(!undone_text.contains("背景"), "{undone_text}");
    assert_eq!(response_png(&undone), filled);

    // background: white (the default) lays H2 beads over the whole sheet.
    let white = process.request(
        6,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let white_text = white["content"][0]["text"].as_str().unwrap();
    assert!(!white_text.contains("背景"), "{white_text}");
    let white_img = image::load_from_memory(&response_png(&white))
        .unwrap()
        .to_rgb8();
    assert!(white_img.pixels().all(|pixel| pixel.0 == [254, 255, 255]));

    // background: empty leaves empty cells: the 8x preview is fully transparent.
    let empty = process.request(
        7,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","background":"empty","preview":"pixel"}}),
    );
    let empty_text = empty["content"][0]["text"].as_str().unwrap();
    assert!(!empty_text.contains("背景"), "{empty_text}");
    let empty_img = image::load_from_memory(&response_png(&empty))
        .unwrap()
        .to_rgba8();
    assert!(empty_img.pixels().all(|pixel| pixel.0[3] == 0));
}

/// #58 (T3): `create_canvas` without `ops` answers with the text only — no PNG
/// is encoded at all (there is no image block) — unless a preview is asked for
/// explicitly: `preview: "pixel"` attaches the 8x PNG, `"grid"` the labeled
/// grid PNG of the whole new canvas, and `"none"` is text-only even when it is
/// spelled out.
#[test]
fn stdio_create_canvas_without_ops_returns_text_only_and_honors_explicit_preview() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // No ops and no preview: one text block and not a single image block.
    let plain = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221"}}),
    );
    assert_ne!(plain["isError"], true, "{plain}");
    let blocks = plain["content"].as_array().expect("content");
    assert_eq!(blocks.len(), 1, "text only: {plain}");
    assert!(
        blocks.iter().all(|block| block["type"] == "text"),
        "{plain}"
    );

    // Explicit pixel: the 8x preview of the 8x8 canvas.
    let pixel = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    response_png(&pixel);

    // Explicit grid: the labeled 1px grid of the whole new canvas — two 16px
    // cells plus three 1px lines inside the 28px/20px label margins (63x55) —
    // and clearly not the grid-free 8x pixel preview of the same canvas.
    let grid = process.request(
        4,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":2,"height":2,"palette":"221","preview":"grid"}}),
    );
    let grid_png = tool_png(&grid);
    let image =
        image::load_from_memory_with_format(&grid_png, image::ImageFormat::Png).expect("valid PNG");
    assert_eq!((image.width(), image.height()), (63, 55));
    let pixel_same_canvas = process.request(
        5,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":2,"height":2,"palette":"221","preview":"pixel"}}),
    );
    assert_ne!(
        grid_png,
        tool_png(&pixel_same_canvas),
        "the grid preview must not be the plain 8x pixel preview"
    );

    // Explicit none: text only again, with no PNG encoded.
    let none = process.request(
        6,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":2,"height":2,"palette":"221","preview":"none"}}),
    );
    assert_ne!(none["isError"], true, "{none}");
    let blocks = none["content"].as_array().expect("content");
    assert_eq!(blocks.len(), 1, "text only: {none}");
    assert!(blocks.iter().all(|block| block["type"] == "text"), "{none}");
}

/// #58 (T3): `create_canvas` with `ops` builds the picture in one call — the
/// initial fill plus every op lands on the new canvas in order — and `preview`
/// omitted defaults to `pixel` for that built picture, while an explicit
/// `"none"` answers with the text only and the export shows the very same
/// frame.
#[test]
fn stdio_create_canvas_with_ops_draws_the_picture_in_one_call() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let arguments = json!({
        "width": 8, "height": 8, "palette": "221", "background": "empty",
        "ops": [
            {"type":"pixels","pixels":"0 0 纯黑 1 0 纯黑"},
            {"type":"rect","x0":0,"y0":2,"x1":3,"y1":3,"color":"中国红","fill":true}
        ]
    });

    // ops present and preview omitted: the default 8x pixel preview of the
    // built picture (8x8 canvas -> 64x64).
    let mut create_args = arguments.clone();
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":create_args}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let png = response_png(&created);
    let image = image::load_from_memory(&png).unwrap();
    let rgb = image.to_rgb8();
    // The ops ran in order on top of the empty fill: two black beads on row 0
    // and a filled red rect — while the untouched cells stay empty (空格).
    assert_eq!(cell(&rgb, 0, 0), [0, 0, 0]);
    assert_eq!(cell(&rgb, 1, 0), [0, 0, 0]);
    assert_eq!(cell(&rgb, 0, 2), [0xE7, 0x00, 0x2F]);
    assert_eq!(cell(&rgb, 3, 2), [0xE7, 0x00, 0x2F]);
    assert_eq!(cell(&rgb, 0, 3), [0xE7, 0x00, 0x2F]);
    assert_eq!(cell(&rgb, 3, 3), [0xE7, 0x00, 0x2F]);
    assert_eq!(image.to_rgba8().get_pixel(16, 8).0[3], 0, "cell (2,1)");
    assert_eq!(image.to_rgba8().get_pixel(40, 16).0[3], 0, "cell (5,2)");

    // The same build with an explicit `preview: "none"` is text-only — and the
    // exported frame is byte-for-byte the picture the default preview showed.
    create_args["preview"] = json!("none");
    let hidden = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":create_args}),
    );
    assert_ne!(hidden["isError"], true, "{hidden}");
    let blocks = hidden["content"].as_array().expect("content");
    assert!(
        blocks.iter().all(|block| block["type"] == "text"),
        "preview none must not encode a PNG: {hidden}"
    );
    let saved = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"ops-built","output":"pixel"}}),
    );
    assert_eq!(tool_png(&saved), png);
}

/// #58 (T3): an illegal `create_canvas` `ops` step fails the whole call — the
/// previous canvas, its undo history and the current preview stay exactly as
/// they were. The failure matrix covers an illegal step behind a legal one, an
/// empty `ops` array, one step over the batch cap shared with `draw_batch` and
/// a `pixels` batch over the shared 2 MiB budget.
#[test]
fn stdio_create_canvas_with_illegal_ops_keeps_the_old_canvas_and_history() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // An existing picture with exactly one undo step.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let painted = response_png(&drawn);

    // Step 1 is legal, step 2 is not: the whole call fails and names the
    // failing 1-based step.
    let rejected = process.exchange(
        4,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":8,"height":8,"palette":"221","ops":[
                {"type":"pixels","pixels":"0 0 正红"},
                {"type":"line","x0":0,"y0":0,"x1":3,"y1":3,"color":"彩虹"}
            ]
        }}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(text.contains("- 第 2 步（line）："), "{text}");
    assert!(text.contains("整批已拒绝"), "{text}");

    // The same whole-call rejection for the other illegal `ops` shapes: an
    // empty array (the schema's `minItems: 1`), 1025 steps (the shared
    // 1024-step cap) and a `pixels` batch over the shared 2 MiB budget.
    let mib = " ".repeat(1024 * 1024);
    let over_limit: Vec<Value> = (0..1025)
        .map(|_| json!({"type":"pixels","pixels":"0 0 纯黑"}))
        .collect();
    let rejections: [(&str, Value, &str); 4] = [
        (
            "illegal step",
            json!([
                {"type":"pixels","pixels":"0 0 正红"},
                {"type":"line","x0":0,"y0":0,"x1":3,"y1":3,"color":"彩虹"}
            ]),
            "整批已拒绝",
        ),
        ("empty ops", json!([]), "ops 不能为空"),
        ("over limit", json!(over_limit), "1024"),
        (
            "pixels budget",
            json!([
                {"type":"pixels","pixels":mib.clone()},
                {"type":"pixels","pixels":mib},
                {"type":"pixels","pixels":" "}
            ]),
            "2 MiB（2097152 字节）",
        ),
    ];
    let mut id = 5u64;
    for (label, ops, needle) in rejections {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","ops":ops}}),
        );
        id += 1;
        assert!(tool_failed(&response), "{label} -> {response}");
        let text = failure_text(&response);
        assert!(text.contains(needle), "{label} -> {text}");
    }

    // None of the rejections touched the picture or its history: the export is
    // still the one-bead frame and exactly one undo step is left.
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-sheet","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(tool_png(&still), painted);
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    id += 1;
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #58 (T3): a successful `create_canvas` with `ops` starts at zero undo
/// steps — the initial ops are the initial picture and cannot be undone — and
/// the replaced canvas's history is cleared with it. Only a later drawing step
/// becomes undoable again.
#[test]
fn stdio_create_canvas_with_ops_starts_with_zero_undo_steps() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // A previous canvas carrying one recorded step.
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let old_drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    assert_ne!(old_drawn["isError"], true, "{old_drawn}");

    // The one-call build replaces it: the built picture is the initial state.
    let built = process.request(
        4,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":8,"height":8,"palette":"221","preview":"pixel","ops":[
                {"type":"pixels","pixels":"3 3 正红"}
            ]
        }}),
    );
    assert_ne!(built["isError"], true, "{built}");
    let built_png = response_png(&built);

    // Nothing is undoable: neither the initial ops nor the replaced canvas's
    // step.
    let no_undo = process.exchange(5, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&no_undo), "{no_undo}");
    assert!(failure_text(&no_undo).contains("没有可撤回"), "{no_undo}");
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"built-sheet","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), built_png);

    // A later drawing step is the first undoable one again.
    let drawn = process.request(
        7,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let drawn_png = response_png(&drawn);
    assert_ne!(drawn_png, built_png);
    let undone = process.request(8, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), built_png);
}

/// #58 (T3): `draw_batch`'s `preview` picks the response picture — `pixel` (the
/// default, identical when spelled out) is the 8x PNG, `grid` is the labeled
/// grid PNG of the whole canvas and `none` is text-only with no PNG encoded at
/// all. The three calls repaint the same bead, so the pictures only differ by
/// their preview mode.
#[test]
fn stdio_draw_batch_preview_modes_pixel_grid_and_none() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":2,"height":2,"palette":"221","preview":"none"}}),
    );
    let op = json!({"type":"pixels","pixels":"0 0 纯黑"});

    // Omitted preview: the 8x pixel preview of the 2x2 canvas (16x16).
    let omitted = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[op.clone()]}}),
    );
    assert_ne!(omitted["isError"], true, "{omitted}");
    let pixel_png = tool_png(&omitted);
    let image = image::load_from_memory_with_format(&pixel_png, image::ImageFormat::Png)
        .expect("valid PNG");
    assert_eq!((image.width(), image.height()), (16, 16));

    // Explicit `pixel`: byte-identical to the default.
    let explicit = process.request(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[op.clone()],"preview":"pixel"}}),
    );
    assert_eq!(tool_png(&explicit), pixel_png);

    // Explicit `grid`: the labeled grid PNG of the whole canvas (two 16px cells
    // plus three 1px lines inside the 28px/20px label margins) — not the
    // grid-free pixel preview.
    let grid = process.request(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[op.clone()],"preview":"grid"}}),
    );
    assert_ne!(grid["isError"], true, "{grid}");
    let grid_png = tool_png(&grid);
    let image =
        image::load_from_memory_with_format(&grid_png, image::ImageFormat::Png).expect("valid PNG");
    assert_eq!((image.width(), image.height()), (63, 55));
    assert_ne!(grid_png, pixel_png, "grid preview must carry the grid");

    // Explicit `none`: one text block and no image block at all.
    let none = process.request(
        6,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[op],"preview":"none"}}),
    );
    assert_ne!(none["isError"], true, "{none}");
    let blocks = none["content"].as_array().expect("content");
    assert_eq!(blocks.len(), 1, "text only: {none}");
    assert!(blocks.iter().all(|block| block["type"] == "text"), "{none}");
}

/// #58 (T3): the success text of `create_canvas` (with `ops`) and `draw_batch`
/// embeds the canvas summary — size, locked palette, remaining undo steps,
/// used colors, total beads (empty cells not counted) and the `code: count`
/// list in palette order — with no warning section while the batch produced
/// no warnings.
#[test]
fn stdio_create_ops_and_draw_batch_embed_the_canvas_summary() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // A one-call build over an empty 4x3: four beads on empty cells (the empty
    // cells are not counted), the colors listed in the 24-palette order
    // H7 / F5 / B5, and the initial ops leave zero undo steps.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":4,"height":3,"palette":"221","background":"empty","preview":"none",
            "ops":[
                {"type":"pixels","pixels":"0 0 中国红 1 0 纯黑 2 0 纯黑"},
                {"type":"pixels","pixels":"3 2 碧绿"}
            ]
        }}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains(
            "画布 4x3，锁定色卡包 mard-221（pack_id=1），可撤回 0 步，已用颜色 3 种、豆子共 4 颗。"
        ),
        "{text}"
    );
    assert!(
        text.contains("颜色计数（按色表顺序）：B5: 1、F5: 1、H7: 2"),
        "{text}"
    );
    assert!(!text.contains("非阻塞警告"), "{text}");

    // One `draw_batch` bead over the white 8x8: the black bead rewrites one of
    // the 64 H2 beads, so the sheet holds 63 H2 + 1 H7 and exactly one undo
    // step for the batch.
    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"none"}}),
    );
    let drawn = process.request(
        4,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains(
            "画布 8x8，锁定色卡包 mard-221（pack_id=1），可撤回 1 步，已用颜色 2 种、豆子共 64 颗。"
        ),
        "{text}"
    );
    assert!(
        text.contains("颜色计数（按色表顺序）：H2: 63、H7: 1"),
        "{text}"
    );
    assert!(!text.contains("非阻塞警告"), "{text}");
}

/// #55 / #74 (T2): the `create_canvas` (with `ops`) and `draw_batch` success
/// texts append the gentle low-frequency bead reference — the canonical codes
/// holding 1..=3 beads (空格 excluded) in palette order, advisory only
/// ("仅供参考、不强制合并", highlights and accents keep) and never an
/// isolated-bead or connectivity warning. A code with four beads drops off the
/// list, and once nothing is that rare the line disappears entirely.
#[test]
fn stdio_create_ops_and_draw_batch_append_the_low_frequency_reference() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // One-call build on a 10x1 empty sheet: 中国红 F5 x1 and 碧绿 B5 x2 are
    // low-frequency, 纯黑 H7 x4 is busy enough to stay off the list, and the
    // three trailing 空格 never count as beads.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":10,"height":1,"palette":"221","background":"empty","preview":"none",
            "ops":[{"type":"pixels","pixels":"0 0 中国红 1 0 碧绿 2 0 碧绿 3 0 纯黑 4 0 纯黑 5 0 纯黑 6 0 纯黑"}]
        }}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留；若为误混杂色可按需用 replace_color 合并）：B5(2)、F5(1)"),
        "{text}"
    );
    assert!(!text.contains("H7("), "four beads never list: {text}");
    for word in ["孤立", "连通", "断连", "异常色块"] {
        assert!(!text.contains(word), "{text}");
    }

    // One black bead over the white 8x8: only the fresh H7(1) is low-frequency,
    // the 63 H2 beads are not.
    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"none"}}),
    );
    let drawn = process.request(
        4,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留；若为误混杂色可按需用 replace_color 合并）：H7(1)"),
        "{text}"
    );
    assert!(!text.contains("H2("), "{text}");

    // Three more black beads: H7 reaches 4 beads and the whole line is gone.
    let busy = process.request(
        5,
        "tools/call",
        one_op("pixels", json!({"pixels":"1 0 纯黑 2 0 纯黑 3 0 纯黑"})),
    );
    assert_ne!(busy["isError"], true, "{busy}");
    let text = busy["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("低频色号参考"), "{text}");
}

/// #55 / #74 (T2): the `save_image` success text answers with the same compact
/// bead statistics as the last canvas summary — used colors and total beads,
/// word for word, 空格 excluded — plus the compact low-frequency reference line
/// when one is present. The reference stays text-only: the export still
/// succeeds and the saved picture is pixel-identical to the preview of the very
/// same state.
#[test]
fn stdio_save_image_reports_the_summary_stats_and_low_frequency_reference() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // A 10x1 empty sheet holding 中国红 x1, 碧绿 x2 and 纯黑 x4 over three 空格:
    // 3 used colors, 7 beads (the 空格 excluded) and B5(2)、F5(1) low-frequency.
    let drawn = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":10,"height":1,"palette":"221","background":"empty","preview":"pixel",
            "ops":[{"type":"pixels","pixels":"0 0 中国红 1 0 碧绿 2 0 碧绿 3 0 纯黑 4 0 纯黑 5 0 纯黑 6 0 纯黑"}]
        }}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let summary = drawn["content"][0]["text"].as_str().unwrap().to_string();
    let preview = tool_png(&drawn);
    let stats = summary
        .split_once("已用颜色")
        .and_then(|(_, tail)| tail.split_once('。'))
        .map(|(head, _)| format!("已用颜色{head}。"))
        .expect("summary bead statistics");
    assert_eq!(stats, "已用颜色 3 种、豆子共 7 颗。", "{summary}");
    let entries = summary
        .split_once("低频色号参考")
        .and_then(|(_, tail)| tail.split_once('：'))
        .map(|(_, entries)| entries)
        .expect("summary low-frequency reference");
    assert_eq!(entries, "B5(2)、F5(1)", "{summary}");

    let saved = process.request(
        3,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"lowfreq","output":"pixel","return_preview":"pixel"}}),
    );
    assert_ne!(saved["isError"], true, "{saved}");
    let text = saved["content"][0]["text"].as_str().unwrap();
    // The summary's compact statistics, word for word.
    assert!(text.contains(&stats), "{text}");
    // The compact low-frequency reference: the summary's codes and counts with
    // the advisory wording kept, and still no warning words.
    assert!(
        text.contains("低频色号参考（≤3 颗，仅供参考、不强制合并，高光/点缀等有意用色请保留）"),
        "{text}"
    );
    assert!(text.contains(entries), "{text}");
    assert!(text.contains("output=pixel"), "{text}");
    for word in ["孤立", "连通", "断连", "异常色块"] {
        assert!(!text.contains(word), "{text}");
    }

    // Text layer only: the saved export is pixel-identical to the preview of
    // the same state.
    let exported = image::open(output.path().join("lowfreq.png"))
        .unwrap()
        .to_rgba8();
    let expected = image::load_from_memory(&preview).unwrap().to_rgba8();
    assert_eq!(exported.dimensions(), expected.dimensions(), "export size");
    assert!(
        exported.pixels().eq(expected.pixels()),
        "the reference line changed the exported picture"
    );
}

/// #58 (T3) / #75 (T3): the `create_canvas` / `draw_batch` descriptions and the
/// server instructions document the `ops` / `preview` parameters minimally and
/// accurately — including the `pixel` / `grid` / `none` values — and the
/// `create_canvas` description no longer promises a PNG in every case.
#[test]
fn stdio_tool_descriptions_and_instructions_document_ops_and_preview() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    let create = tool(&listed, "create_canvas")["description"]
        .as_str()
        .expect("create_canvas description");
    assert!(create.contains("ops"), "{create}");
    assert!(create.contains("preview"), "{create}");
    assert!(create.contains("pixel"), "{create}");
    assert!(create.contains("grid"), "{create}");
    assert!(create.contains("none"), "{create}");
    // #70 (T7): the closing pass keeps the count honest and names the
    // symmetric drawing scope.
    assert!(create.contains("18 种操作"), "{create}");
    assert!(create.contains("symmetry"), "{create}");
    assert!(
        !create.contains("返回放大 8 倍后的 PNG"),
        "a text-only answer is the default without ops now: {create}"
    );

    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .expect("draw_batch description");
    assert!(batch.contains("preview"), "{batch}");
    assert!(batch.contains("pixel"), "{batch}");
    assert!(batch.contains("grid"), "{batch}");
    assert!(batch.contains("none"), "{batch}");
    assert!(batch.contains("18 种操作"), "{batch}");
    assert!(batch.contains("symmetry"), "{batch}");

    let output_dir = tempfile::tempdir().expect("second output directory");
    let mut fresh = Process::spawn(
        output_dir.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output_dir.path().as_os_str(),
        ],
    );
    let initialized = fresh.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "instructions-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    assert!(instructions.contains("ops"), "{instructions}");
    assert!(instructions.contains("preview"), "{instructions}");
    // #70 (T7): the instructions name the symmetric scope too.
    assert!(instructions.contains("18 种操作"), "{instructions}");
    assert!(instructions.contains("symmetry"), "{instructions}");
}

/// #57: `background: empty` and `background_color` describe two different
/// initial fills, so passing both is rejected as a whole call — without
/// touching the current sheet — and the error text says the two are mutually
/// exclusive.
#[test]
fn stdio_create_canvas_rejects_empty_with_background_color_as_mutually_exclusive() {
    let output = tempfile::tempdir().unwrap();
    let mut process = handshake(output.path());
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","background_color":"正红","preview":"pixel"}}),
    );
    let filled = response_png(&created);

    let rejected = process.request(
        3,
        "tools/call",
        json!({
            "name": "create_canvas",
            "arguments": {
                "width": 8,
                "height": 8,
                "palette": "221",
                "background": "empty",
                "background_color": "纯黑"
            }
        }),
    );
    assert_eq!(rejected["isError"], true, "{rejected}");
    let text = rejected["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("互斥"), "{text}");

    // The rejection leaves the current sheet untouched.
    let saved = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-sheet","output":"pixel"}}),
    );
    assert_eq!(tool_png(&saved), filled);
}

fn tool_failed(response: &Value) -> bool {
    response.get("error").is_some() || response["result"]["isError"] == true
}

/// One `draw_batch` call carrying a single op — the T1 route for every drawing
/// that used to go through a single-stroke tool. One call still records one
/// undo step.
fn one_op(op: &str, arguments: Value) -> Value {
    let mut payload = arguments;
    payload
        .as_object_mut()
        .expect("op arguments")
        .insert("type".into(), json!(op));
    json!({"name": "draw_batch", "arguments": {"ops": [payload]}})
}

fn cell(image: &image::RgbImage, x: u32, y: u32) -> [u8; 3] {
    image.get_pixel(x * 8, y * 8).0
}

/// RGBA of one canvas cell in an 8x preview — the alpha channel separates 空格
/// (transparent) from an H2 white bead, which share a display color.
fn rgba_at(image: &image::RgbaImage, x: u32, y: u32) -> [u8; 4] {
    image.get_pixel(x * 8, y * 8).0
}

#[test]
fn stdio_circle_and_ellipse_use_diameter() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "circle-diameter-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let listed = process.request(2, "tools/list", json!({}));
    let input = &tool(&listed, "draw_batch")["inputSchema"];
    let ops = batch_ops(input);
    let circle = op_variant(&ops, "circle");
    let ellipse = op_variant(&ops, "ellipse");
    let circle_desc = circle["description"].as_str().unwrap();
    assert!(circle_desc.contains("直径"));
    assert!(circle_desc.contains("diameter"));
    assert!(ellipse["description"].as_str().unwrap().contains("width"));
    let circle_props = &circle["properties"];
    for name in ["x", "y", "diameter", "color", "fill"] {
        assert!(circle_props[name].is_object(), "{circle_props}");
    }
    for retired in ["cx", "cy", "radius"] {
        assert!(circle_props.get(retired).is_none(), "{circle_props}");
    }
    let ellipse_props = &ellipse["properties"];
    for name in ["x", "y", "width", "height"] {
        assert!(ellipse_props[name].is_object(), "{ellipse_props}");
    }
    for retired in ["cx", "cy", "rx", "ry"] {
        assert!(ellipse_props.get(retired).is_none(), "{ellipse_props}");
    }

    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221"}}),
    );
    let white = [254, 255, 255];
    let black = [0, 0, 0];

    let dot = process.request(
        4,
        "tools/call",
        one_op(
            "circle",
            json!({"x":0,"y":0,"diameter":1,"color":"H7","fill":true}),
        ),
    );
    let dot_img = image::load_from_memory(&response_png(&dot))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&dot_img, 0, 0), black);
    assert_eq!(cell(&dot_img, 1, 0), white);
    assert_eq!(cell(&dot_img, 0, 1), white);

    let undone = process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    let blank = image::load_from_memory(&response_png(&undone))
        .unwrap()
        .to_rgb8();
    assert!(blank.pixels().all(|pixel| pixel.0 == white));

    let four = process.request(
        6,
        "tools/call",
        one_op(
            "circle",
            json!({"x":1,"y":1,"diameter":2,"color":"H7","fill":true}),
        ),
    );
    let four_img = image::load_from_memory(&response_png(&four))
        .unwrap()
        .to_rgb8();
    for (x, y) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
        assert_eq!(cell(&four_img, x, y), black, "{x},{y}");
    }
    assert_eq!(cell(&four_img, 0, 0), white);
    assert_eq!(cell(&four_img, 3, 1), white);
    process.request(7, "tools/call", json!({"name":"undo","arguments":{}}));

    // Diameter 4 anchored at (2, 2): rows of width 2, 4, 4, 2.
    let disk = process.request(
        8,
        "tools/call",
        one_op(
            "circle",
            json!({"x":2,"y":2,"diameter":4,"color":"H7","fill":true}),
        ),
    );
    let disk_png = response_png(&disk);
    let disk_img = image::load_from_memory(&disk_png).unwrap().to_rgb8();
    let painted: [(u32, u32); 12] = [
        (3, 2),
        (4, 2),
        (2, 3),
        (3, 3),
        (4, 3),
        (5, 3),
        (2, 4),
        (3, 4),
        (4, 4),
        (5, 4),
        (3, 5),
        (4, 5),
    ];
    for x in 0..8u32 {
        for y in 0..8u32 {
            let expect = if painted.contains(&(x, y)) {
                black
            } else {
                white
            };
            assert_eq!(cell(&disk_img, x, y), expect, "{x},{y}");
        }
    }

    let saved = process.request(
        9,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"circle","output":"pixel"}}),
    );
    assert_eq!(response_png(&saved), disk_png);

    let mut id = 10u64;
    for arguments in [
        json!({"x":0,"y":0,"diameter":4,"color":"H7","fill":true,"cx":1,"radius":2}),
        json!({"cx":1,"cy":1,"radius":2,"color":"H7","fill":true}),
        json!({"x":0,"y":0,"color":"H7","fill":true}),
        json!({"x":0,"y":0,"diameter":-1,"color":"H7","fill":true}),
        json!({"x":0,"y":0,"diameter":0,"color":"H7","fill":true}),
        json!({"x":300,"y":0,"diameter":4,"color":"H7","fill":true}),
        json!({"x":0,"y":-200,"diameter":4,"color":"H7","fill":true}),
    ] {
        let response = process.exchange(id, "tools/call", one_op("circle", arguments.clone()));
        assert!(tool_failed(&response), "{arguments} -> {response}");
        id += 1;
    }
    for arguments in [
        json!({"x":0,"y":0,"width":4,"height":3,"color":"H7","fill":true,"rx":1}),
        json!({"cx":0,"cy":0,"rx":2,"ry":1,"color":"H7","fill":true}),
        json!({"x":0,"y":0,"width":0,"height":4,"color":"H7","fill":true}),
    ] {
        let response = process.exchange(id, "tools/call", one_op("ellipse", arguments.clone()));
        assert!(tool_failed(&response), "{arguments} -> {response}");
        id += 1;
    }
    let bad_batch = process.exchange(
        id,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"A4"},
                {"type":"circle","x":0,"y":0,"diameter":4,"color":"H7","fill":true,"radius":1}
            ]}
        }),
    );
    id += 1;
    assert!(tool_failed(&bad_batch), "{bad_batch}");
    let zero_batch = process.exchange(
        id,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"circle","x":0,"y":0,"diameter":0,"color":"H7","fill":true},
                {"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"A4"}
            ]}
        }),
    );
    assert!(tool_failed(&zero_batch), "{zero_batch}");

    let still = process.request(
        id + 1,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"circle-still","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), disk_png);

    let clipped = process.request(
        id + 2,
        "tools/call",
        one_op(
            "circle",
            json!({"x":6,"y":0,"diameter":5,"color":"H7","fill":true}),
        ),
    );
    let clipped_img = image::load_from_memory(&response_png(&clipped))
        .unwrap()
        .to_rgb8();
    let overflow = [
        (7, 0),
        (6, 1),
        (7, 1),
        (6, 2),
        (7, 2),
        (6, 3),
        (7, 3),
        (7, 4),
    ];
    for (x, y) in overflow {
        assert_eq!(cell(&clipped_img, x, y), black, "clipped {x},{y}");
    }
    assert_eq!(cell(&clipped_img, 6, 0), white);
    assert_eq!(cell(&clipped_img, 5, 2), white);

    process.request(id + 3, "tools/call", json!({"name":"undo","arguments":{}}));
    process.request(id + 4, "tools/call", json!({"name":"undo","arguments":{}}));
    let square = process.request(
        id + 5,
        "tools/call",
        one_op(
            "ellipse",
            json!({"x":2,"y":2,"width":4,"height":4,"color":"H7","fill":true}),
        ),
    );
    assert_eq!(response_png(&square), disk_png);

    process.request(id + 6, "tools/call", json!({"name":"undo","arguments":{}}));
    let ring = process.request(
        id + 7,
        "tools/call",
        one_op(
            "circle",
            json!({"x":0,"y":0,"diameter":8,"color":"H7","fill":false,"brush":2}),
        ),
    );
    let ring_img = image::load_from_memory(&response_png(&ring))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&ring_img, 0, 3), black);
    for (x, y) in [(3, 3), (4, 3), (3, 4), (4, 4)] {
        assert_eq!(cell(&ring_img, x, y), white, "brush 2 filled {x},{y}");
    }
    let thin = process.request(id + 8, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_ne!(response_png(&thin), response_png(&ring));
    let thin_ring = process.request(
        id + 9,
        "tools/call",
        one_op(
            "circle",
            json!({"x":0,"y":0,"diameter":8,"color":"H7","fill":false}),
        ),
    );
    let thin_img = image::load_from_memory(&response_png(&thin_ring))
        .unwrap()
        .to_rgb8();
    let thick_count = ring_img.pixels().filter(|pixel| pixel.0 == black).count();
    let thin_count = thin_img.pixels().filter(|pixel| pixel.0 == black).count();
    assert!(thick_count > thin_count);
    assert_eq!(cell(&thin_img, 3, 3), white);
}

#[test]
fn stdio_diamond_uses_the_bounding_box_with_odd_and_even_sizes() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "diamond-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let listed = process.request(2, "tools/list", json!({}));
    let input = &tool(&listed, "draw_batch")["inputSchema"];
    let ops = batch_ops(input);
    let diamond = op_variant(&ops, "diamond");
    // The diamond contract is published as the op's own description plus its
    // payload field descriptions — the one place the batch schema carries it.
    let mut desc = diamond["description"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    for property in diamond["properties"]
        .as_object()
        .expect("diamond properties")
    {
        desc.push(' ');
        desc.push_str(property.1["description"].as_str().unwrap_or_default());
    }
    assert!(desc.contains("外接矩形"), "{desc}");
    assert!(desc.contains("左上角"), "{desc}");
    assert!(desc.contains("width"), "{desc}");
    assert!(desc.contains("height"), "{desc}");
    assert!(desc.contains("512"), "{desc}");
    assert!(desc.contains("格心"), "{desc}");
    assert!(desc.contains("奇数与偶数"), "{desc}");
    assert!(desc.contains("1 格轮廓"), "{desc}");
    // The published schema prose carries the bounding-box contract only; the
    // retired `cx`/`cy`/`rx`/`ry` names stay out of it while the runtime still
    // rejects them by name (covered by the schema unit tests).
    let props = &diamond["properties"];
    for name in ["x", "y", "width", "height", "color", "fill", "brush"] {
        assert!(props[name].is_object(), "{name} missing from {props}");
    }
    for retired in ["cx", "cy", "rx", "ry", "diameter", "radius"] {
        assert!(props.get(retired).is_none(), "{retired} in {props}");
    }
    // The bounding-box sides publish machine-readable bounds: >= 1 and no
    // maximum (sides above 512 clamp at runtime).
    for name in ["width", "height"] {
        let side = &props[name];
        assert_eq!(side["minimum"], 1, "{name}: {side}");
        assert!(side.get("maximum").is_none(), "{name}: {side}");
    }
    let ellipse_props = &op_variant(&ops, "ellipse")["properties"];
    for retired in ["cx", "cy", "rx", "ry"] {
        assert!(
            ellipse_props.get(retired).is_none(),
            "ellipse still has {retired}"
        );
    }

    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let created = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"diamond-blank","output":"pixel"}}),
    );
    let blank_png = response_png(&created);
    let white = [254, 255, 255];
    let black = [0, 0, 0];

    // 1x1 is the single center cell and nothing else.
    let dot = process.request(
        5,
        "tools/call",
        one_op(
            "diamond",
            json!({"x":3,"y":3,"width":1,"height":1,"color":"H7","fill":true}),
        ),
    );
    let dot_img = image::load_from_memory(&response_png(&dot))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&dot_img, 3, 3), black);
    for around in [(2, 3), (4, 3), (3, 2), (3, 4)] {
        assert_eq!(cell(&dot_img, around.0, around.1), white, "{around:?}");
    }

    process.request(6, "tools/call", json!({"name":"undo","arguments":{}}));
    // Odd 5x3 anchored at (1, 1) reads 1,5,1 top to bottom.
    let odd = process.request(
        7,
        "tools/call",
        one_op(
            "diamond",
            json!({"x":1,"y":1,"width":5,"height":3,"color":"H7","fill":true}),
        ),
    );
    let odd_img = image::load_from_memory(&response_png(&odd))
        .unwrap()
        .to_rgb8();
    let odd_cells = [(3, 1), (1, 2), (2, 2), (3, 2), (4, 2), (5, 2), (3, 3)];
    for x in 0..8u32 {
        for y in 0..8u32 {
            let expect = if odd_cells.contains(&(x, y)) {
                black
            } else {
                white
            };
            assert_eq!(cell(&odd_img, x, y), expect, "{x},{y}");
        }
    }

    process.request(8, "tools/call", json!({"name":"undo","arguments":{}}));
    // Even 4x4 anchored at (2, 2) reads 2,4,4,2 top to bottom — symmetric on
    // both axes without a single center cell.
    let even = process.request(
        9,
        "tools/call",
        one_op(
            "diamond",
            json!({"x":2,"y":2,"width":4,"height":4,"color":"H7","fill":true}),
        ),
    );
    let even_img = image::load_from_memory(&response_png(&even))
        .unwrap()
        .to_rgb8();
    let even_cells = [
        (3, 2),
        (4, 2),
        (2, 3),
        (3, 3),
        (4, 3),
        (5, 3),
        (2, 4),
        (3, 4),
        (4, 4),
        (5, 4),
        (3, 5),
        (4, 5),
    ];
    for x in 0..8u32 {
        for y in 0..8u32 {
            let expect = if even_cells.contains(&(x, y)) {
                black
            } else {
                white
            };
            assert_eq!(cell(&even_img, x, y), expect, "{x},{y}");
        }
    }

    process.request(10, "tools/call", json!({"name":"undo","arguments":{}}));
    // fill=false is the 1-cell outline of the same 5x5 fill: the plus-diamond
    // silhouette 1,3,5,3,1 minus its five interior cells.
    let stroke = process.request(
        11,
        "tools/call",
        one_op(
            "diamond",
            json!({"x":1,"y":1,"width":5,"height":5,"color":"H7","fill":false}),
        ),
    );
    let stroke_img = image::load_from_memory(&response_png(&stroke))
        .unwrap()
        .to_rgb8();
    let outline = [
        (3, 1),
        (2, 2),
        (4, 2),
        (1, 3),
        (5, 3),
        (2, 4),
        (4, 4),
        (3, 5),
    ];
    for x in 0..8u32 {
        for y in 0..8u32 {
            let expect = if outline.contains(&(x, y)) {
                black
            } else {
                white
            };
            assert_eq!(cell(&stroke_img, x, y), expect, "{x},{y}");
        }
    }

    // The old center/half-axis parameters are rejected and the canvas stays
    // exactly as it was. The error names the retired parameters and the
    // bounding box that replaced them.
    let retired = process.exchange(
        12,
        "tools/call",
        one_op(
            "diamond",
            json!({"cx":3,"cy":3,"rx":2,"ry":1,"color":"H7","fill":true}),
        ),
    );
    assert!(tool_failed(&retired), "{retired}");
    let text = failure_text(&retired);
    for name in ["cx", "cy", "rx", "ry"] {
        assert!(text.contains(name), "{text}");
    }
    assert!(text.contains("废弃"), "{text}");
    assert!(text.contains("外接矩形"), "{text}");
    assert!(text.contains("width"), "{text}");
    assert!(text.contains("height"), "{text}");
    let mixed = process.exchange(
        13,
        "tools/call",
        one_op(
            "diamond",
            json!({"x":1,"y":1,"width":5,"height":5,"color":"H7","fill":true,"ry":1}),
        ),
    );
    assert!(tool_failed(&mixed), "{mixed}");
    let text = failure_text(&mixed);
    assert!(text.contains("ry"), "{text}");
    assert!(text.contains("外接矩形"), "{text}");
    let still = process.request(
        14,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"diamond-still","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), response_png(&stroke));

    // One batch, one undo step: a filled diamond and a stroke bar.
    let batch = process.request(
        15,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"diamond","x":0,"y":6,"width":3,"height":1,"color":"H7","fill":true},
                {"type":"line","x0":4,"y0":0,"x1":6,"y1":0,"color":"A4"}
            ]}
        }),
    );
    assert!(!tool_failed(&batch), "{batch}");
    let batch_png = response_png(&batch);
    let batch_img = image::load_from_memory(&batch_png).unwrap().to_rgb8();
    // 3x1 is the full horizontal bar of three cells.
    for x in 0..=2u32 {
        assert_eq!(cell(&batch_img, x, 6), black, "bar x={x}");
    }
    assert_eq!(cell(&batch_img, 3, 6), white);
    let yellow = [0xFB, 0xED, 0x56];
    for x in 4..=6u32 {
        assert_eq!(cell(&batch_img, x, 0), yellow, "line x={x}");
    }
    let undone = process.request(16, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), response_png(&stroke));
    // The stroke was its own step: one more undo returns to the blank sheet
    // and the history is empty again.
    let blank = process.request(17, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&blank), blank_png);
    let empty = process.exchange(18, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #59 (T4): geometry coordinates are bounded signed integers — inside
/// `-128..=256` a negative or overhanging footprint clips to an edge-hugging
/// shape, and outside that range the whole batch is rejected, naming the
/// bounds, without touching the canvas.
#[test]
fn stdio_geometry_clips_signed_coordinates_and_rejects_out_of_range() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let white = [254, 255, 255];
    let red = [0xE7, 0x00, 0x2F];
    let black = [0, 0, 0];

    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"rect","x0":-2,"y0":-2,"x1":2,"y1":2,"color":"F5","fill":true},
            {"type":"line","x0":-4,"y0":5,"x1":10,"y1":5,"color":"H7"}
        ]}}),
    );
    assert!(!tool_failed(&drawn), "{drawn}");
    let img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgb8();
    // The rect clips to its 3x3 on-canvas corner and hugs the top-left edges.
    for x in 0..=2u32 {
        for y in 0..=2u32 {
            assert_eq!(cell(&img, x, y), red, "rect {x},{y}");
        }
    }
    assert_eq!(cell(&img, 3, 0), white);
    assert_eq!(cell(&img, 0, 3), white);
    // The line clips to the visible span of its row.
    for x in 0..8u32 {
        assert_eq!(cell(&img, x, 5), black, "line x={x}");
    }
    assert_eq!(cell(&img, 0, 4), white);

    // A coordinate outside -128..=256 rejects the whole batch, names the
    // bounds, and leaves the canvas exactly as it was.
    let mut id = 4u64;
    for op in [
        json!({"type":"line","x0":300,"y0":0,"x1":1,"y1":1,"color":"H7"}),
        json!({"type":"line","x0":-129,"y0":0,"x1":1,"y1":1,"color":"H7"}),
        json!({"type":"curve","points":[[0,0],[2,257]],"color":"H7"}),
        // #60 (T5): `pixels` text coordinates share the same bounds.
        json!({"type":"pixels","pixels":"0 257 F2"}),
    ] {
        let rejected = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_batch","arguments":{"ops":[op]}}),
        );
        id += 1;
        assert!(tool_failed(&rejected), "{rejected}");
        let text = failure_text(&rejected);
        assert!(text.contains("-128"), "{text}");
        assert!(text.contains("256"), "{text}");
    }
    let saved = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"coords-kept","output":"pixel"}}),
    );
    assert_eq!(response_png(&saved), response_png(&drawn));
}

/// #59 (T4): a fully clipped geometry step is a non-blocking warning carrying
/// its 1-based step number, and a batch that clips down to zero written cells
/// records no undo step at all.
#[test]
fn stdio_fully_clipped_steps_warn_and_skip_undo() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"none"}}),
    );
    let warned = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"none","ops":[
            {"type":"pixels","pixels":"0 0 纯黑"},
            {"type":"circle","x":200,"y":200,"diameter":4,"color":"H7","fill":true},
            {"type":"pixels","pixels":"8 8 纯黑","brush":4}
        ]}}),
    );
    assert!(!tool_failed(&warned), "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 2 步"), "{text}");
    assert!(text.contains("circle"), "{text}");
    // #60 (T5): a fully clipped `pixels` step warns through the same channel.
    assert!(text.contains("第 3 步"), "{text}");
    assert!(text.contains("pixels"), "{text}");
    assert!(!text.contains("第 1 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");

    // A batch with zero written cells warns about every step and still
    // records no undo step.
    let empty = process.request(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"none","ops":[
            {"type":"line","x0":200,"y0":200,"x1":240,"y1":240,"color":"H7"},
            {"type":"diamond","x":-128,"y":-128,"width":1,"height":1,"color":"H7","fill":true}
        ]}}),
    );
    assert!(!tool_failed(&empty), "{empty}");
    let text = empty["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("第 1 步"), "{text}");
    assert!(text.contains("第 2 步"), "{text}");
    assert!(text.contains("diamond"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");

    // The only undo step is the pixels batch: one undo returns to the blank
    // sheet and the next undo has nothing left.
    process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    let empty_undo = process.exchange(6, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty_undo), "{empty_undo}");
}

/// #59 (T4) / #75 (T3): the `draw_batch` description and the server instructions
/// document the unified geometry contract — the diamond's top-left bounding box,
/// the bounded signed coordinates with clipping and whole-call rejection, `-`
/// hollowing and the fully clipped warning — and no retired diamond wording
/// survives. The slim instructions defer the per-op geometry detail to the
/// `draw_batch` description above and only keep the errata out.
#[test]
fn stdio_tool_descriptions_document_the_unified_geometry_contract() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "geometry-contract-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let listed = process.request(2, "tools/list", json!({}));

    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in ["外接矩形", "-128", "256", "空格", "非阻塞警告", "格心"] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
    for retired in ["半轴", "2*rx+1", "中心格", "总是奇数"] {
        assert!(!batch.contains(retired), "{retired} still in: {batch}");
    }

    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    // #75 (T3): the slim instructions point at the tool descriptions instead
    // of repeating the geometry contract — the retired diamond wording must be
    // gone from them either way.
    for retired in ["半轴", "中心格", "总是奇数"] {
        assert!(
            !instructions.contains(retired),
            "{retired} still in: {instructions}"
        );
    }
}

#[test]
fn stdio_batch_failure_keeps_a_full_undo_history_and_restores_cells() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"batch-rollback-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let mut id = 2;
    let created = process.request(
        id,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);

    // One bead per step fills the 16-step undo history.
    for i in 0..16u32 {
        id += 1;
        let x = i % 8;
        let y = i / 8;
        let color = if i % 2 == 0 { "正红" } else { "纯黑" };
        let response = process.request(
            id,
            "tools/call",
            one_op("pixels", json!({"pixels": format!("{x} {y} {color}")})),
        );
        assert_ne!(response["isError"], true, "{response}");
    }

    // The first op repaints every cell of the canvas; the second is invalid,
    // so the whole batch must roll back.
    id += 1;
    let failed = process.request(
        id,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"rect","x0":0,"y0":0,"x1":7,"y1":7,"color":"明黄","fill":true},
            {"type":"line","x0":0,"y0":0,"x1":7,"y1":7,"color":"彩虹"}
        ]}}),
    );
    assert_eq!(failed["isError"], true, "{failed}");
    let text = failed["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("- 第 2 步（line）："), "{text}");
    assert!(text.contains("整批已拒绝"), "{text}");

    // Exporting now shows the pre-batch picture: the red bead from the first
    // step, not the yellow fill the failed batch had already painted.
    id += 1;
    let saved = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"after-failure","output":"pixel"}}),
    );
    let img = image::load_from_memory(&tool_png(&saved))
        .unwrap()
        .to_rgba8();
    assert_eq!(img.get_pixel(0, 0).0, [0xFC, 0x3D, 0x46, 255]);
    assert_eq!(img.get_pixel(8, 0).0, [0, 0, 0, 255]);

    // All 16 earlier steps are still there: undoing them lands on the blank
    // canvas the history started from, and no step is left.
    id += 1;
    let undone = process.request(
        id,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":16}}),
    );
    assert_eq!(response_png(&undone), blank);
    id += 1;
    let none = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&none), "{none}");
}

/// #61 (T6): batch pre-validation collects the illegal steps of the whole batch
/// into one answer — a 1-based step number, the op name and the concrete
/// reason per line, in ascending step order, with the closest `中文名(色号)`
/// candidates on an unknown color — and no legal step runs at all: the picture
/// and the undo history stay exactly as they were before the batch.
#[test]
fn stdio_batch_prevalidation_aggregates_step_errors_with_candidates_and_rolls_back() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let painted = response_png(&drawn);

    // Illegal steps sit at 2, 4 and 5 with legal steps 1 and 3 between them.
    let failed = process.exchange(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"none","ops":[
            {"type":"pixels","pixels":"1 1 正红"},
            {"type":"line","x0":0,"y0":0,"x1":3,"y1":3,"color":"f"},
            {"type":"rect","x0":2,"y0":2,"x1":4,"y1":4,"color":"正红","fill":true},
            {"type":"flood_fill","x":9,"y":0,"color":"纯黑"},
            {"type":"pixels","pixels":"0 257 F2"}
        ]}}),
    );
    assert!(tool_failed(&failed), "{failed}");
    let text = failure_text(&failed);
    assert!(text.contains("整批已拒绝"), "{text}");
    for line in [
        "- 第 2 步（line）：",
        "- 第 4 步（flood_fill）：",
        "- 第 5 步（pixels）：",
    ] {
        assert!(text.contains(line), "{line} missing from {text}");
    }
    assert!(text.contains("未知颜色「f」"), "{text}");
    assert!(
        text.contains("珊瑚红(F1)、正红(F2)、火红(F3)、大红(F4)、中国红(F5)"),
        "{text}"
    );
    assert!(text.contains("坐标越界"), "{text}");
    assert!(text.contains("无效的 Y 坐标「257」"), "{text}");
    // The two legal steps carry no error line and were never executed.
    assert!(!text.contains("第 1 步"), "{text}");
    assert!(!text.contains("第 3 步"), "{text}");
    let at_2 = text.find("第 2 步").unwrap_or_else(|| panic!("{text}"));
    let at_4 = text.find("第 4 步").unwrap_or_else(|| panic!("{text}"));
    let at_5 = text.find("第 5 步").unwrap_or_else(|| panic!("{text}"));
    assert!(at_2 < at_4 && at_4 < at_5, "{text}");

    // Nothing of the batch landed: the export is still the one-bead picture,
    // and the single undo step from before is the only one left.
    let still = process.request(
        5,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"aggregated-kept","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), painted);
    let undone = process.request(6, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(7, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #61 (T6): the aggregated answer lists at most ten step errors and closes
/// with the total, so a batch full of mistakes still reports how much work is
/// waiting without flooding the caller's context.
#[test]
fn stdio_batch_error_list_stops_after_ten_and_reports_the_total() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"none"}}),
    );

    // Twelve illegal steps: every one of them carries an illegal brush.
    let ops: Vec<Value> = (0..12)
        .map(|_| json!({"type":"pixels","pixels":"0 0 纯黑","brush":3}))
        .collect();
    let failed = process.exchange(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"none","ops":ops}}),
    );
    assert!(tool_failed(&failed), "{failed}");
    let text = failure_text(&failed);
    assert_eq!(text.matches("- 第 ").count(), 10, "{text}");
    for step in 1..=10 {
        assert!(
            text.contains(&format!("- 第 {step} 步（pixels）：")),
            "{text}"
        );
    }
    assert!(!text.contains("第 11 步"), "{text}");
    assert!(!text.contains("第 12 步"), "{text}");
    assert!(
        text.trim_end()
            .ends_with("（共 12 条错误，仅显示前 10 条。）"),
        "{text}"
    );
}

#[test]
fn stdio_save_image_exports_a_light_frame_with_empty_and_h2_cells() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"frame-export-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let mut id = 2;
    process.request(
        id,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"background":"empty"}}),
    );
    id += 1;
    // A canvas with no beads has no legend block.
    let blank_chart = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"blank-chart","output":"pattern","return_preview":"all"}}),
    );
    let blank_chart = image::load_from_memory(&tool_png(&blank_chart)).unwrap();

    id += 1;
    let drawn = process.request(
        id,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 H2 1 0 H2 2 0 F5"})),
    );
    let preview = tool_png(&drawn);

    id += 1;
    let pixel = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"frame-pixel","output":"pixel","return_preview":"all"}}),
    );
    assert_eq!(tool_png(&pixel), preview);
    assert_eq!(
        std::fs::read(output.path().join("frame-pixel.png")).unwrap(),
        preview
    );

    id += 1;
    let chart = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"frame-pattern","output":"pattern","return_preview":"all"}}),
    );
    let chart_bytes = tool_png(&chart);
    assert_eq!(
        std::fs::read(output.path().join("frame-pattern.png")).unwrap(),
        chart_bytes
    );

    id += 1;
    let both = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"frame-both","output":"both","return_preview":"all"}}),
    );
    let both_images: Vec<_> = both["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|block| block["type"] == "image")
        .collect();
    assert_eq!(both_images.len(), 2);
    assert_eq!(
        std::fs::read(output.path().join("frame-both.png")).unwrap(),
        preview
    );
    assert_eq!(
        std::fs::read(output.path().join("frame-both-pattern.png")).unwrap(),
        chart_bytes
    );

    // Empty cells stay transparent, H2 beads stay opaque.
    let pixels = image::load_from_memory(&preview).unwrap().to_rgba8();
    assert_eq!(pixels.get_pixel(0, 0).0, [254, 255, 255, 255]);
    assert_eq!(pixels.get_pixel(8, 0).0, [254, 255, 255, 255]);
    assert_eq!(pixels.get_pixel(16, 0).0, [0xE7, 0x00, 0x2F, 255]);
    assert_eq!(pixels.get_pixel(24, 0).0[3], 0);

    // H2 is a bead, not a blank cell: the sheet grows a legend/count block.
    let chart = image::load_from_memory(&chart_bytes)
        .expect("pattern export is a valid PNG")
        .to_rgb8();
    assert!(chart.height() > blank_chart.height());
    assert!(chart.width() <= SHEET_CAP, "sheet width {}", chart.width());
    assert!(
        chart.height() <= SHEET_CAP,
        "sheet height {}",
        chart.height()
    );
    assert_ne!(
        chart_bytes,
        std::fs::read(output.path().join("blank-chart.png")).unwrap()
    );
}

/// #62 (T7): `save_image`'s `return_preview` × `output` matrix decides exactly
/// which PNGs ride back into the model's context. `pixel` — also the default
/// when the parameter is omitted — always attaches exactly one light 8x
/// pixel-art PNG and never the pattern sheet, even when `output` exports one;
/// `none` answers with the saved paths and statistics as text only; `all`
/// attaches every PNG this `output` exported, byte-for-byte the saved files.
#[test]
fn stdio_save_image_return_preview_matrix_decides_the_attached_pngs() {
    let output = tempfile::tempdir().unwrap();
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑 7 7 正红"})),
    );
    // The 8x pixel-art preview of the unchanged canvas is the light preview
    // every `pixel` answer must carry.
    let preview = response_png(&drawn);

    let mut id = 10u64;
    for output_mode in ["pixel", "pattern", "both"] {
        for (label, return_preview) in [
            ("default", None),
            ("pixel", Some("pixel")),
            ("all", Some("all")),
            ("none", Some("none")),
        ] {
            id += 1;
            let name = format!("{output_mode}-{label}");
            let mut arguments = json!({"filename": name, "output": output_mode});
            if let Some(mode) = return_preview {
                arguments
                    .as_object_mut()
                    .unwrap()
                    .insert("return_preview".into(), json!(mode));
            }
            let saved = process.request(
                id,
                "tools/call",
                json!({"name":"save_image","arguments":arguments}),
            );
            assert_ne!(saved["isError"], true, "{name}: {saved}");
            let images: Vec<Vec<u8>> = saved["content"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|block| block["type"] == "image")
                .map(|block| {
                    assert_eq!(block["mimeType"], "image/png", "{name}: {saved}");
                    let png = STANDARD.decode(block["data"].as_str().unwrap()).unwrap();
                    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "{name}");
                    png
                })
                .collect();
            let text: String = saved["content"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect();
            match return_preview {
                // No PNG at all — only the saved paths and the statistics text.
                Some("none") => {
                    assert!(images.is_empty(), "{name} must not attach a PNG: {saved}");
                    assert!(text.contains(&format!("{name}.png")), "{text}");
                    assert!(
                        text.contains("已用颜色 3 种、豆子共 64 颗。"),
                        "{name}: {text}"
                    );
                    if output_mode == "both" {
                        assert!(text.contains(&format!("{name}-pattern.png")), "{text}");
                    }
                }
                // Every PNG this `output` exported, in export order.
                Some("all") => {
                    let expected: Vec<Vec<u8>> = match output_mode {
                        "pixel" | "pattern" => {
                            vec![std::fs::read(output.path().join(format!("{name}.png"))).unwrap()]
                        }
                        _ => vec![
                            std::fs::read(output.path().join(format!("{name}.png"))).unwrap(),
                            std::fs::read(output.path().join(format!("{name}-pattern.png")))
                                .unwrap(),
                        ],
                    };
                    assert_eq!(images, expected, "{name}");
                }
                // `pixel` and the omitted default: exactly the light 8x
                // pixel-art preview — never the 2048px pattern sheet.
                _ => {
                    assert_eq!(images, vec![preview.clone()], "{name}: {saved}");
                    let sheet = if output_mode == "pattern" {
                        format!("{name}.png")
                    } else {
                        format!("{name}-pattern.png")
                    };
                    if output_mode != "pixel" {
                        assert_ne!(
                            images[0],
                            std::fs::read(output.path().join(sheet)).unwrap(),
                            "{name} returned the pattern sheet"
                        );
                    }
                }
            }
        }
    }
}

/// #60 (T5): a thick `pixels` brush needs no grid alignment and clips its
/// down-right `N×N` footprint at the canvas edges — the same cells a stroke
/// stamp at the same landing point would cover. Landing points may also carry
/// bounded signed coordinates (`-1 5`), where the footprint clips at the left
/// edge. Expected squares are hand-counted from the ticket rule 「一律从落点向
/// 右下铺 N×N 并裁剪到画布」.
#[test]
fn stdio_pixels_brush_footprints_clip_without_grid_alignment() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "brush-footprint-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":10,"height":10,"palette":"221"}}),
    );

    // Brush 4 at (8, 0) keeps (8..10)×(0..4) of its square, brush 2 at the
    // unaligned (1, 3) paints (1..3)×(3..5), and brush 2 at (-1, 5) keeps
    // (0, 5) and (0, 6) of its square. 8 + 4 + 2 = 14 cells in one batch.
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":"8 0 F5","brush":4},
            {"type":"pixels","pixels":"1 3 纯黑","brush":2},
            {"type":"pixels","pixels":"-1 5 A4","brush":2}
        ]}}),
    );
    assert!(!tool_failed(&drawn), "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("共绘制 14 个格"), "{text}");
    let img = image::load_from_memory(&tool_png(&drawn))
        .unwrap()
        .to_rgb8();
    let red = [0xE7, 0x00, 0x2F];
    let black = [0, 0, 0];
    let yellow = [0xFB, 0xED, 0x56];
    let white = [254, 255, 255];
    for x in 8..10u32 {
        for y in 0..4u32 {
            assert_eq!(cell(&img, x, y), red, "brush4 {x},{y}");
        }
    }
    for (x, y) in [(1, 3), (2, 3), (1, 4), (2, 4)] {
        assert_eq!(cell(&img, x, y), black, "brush2 {x},{y}");
    }
    for (x, y) in [(0, 5), (0, 6)] {
        assert_eq!(cell(&img, x, y), yellow, "clipped {x},{y}");
    }
    // The clipped-away columns and rows stay untouched.
    for (x, y) in [(7, 0), (8, 4), (0, 3), (1, 5), (0, 4), (3, 3)] {
        assert_eq!(cell(&img, x, y), white, "outside {x},{y}");
    }
}

/// #35, highest seam: the cap and the file contract hold through the MCP stdio
/// process protocol, on the largest canvas with dozens of canonical codes.
/// `pattern` and `both` must both yield decodable RGB PNGs no larger than the
/// 2048px cap on either side, and `both` must write the pixel export and the
/// `-pattern.png` sheet side by side.
#[test]
fn stdio_large_multi_code_pattern_exports_stay_within_the_cap() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"pattern-cap-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":128,"height":128,"palette":"221"}}),
    );
    // 48 distinct canonical codes as 2px-wide full-height stripes; the columns
    // they do not cover stay on the H2 white bead (49 codes total).
    let codes: Vec<String> = (1..=26)
        .map(|n| format!("A{n}"))
        .chain((1..=22).map(|n| format!("B{n}")))
        .collect();
    let ops: Vec<Value> = codes
        .iter()
        .enumerate()
        .map(|(i, code)| {
            let x0 = (i as u32) * 2;
            json!({"type":"rect","x0":x0,"y0":0,"x1":x0 + 1,"y1":127,"color":code,"fill":true})
        })
        .collect();
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":ops}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");

    let only = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"big-pattern","output":"pattern","return_preview":"all"}}),
    );
    let only_png = tool_png(&only);
    assert_eq!(
        std::fs::read(output.path().join("big-pattern.png")).unwrap(),
        only_png
    );
    let sheet = image::load_from_memory(&only_png)
        .expect("pattern export is a valid PNG")
        .to_rgb8();
    assert!(sheet.width() > 0 && sheet.height() > 0);
    assert!(
        sheet.width() <= SHEET_CAP,
        "pattern width {} exceeds the cap",
        sheet.width()
    );
    assert!(
        sheet.height() <= SHEET_CAP,
        "pattern height {} exceeds the cap",
        sheet.height()
    );

    let both = process.request(
        5,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"big-both","output":"both","return_preview":"all"}}),
    );
    let images: Vec<_> = both["content"]
        .as_array()
        .expect("tool content")
        .iter()
        .filter(|block| block["type"] == "image")
        .collect();
    assert_eq!(
        images.len(),
        2,
        "both must return the pixel art and the sheet"
    );
    // Both files exist on disk and the returned blocks are exactly their bytes.
    for (block, name) in images.iter().zip(["big-both.png", "big-both-pattern.png"]) {
        assert_eq!(
            std::fs::read(output.path().join(name)).expect("both wrote this file"),
            STANDARD
                .decode(block["data"].as_str().expect("base64 image"))
                .unwrap()
        );
    }
    let pixel = image::open(output.path().join("big-both.png"))
        .expect("pixel export is a valid PNG")
        .to_rgb8();
    assert_eq!(pixel.dimensions(), (128 * 8, 128 * 8));
    let sheet = image::open(output.path().join("big-both-pattern.png"))
        .expect("sheet export is a valid PNG")
        .to_rgb8();
    assert!(
        sheet.width() <= SHEET_CAP,
        "both sheet width {} exceeds the cap",
        sheet.width()
    );
    assert!(
        sheet.height() <= SHEET_CAP,
        "both sheet height {} exceeds the cap",
        sheet.height()
    );
}

/// Collects the human-readable failure text of a `tools/call` response, no
/// matter whether the server answered with a JSON-RPC error or a tool error.
fn failure_text(response: &Value) -> String {
    let mut text = String::new();
    if let Some(message) = response["error"]["message"].as_str() {
        text.push_str(message);
    }
    if let Some(blocks) = response["result"]["content"].as_array() {
        for block in blocks {
            if let Some(block_text) = block["text"].as_str() {
                text.push_str(block_text);
            }
        }
    }
    text
}

/// Spawns a server writing to `output` and completes the MCP handshake.
fn handshake(output: &Path) -> Process {
    let mut process = Process::spawn(
        output,
        &[std::ffi::OsStr::new("--output-dir"), output.as_os_str()],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "schema-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    process
}

/// Follows `$ref` chains inside one `inputSchema` document.
fn resolve<'a>(doc: &'a Value, mut schema: &'a Value) -> &'a Value {
    while let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        schema = doc
            .pointer(reference.trim_start_matches('#'))
            .unwrap_or_else(|| panic!("unresolvable $ref {reference} in {doc}"));
    }
    schema
}

/// The `tools/list` entry of one tool.
fn tool<'a>(listed: &'a Value, name: &str) -> &'a Value {
    listed["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("{name} tool"))
}

/// The `draw_batch` op payload schemas, resolved inside the `inputSchema`.
fn batch_ops(input: &Value) -> Vec<&Value> {
    let ops = resolve(input, &input["properties"]["ops"]);
    let items = resolve(input, &ops["items"]);
    let variants = items["oneOf"].as_array().expect("draw_batch op variants");
    variants.iter().map(|op| resolve(input, op)).collect()
}

/// The `draw_batch` op payload schema with the given `type` discriminator.
fn op_variant<'a>(ops: &[&'a Value], tag: &str) -> &'a Value {
    ops.iter()
        .copied()
        .find(|op| op["properties"]["type"]["const"] == tag)
        .unwrap_or_else(|| panic!("{tag} op missing"))
}

/// True when `text` carries at least one CJK ideograph.
fn has_chinese(text: &str) -> bool {
    text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// #56 (T1) / #55 / #73 (T1): the tool surface is exactly the six tools —
/// `list_colors` / `match_colors` / `create_canvas` / `draw_batch` / `undo` /
/// `save_image` — with strict request bodies that carry only their documented
/// fields (no retired single-stroke request shape is published as a top-level
/// tool schema any more), and every removed tool name answers exactly like a
/// tool that never existed — never a parameter error and never the old route's
/// result, even when called with that tool's complete, legal arguments.
#[test]
fn stdio_tool_surface_is_exactly_the_six_tools() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    let mut names: Vec<&str> = listed["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|entry| entry["name"].as_str().expect("tool name"))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "create_canvas",
            "draw_batch",
            "list_colors",
            "match_colors",
            "save_image",
            "undo"
        ],
        "{listed}"
    );

    // The six request bodies stay strict and publish exactly their documented
    // fields — the single-stroke shapes live only inside `draw_batch` ops.
    let expected_fields: [(&str, &[&str]); 6] = [
        (
            "create_canvas",
            &[
                "background",
                "background_color",
                "context",
                "height",
                "ops",
                "palette",
                "preview",
                "sprites",
                "width",
            ],
        ),
        ("list_colors", &["palette", "series"]),
        ("match_colors", &["colors", "palette", "top_k"]),
        ("draw_batch", &["ops", "preview", "sprites"]),
        ("undo", &["steps"]),
        ("save_image", &["filename", "output", "return_preview"]),
    ];
    for (name, fields) in expected_fields {
        let input = &tool(&listed, name)["inputSchema"];
        assert_eq!(input["additionalProperties"], false, "{name}: {input}");
        let mut actual: Vec<&str> = input["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .map(String::as_str)
            .collect();
        actual.sort_unstable();
        let mut expected = fields.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{name}: {input}");
    }

    // The 17 removed tools are gone from the list…
    let removed = [
        "redo",
        "fill_background",
        "move_region",
        "draw_motif",
        "flip_region",
        "inspect_canvas",
        "draw_pixels",
        "draw_line",
        "draw_rect",
        "draw_triangle",
        "draw_circle",
        "draw_ellipse",
        "draw_diamond",
        "draw_curve",
        "flood_fill",
        "replace_color",
        "copy_region",
    ];
    for name in removed {
        assert!(names.iter().all(|listed| *listed != name), "{name} listed");
    }

    // The published `inputSchema` text itself never mentions the retired
    // single-stroke tool names, and the diamond `color` field documents the
    // `-` hollowing rule exactly like the other six primitives.
    let schemas = listed.to_string();
    for name in [
        "redo",
        "fill_background",
        "move_region",
        "draw_motif",
        "flip_region",
        "inspect_canvas",
        "draw_pixels",
        "draw_line",
        "draw_rect",
        "draw_triangle",
        "draw_circle",
        "draw_ellipse",
        "draw_diamond",
        "draw_curve",
    ] {
        assert!(
            !schemas.contains(name),
            "{name} still in the tools/list schema: {schemas}"
        );
    }
    let batch_input = &tool(&listed, "draw_batch")["inputSchema"];
    let diamond_color =
        op_variant(&batch_ops(batch_input), "diamond")["properties"]["color"]["description"]
            .as_str()
            .unwrap_or_default();
    assert!(
        diamond_color.contains("- 清为空格"),
        "diamond color: {diamond_color}"
    );
    assert!(
        diamond_color.contains("不是 H2 白豆"),
        "diamond color: {diamond_color}"
    );

    // …and calling one fails exactly like calling a tool that never existed,
    // even with that tool's complete, legal argument list (which used to paint).
    let baseline = process.exchange(
        10,
        "tools/call",
        json!({"name": "pixeldraw_no_such_tool", "arguments": {}}),
    );
    let expected_kind = failure_kind(&baseline);
    for (index, name) in removed.iter().enumerate() {
        let response = process.exchange(
            11 + index as u64,
            "tools/call",
            json!({"name": name, "arguments": retired_tool_arguments(name)}),
        );
        assert_eq!(
            failure_kind(&response),
            expected_kind,
            "{name} did not fail like an unknown tool: {response}"
        );
        assert!(
            tool_failed(&response) || response.get("error").is_some(),
            "{name} still answers: {response}"
        );
    }
}

/// The complete, legal argument list of each removed tool, taken from the
/// documented signatures so the calls can only fail at the tool lookup and
/// never at argument validation.
fn retired_tool_arguments(name: &str) -> Value {
    match name {
        "redo" => json!({"steps": 1}),
        "fill_background" => json!({"color": "纯黑"}),
        "move_region" => json!({"x0": 0, "y0": 0, "x1": 0, "y1": 0, "dx": 1, "dy": 0}),
        "draw_motif" => json!({"name": "十字", "x": 0, "y": 0, "color": "纯黑"}),
        "flip_region" => json!({"x0": 0, "y0": 0, "x1": 1, "y1": 0, "axis": "horizontal"}),
        "inspect_canvas" => json!({}),
        "draw_pixels" => json!({"pixels": "0 0 纯黑"}),
        "draw_line" => json!({"x0": 0, "y0": 0, "x1": 1, "y1": 0, "color": "纯黑"}),
        "draw_rect" => json!({"x0": 0, "y0": 0, "x1": 1, "y1": 1, "color": "纯黑", "fill": true}),
        "draw_triangle" => {
            json!({"x0": 0, "y0": 0, "x1": 1, "y1": 0, "x2": 0, "y2": 1, "color": "纯黑", "fill": true})
        }
        "draw_circle" => json!({"x": 0, "y": 0, "diameter": 2, "color": "纯黑", "fill": true}),
        "draw_ellipse" => {
            json!({"x": 0, "y": 0, "width": 2, "height": 2, "color": "纯黑", "fill": true})
        }
        "draw_diamond" => {
            json!({"cx": 1, "cy": 1, "rx": 1, "ry": 1, "color": "纯黑", "fill": true})
        }
        "draw_curve" => json!({"points": [[0, 0], [3, 3]], "color": "纯黑"}),
        "flood_fill" => json!({"x": 0, "y": 0, "color": "纯黑"}),
        "replace_color" => json!({"from": "H2", "to": "纯黑"}),
        "copy_region" => json!({"x0": 0, "y0": 0, "x1": 0, "y1": 0, "dx": 1, "dy": 0}),
        other => panic!("no retired arguments for {other}"),
    }
}

/// How a `tools/call` failed, as an observable failure class: a JSON-RPC error
/// carries its code, a tool error is `tool`. A success has no failure class.
fn failure_kind(response: &Value) -> String {
    if let Some(error) = response.get("error") {
        return format!("jsonrpc:{}", error["code"]);
    }
    if response["result"]["isError"] == true {
        return "tool".to_string();
    }
    panic!("the call unexpectedly succeeded: {response}");
}

/// #56 (T1) / #66 (T3) / #68 (T5) / #69 (T6) / #65 (T2) / #70 (T7):
/// `draw_batch` runs exactly the eighteen kept op types — and a removed op
/// type (`motif` / `fill_background` / `move_region` / `flip_region`) is
/// rejected as an unknown operation, so a batch holding one executes nothing
/// at all and records no undo step.
#[test]
fn stdio_draw_batch_accepts_eighteen_ops_and_rejects_removed_op_types() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);

    // All eighteen kept op types execute in one ordered batch: one undo step.
    let all = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"sprites":{"方块":{"legend":{"a":"纯黑"},"rows":["a"]}},"ops":[
            {"type":"pixels","pixels":"0 0 纯黑"},
            {"type":"line","x0":1,"y0":0,"x1":3,"y1":0,"color":"纯黑"},
            {"type":"rect","x0":0,"y0":1,"x1":3,"y1":3,"color":"F5","fill":true},
            {"type":"triangle","x0":4,"y0":0,"x1":7,"y1":0,"x2":4,"y2":3,"color":"A4","fill":false},
            {"type":"circle","x":0,"y":4,"diameter":4,"color":"H7","fill":true},
            {"type":"ellipse","x":4,"y":4,"width":4,"height":2,"color":"B5","fill":true},
            {"type":"diamond","x":5,"y":5,"width":3,"height":3,"color":"C4","fill":false},
            {"type":"curve","points":[[0,7],[3,6],[7,7]],"color":"H7"},
            {"type":"grid","x":0,"y":6,"legend":{"a":"纯黑"},"rows":["a.a"]},
            {"type":"polygon","points":[[5,0],[7,2],[5,3]],"color":"A4","fill":true},
            {"type":"rounded_rect","x0":4,"y0":4,"x1":6,"y1":6,"radius":1,"color":"C4","fill":false},
            {"type":"flood_fill","x":7,"y":7,"color":"A4"},
            {"type":"replace_color","from":"纯黑","to":"F5"},
            {"type":"copy_region","x0":0,"y0":0,"x1":0,"y1":0,"dx":0,"dy":0},
            {"type":"mirror","axis":"horizontal"},
            {"type":"outline","color":"纯黑"},
            {"type":"sprite","name":"方块","x":7,"y":6},
            {"type":"symmetry","axis":"x","center_x":3.5,"ops":[{"type":"pixels","pixels":"0 7 正红"}]}
        ]}}),
    );
    assert_ne!(all["isError"], true, "{all}");
    let text = all["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("批量已执行 19 步"), "{text}");
    assert_ne!(response_png(&all), blank);
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), blank);

    // Each removed op type is rejected as an unknown operation — the batch
    // holds a valid pixels op ahead of it, yet neither paints nor records.
    let mut id = 5u64;
    for removed in ["motif", "fill_background", "move_region", "flip_region"] {
        let mut op = json!({"pixels": "0 0 纯黑"});
        op.as_object_mut()
            .unwrap()
            .insert("type".into(), json!(removed));
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_batch","arguments":{"ops":[
                {"type":"pixels","pixels":"0 0 纯黑"},
                op
            ]}}),
        );
        id += 1;
        assert!(tool_failed(&response), "{removed} -> {response}");
        let text = failure_text(&response);
        assert!(text.contains("unknown variant"), "{removed} -> {text}");
        assert!(text.contains(removed), "{removed} -> {text}");
    }

    // The whole batch never executed: the canvas is still blank and there is
    // not a single undo step to take.
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"removed-ops","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), blank);
    let empty = process.exchange(id + 1, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #69 (T6): `mirror` and `outline` run end to end over the protocol layer —
/// `create_canvas` initial ops mirror-copy a bead and ring it, `draw_batch`
/// mixes both ops with other steps in one undo step, a fully clipped mirror
/// target warns while a zero-change outline stays quiet, illegal axis /
/// connectivity / center values aggregate at their 1-based step numbers and
/// leave the picture untouched, and the tool docs describe the mirror-copy
/// wording (never an in-place flip) plus the outline's connectivity,
/// background and one-cell ring rules.
#[test]
fn stdio_mirror_and_outline_ops_run_end_to_end() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let red = [0xFCu8, 0x3D, 0x46, 255];
    let black = [0u8, 0, 0, 255];

    // `create_canvas` initial ops accept both operations: a 5×1 empty canvas
    // stamps (0,0), mirror-copies it to (4,0) at center 2.0 (center2 = 4) and
    // rings both beads with a 4-connected outline over the empty background.
    // The initial picture is no undo step.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":5,"height":1,"palette":"221","background":"empty","preview":"pixel","ops":[
            {"type":"pixels","pixels":"0 0 正红"},
            {"type":"mirror","axis":"horizontal","center":2.0},
            {"type":"outline","color":"纯黑"}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = tool_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    // Hand-derived row: F2 H7 · H7 F2 — the ring sits on each bead's inner
    // side only and the middle cell stays 空格 (transparent, not an H2 bead).
    assert_eq!(rgba_at(&initial, 0, 0), red, "source bead");
    assert_eq!(rgba_at(&initial, 4, 0), red, "mirrored bead");
    assert_eq!(rgba_at(&initial, 1, 0), black, "ring of (0,0)");
    assert_eq!(rgba_at(&initial, 3, 0), black, "ring of (4,0)");
    assert_eq!(rgba_at(&initial, 2, 0)[3], 0, "the middle stays 空格");

    // `draw_batch` mixes `pixels`, `outline` and `mirror` as one undo step:
    // step 2's outline finds no ring cell left, step 3's mirror hits an
    // already symmetric row — neither warns, the batch records one step.
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"pixels","pixels":"2 0 正红"},
            {"type":"outline","color":"纯黑","connectivity":8},
            {"type":"mirror","axis":"horizontal","center":2.0}
        ]}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量已执行 3 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    assert!(!text.contains("非阻塞警告"), "{text}");
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(tool_png(&undone), initial_png);

    // A mirror whose whole target clips out warns with its 1-based step; a
    // zero-change outline stays quiet. The zero-write batch records no step.
    let warned = process.request(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"none","ops":[
            {"type":"mirror","axis":"horizontal","center":0.0,"x0":3,"y0":0,"x1":3,"y1":0},
            {"type":"outline","color":"纯黑","background":"H2"}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步（mirror）"), "{text}");
    assert!(!text.contains("第 2 步"), "{text}");
    assert!(text.contains("可撤回 0 步"), "{text}");

    // Illegal mirror/outline parameters aggregate at their step numbers and
    // leave the picture untouched.
    let rejected = process.exchange(
        6,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"mirror","axis":"diagonal"},
            {"type":"outline","color":"纯黑","connectivity":5},
            {"type":"mirror","axis":"vertical","center":0.25}
        ]}}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(
        text.contains("批量预校验未通过，整批已拒绝，画布与 undo 历史不变："),
        "{text}"
    );
    assert!(text.contains("- 第 1 步（mirror）："), "{text}");
    assert!(
        text.contains("axis 只能是 horizontal 或 vertical"),
        "{text}"
    );
    assert!(text.contains("- 第 2 步（outline）："), "{text}");
    assert!(text.contains("connectivity 只能是 4 或 8"), "{text}");
    assert!(text.contains("- 第 3 步（mirror）："), "{text}");
    assert!(text.contains("0.5 的整数倍"), "{text}");
    let still = process.request(
        7,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-mirror","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), initial_png);

    // The tool docs describe both ops: the mirror-copy wording keeps the source
    // (never an in-place flip), and the outline documents connectivity,
    // background and the one-cell ring. #75 (T3): the slim `create_canvas`
    // description names the ops and defers the contract to `draw_batch`.
    let listed = process.request(8, "tools/list", json!({}));
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "18 种操作",
        "mirror",
        "镜像复制",
        "轴线另一侧",
        "源区域保留",
        "skip_empty",
        "center",
        "outline",
        "connectivity",
        "background",
        "1 格宽",
        "symmetry",
    ] {
        assert!(
            batch.contains(phrase),
            "{phrase} missing from draw_batch: {batch}"
        );
    }
    let create = tool(&listed, "create_canvas")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in ["18 种操作", "mirror", "outline"] {
        assert!(
            create.contains(phrase),
            "{phrase} missing from create_canvas: {create}"
        );
    }
    for name in ["create_canvas", "draw_batch"] {
        let description = tool(&listed, name)["description"]
            .as_str()
            .unwrap_or_default();
        assert!(
            !description.contains("原地翻转"),
            "{name} must not describe mirror as an in-place flip: {description}"
        );
    }
    let docs = tempfile::tempdir().expect("instructions output directory");
    let mut fresh = Process::spawn(
        docs.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            docs.path().as_os_str(),
        ],
    );
    let initialized = fresh.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mirror-doc-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    // #75 (T3): the slim instructions name both ops in the eighteen-op list and
    // leave the contract detail to the `draw_batch` description asserted above.
    for phrase in ["18 种操作", "mirror", "outline", "symmetry"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
    assert!(
        !instructions.contains("原地翻转"),
        "instructions must not describe mirror as an in-place flip: {instructions}"
    );
}

/// #64 (T1): `grid` runs end to end over the protocol layer — `create_canvas`
/// initial ops stamp a legend-mapped character matrix, `draw_batch` mixes a
/// flipping, scaling grid with other ops and undoes as one step, a ragged
/// matrix and an unknown legend value are aggregated at their step numbers and
/// leave the picture untouched, a fully clipped grid warns without failing, and
/// the tool docs describe the `grid` op and its budgets — kept distinct from
/// the `preview: "grid"` grid preview mode.
#[test]
fn stdio_grid_op_stamps_a_character_matrix_end_to_end() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let black = [0, 0, 0];
    let red = [0xFC, 0x3D, 0x46];
    let white = [254, 255, 255];

    // `create_canvas` initial ops accept `grid`: one call draws the matrix and
    // the initial picture is no undo step.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel","ops":[
            {"type":"grid","x":0,"y":0,"legend":{"a":"纯黑","b":"正红"},"rows":["ab","ba"]}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = response_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgb8();
    assert_eq!(cell(&initial, 0, 0), black);
    assert_eq!(cell(&initial, 1, 0), red);
    assert_eq!(cell(&initial, 0, 1), red);
    assert_eq!(cell(&initial, 1, 1), black);
    assert_eq!(cell(&initial, 2, 0), white);

    // `draw_batch` flips and scales a grid next to other ops in one undo step.
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"grid","x":0,"y":0,"legend":{"a":"纯黑","b":"正红"},"rows":["ab"],"scale":2,"flip_x":true},
            {"type":"pixels","pixels":"3 3 正红"}
        ]}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量已执行 2 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    let drawn_img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgb8();
    // `ab` flipped left-right is `ba`, each cell a 2×2 block: 正红 owns
    // (0,0)-(1,1), 纯黑 (2,0)-(3,1), and the triplet landed on (3,3).
    assert_eq!(cell(&drawn_img, 0, 0), red);
    assert_eq!(cell(&drawn_img, 1, 1), red);
    assert_eq!(cell(&drawn_img, 2, 0), black);
    assert_eq!(cell(&drawn_img, 3, 1), black);
    assert_eq!(cell(&drawn_img, 3, 3), red);
    assert_eq!(cell(&drawn_img, 0, 2), white);

    // One undo restores the initial matrix exactly.
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), initial_png);

    // A ragged matrix and an unknown legend value are aggregated at their
    // 1-based step numbers with candidates, and nothing is drawn.
    let rejected = process.exchange(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"grid","x":0,"y":0,"legend":{"a":"纯黑"},"rows":["a","aa"]},
            {"type":"grid","x":0,"y":0,"legend":{"a":"彩虹"},"rows":["a"]}
        ]}}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(text.contains("批量预校验未通过"), "{text}");
    assert!(text.contains("- 第 1 步（grid）："), "{text}");
    assert!(text.contains("第 2 行"), "{text}");
    assert!(text.contains("- 第 2 步（grid）："), "{text}");
    assert!(text.contains("最接近的候选"), "{text}");
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-grid","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), initial_png);

    // A fully clipped grid warns with its 1-based step number instead of
    // failing, and the second step draws normally.
    let warned = process.request(
        7,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"grid","x":200,"y":200,"legend":{"a":"纯黑"},"rows":["a"]},
            {"type":"pixels","pixels":"3 3 正红"}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步（grid）"), "{text}");
    assert!(!text.contains("第 2 步"), "{text}");

    // The `draw_batch` description documents the `grid` op, its legend and
    // budgets — and says outright that the op is not the `preview: "grid"`
    // preview mode.
    let listed = process.request(8, "tools/list", json!({}));
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "18 种操作",
        "legend",
        "- 清为空格",
        "不是 H2 白豆",
        "16384",
        "65536",
        "flip_x",
        "scale",
        "互不相干",
    ] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
    let create = tool(&listed, "create_canvas")["description"]
        .as_str()
        .unwrap_or_default();
    assert!(create.contains("grid"), "{create}");

    // The server instructions carry the same eighteen-op list with `grid`.
    let docs = tempfile::tempdir().expect("instructions output directory");
    let mut fresh = Process::spawn(
        docs.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            docs.path().as_os_str(),
        ],
    );
    let initialized = fresh.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "grid-doc-test", "version": "1"}
        }),
    );
    // #75 (T3): the slim instructions keep the `grid` disambiguation and leave
    // the budget numbers to the `draw_batch` description asserted above.
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    for phrase in ["18 种操作", "字符点阵", "legend", "互不相干", "symmetry"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
}

/// #65 (T2): `sprites` templates and `sprite` placements run end to end over
/// the protocol layer — `create_canvas` initial ops place one template twice
/// (the fixed rotate → flip → scale order plus a local legend override),
/// `draw_batch` places a scaled template beside another op and undoes as one
/// step, a fully clipped placement warns with its 1-based step while an all-skip
/// template stays quiet, and the initial picture is no undo step.
#[test]
fn stdio_sprite_templates_place_recolor_and_undo_end_to_end() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let red = [0xFCu8, 0x3D, 0x46, 255];
    let black = [0u8, 0, 0, 255];
    let white = [254u8, 255, 255, 255];

    // `create_canvas` initial ops accept `sprites`: the 2×2 template `ab/ba`
    // lands at (0,0) unchanged, and a second placement at (4,0) rotates it
    // clockwise to `ba/ab` and overrides `a` with the local legend (H2).
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","background":"empty","preview":"pixel","sprites":{"心":{"legend":{"a":"正红","b":"纯黑"},"rows":["ab","ba"]}},"ops":[
            {"type":"sprite","name":"心","x":0,"y":0},
            {"type":"sprite","name":"心","x":4,"y":0,"rotate":90,"legend":{"a":"H2"}}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = tool_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    // Hand-derived rows 0-1: F2 H7 · · H7 F2 · · / H7 F2 · · F2 H7 · · — the
    // rotated, recolored placement keeps `b` on the template's 纯黑.
    assert_eq!(rgba_at(&initial, 0, 0), red, "template a");
    assert_eq!(rgba_at(&initial, 1, 0), black, "template b");
    assert_eq!(rgba_at(&initial, 0, 1), black, "template b");
    assert_eq!(rgba_at(&initial, 1, 1), red, "template a");
    assert_eq!(rgba_at(&initial, 4, 0), black, "rotated b");
    assert_eq!(rgba_at(&initial, 5, 0), white, "rotated a with override");
    assert_eq!(rgba_at(&initial, 4, 1), white, "rotated a with override");
    assert_eq!(rgba_at(&initial, 5, 1), black, "rotated b");
    assert_eq!(rgba_at(&initial, 3, 0)[3], 0, "between the placements");

    // `draw_batch` scales one template 2× beside another op in one undo step:
    // `c.` scaled 2× writes a 2×2 正红 block at (0,2)-(1,3).
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","sprites":{"棒":{"legend":{"c":"正红"},"rows":["c."]}},"ops":[
            {"type":"sprite","name":"棒","x":0,"y":2,"scale":2},
            {"type":"pixels","pixels":"3 3 正红"}
        ]}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量已执行 2 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    let drawn_img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgba8();
    for (x, y) in [(0, 2), (1, 2), (0, 3), (1, 3)] {
        assert_eq!(rgba_at(&drawn_img, x, y), red, "scaled block ({x},{y})");
    }
    assert_eq!(rgba_at(&drawn_img, 3, 3), red, "the pixels step");
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), initial_png);

    // A fully clipped placement warns with its 1-based step, an all-skip
    // template stays quiet (it asked for nothing), and the zero-write part of
    // the batch keeps the undo count where it was.
    let warned = process.request(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"none","sprites":{"棒":{"legend":{"c":"正红"},"rows":["c."]},"点":{"rows":[".."]}},"ops":[
            {"type":"sprite","name":"棒","x":200,"y":200,"scale":2},
            {"type":"sprite","name":"点","x":6,"y":0},
            {"type":"pixels","pixels":"6 0 纯黑"}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步（sprite）"), "{text}");
    assert!(!text.contains("第 2 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
}

/// #65 (T2) / ADR-0001: `sprites` templates are strictly request-scoped and
/// validated at request level — the next call cannot reference a previous
/// call's template name, step problems aggregate at their 1-based step numbers
/// with color candidates, and template definition problems (empty name, ragged
/// rows, reserved legend keys, illegal colors — referenced or not) reject the
/// whole request without a step number while the canvas stays untouched.
#[test]
fn stdio_sprite_templates_validate_at_request_level_and_never_cross_calls() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let red = [0xFCu8, 0x3D, 0x46, 255];

    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"221","background":"empty","preview":"pixel","sprites":{"心":{"legend":{"a":"正红"},"rows":["a"]}},"ops":[
            {"type":"sprite","name":"心","x":0,"y":0}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let initial_png = tool_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    assert_eq!(rgba_at(&initial, 0, 0), red, "the initial placement");

    // ADR-0001: the next call carries no `sprites`, so last call's template is
    // gone — an aggregated step error, not a silent skip.
    let stale = process.exchange(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[{"type":"sprite","name":"心","x":2,"y":2}]}}),
    );
    assert!(tool_failed(&stale), "{stale}");
    let text = failure_text(&stale);
    assert!(text.contains("- 第 1 步（sprite）："), "{text}");
    assert!(text.contains("未定义的模板名"), "{text}");
    assert!(text.contains("不跨调用"), "{text}");

    // Sprite step problems aggregate at their 1-based step numbers with
    // candidates, and the whole rejected batch leaves the picture untouched.
    let rejected = process.exchange(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"sprites":{"心":{"legend":{"a":"正红"},"rows":["a"]}},"ops":[
            {"type":"pixels","pixels":"3 3 纯黑"},
            {"type":"sprite","name":"ghost","x":0,"y":0},
            {"type":"sprite","name":"心","x":300,"y":0},
            {"type":"sprite","name":"心","x":0,"y":0,"legend":{"a":"彩虹"}}
        ]}}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(
        text.contains("批量预校验未通过，整批已拒绝，画布与 undo 历史不变："),
        "{text}"
    );
    assert!(text.contains("- 第 2 步（sprite）："), "{text}");
    assert!(text.contains("未定义的模板名"), "{text}");
    assert!(text.contains("- 第 3 步（sprite）："), "{text}");
    assert!(text.contains("坐标超出允许范围"), "{text}");
    assert!(text.contains("- 第 4 步（sprite）："), "{text}");
    assert!(text.contains("未知颜色「彩虹」"), "{text}");
    assert!(text.contains("最接近的候选"), "{text}");

    // Template definition problems reject the whole request before any step
    // runs — without a step number — even when no step references the template.
    let empty_name = process.exchange(
        5,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"221","sprites":{"":{"legend":{"a":"正红"},"rows":["a"]}},"ops":[{"type":"pixels","pixels":"0 0 正红"}]}}),
    );
    assert!(tool_failed(&empty_name), "{empty_name}");
    let text = failure_text(&empty_name);
    assert!(text.contains("模板名"), "{text}");
    assert!(text.contains("执行前整批拒绝"), "{text}");
    assert!(!text.contains("第 1 步"), "{text}");

    let ragged = process.exchange(
        6,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"sprites":{"坏":{"legend":{"a":"纯黑"},"rows":["a","aa"]}},"ops":[{"type":"pixels","pixels":"3 3 纯黑"}]}}),
    );
    assert!(tool_failed(&ragged), "{ragged}");
    let text = failure_text(&ragged);
    assert!(text.contains("行宽不一致"), "{text}");
    assert!(text.contains("模板「坏」"), "{text}");
    assert!(text.contains("执行前整批拒绝"), "{text}");
    assert!(!text.contains("第 1 步"), "{text}");

    let reserved = process.exchange(
        7,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"sprites":{"t":{"legend":{".":"纯黑"},"rows":["a"]}},"ops":[{"type":"pixels","pixels":"3 3 纯黑"}]}}),
    );
    assert!(tool_failed(&reserved), "{reserved}");
    let text = failure_text(&reserved);
    assert!(text.contains("legend 的键"), "{text}");
    assert!(!text.contains("第 1 步"), "{text}");

    // An unreferenced template with an illegal color is no silent error: the
    // request-level rejection carries the usual candidates.
    let unreferenced = process.exchange(
        8,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"sprites":{"t":{"legend":{"a":"彩虹"},"rows":["a"]}},"ops":[{"type":"pixels","pixels":"3 3 纯黑"}]}}),
    );
    assert!(tool_failed(&unreferenced), "{unreferenced}");
    let text = failure_text(&unreferenced);
    assert!(text.contains("未知颜色「彩虹」"), "{text}");
    assert!(text.contains("最接近的候选"), "{text}");
    assert!(!text.contains("第 1 步"), "{text}");

    // Every rejection left the canvas untouched.
    let still = process.request(
        9,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-sprite","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), initial_png);

    // The docs describe the request-scoped templates, the fixed transform
    // order and the shared budget. #75 (T3): the slim `create_canvas`
    // description names the template parameters and defers the transform
    // contract to `draw_batch`.
    let listed = process.request(10, "tools/list", json!({}));
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "18 种操作",
        "sprite",
        "sprites",
        "模板",
        "64",
        "rotate",
        "顺时针",
        "flip_x",
        "scale",
        "legend",
        "不跨调用",
        "- 清为空格",
        "不是 H2 白豆",
        "65536",
    ] {
        assert!(
            batch.contains(phrase),
            "{phrase} missing from draw_batch: {batch}"
        );
    }
    let create = tool(&listed, "create_canvas")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in ["18 种操作", "sprite", "sprites", "模板"] {
        assert!(
            create.contains(phrase),
            "{phrase} missing from create_canvas: {create}"
        );
    }
    let docs = tempfile::tempdir().expect("instructions output directory");
    let mut fresh = Process::spawn(
        docs.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            docs.path().as_os_str(),
        ],
    );
    let initialized = fresh.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "sprite-doc-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    // #75 (T3): the slim instructions name the templates in the workflow and
    // leave the transform order to the `draw_batch` description asserted above.
    for phrase in ["18 种操作", "sprite", "sprites", "模板"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
}

/// #66 (T3): `polygon` runs end to end over the protocol layer — `create_canvas`
/// initial ops stamp the even-odd cell-center fill, `draw_batch` strokes the
/// closed vertex ring and hollows cells with `-` (空格, never H2) in one undo
/// step, short / oversized / out-of-range / unknown-color polygons are
/// aggregated at their 1-based step numbers with candidates and leave the
/// picture untouched, a fully clipped polygon warns without failing, and the
/// tool docs list the `polygon` op with its vertex rules.
#[test]
fn stdio_polygon_op_fills_strokes_and_hollows_end_to_end() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let black = [0u8, 0, 0, 255];
    let red = [0xFCu8, 0x3D, 0x46, 255];

    // `create_canvas` initial ops accept `polygon`: the right triangle fills
    // `####/###./##../#...` over an empty background and the initial picture
    // is no undo step.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","background":"empty","preview":"pixel","ops":[
            {"type":"polygon","points":[[0,0],[4,0],[0,4]],"color":"纯黑","fill":true}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = response_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    for (x, y) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (0, 1),
        (1, 1),
        (2, 1),
        (0, 2),
        (1, 2),
        (0, 3),
    ] {
        assert_eq!(rgba_at(&initial, x, y), black, "fill ({x},{y})");
    }
    assert_eq!(rgba_at(&initial, 3, 1)[3], 0, "outside the fill");
    assert_eq!(
        rgba_at(&initial, 7, 7)[3],
        0,
        "empty background stays empty"
    );

    // `draw_batch` strokes the closed ring, fills a band and hollows three
    // cells with `-` — 12 + 24 + 3 written cells in one undo step.
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"polygon","points":[[4,0],[7,0],[7,3],[4,3]],"color":"正红","fill":false},
            {"type":"polygon","points":[[0,5],[8,5],[8,8],[0,8]],"color":"纯黑","fill":true},
            {"type":"polygon","points":[[2,6],[5,6],[5,7],[2,7]],"color":"-","fill":true}
        ]}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量已执行 3 步"), "{text}");
    assert!(text.contains("共绘制 39 个格"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    let drawn_img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgba8();
    // The ring is the hollow 4×4 square outline in 正红 …
    for (x, y) in [
        (4, 0),
        (5, 0),
        (6, 0),
        (7, 0),
        (7, 1),
        (7, 2),
        (7, 3),
        (6, 3),
        (5, 3),
        (4, 3),
        (4, 1),
        (4, 2),
    ] {
        assert_eq!(rgba_at(&drawn_img, x, y), red, "ring ({x},{y})");
    }
    assert_eq!(rgba_at(&drawn_img, 5, 1)[3], 0, "the ring stays hollow");
    // …the band fills rows 5..7 …
    for x in 0..8 {
        assert_eq!(rgba_at(&drawn_img, x, 5), black, "band row 5");
        assert_eq!(rgba_at(&drawn_img, x, 7), black, "band row 7");
    }
    for x in [0, 1, 5, 6, 7] {
        assert_eq!(rgba_at(&drawn_img, x, 6), black, "band row 6");
    }
    // …and the `-` step hollows (2..4, 6) to 空格, not an H2 bead.
    for x in 2..=4 {
        assert_eq!(rgba_at(&drawn_img, x, 6)[3], 0, "hollowed ({x},6)");
    }

    // One undo restores the initial triangle exactly.
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), initial_png);

    // Illegal polygons are aggregated at their 1-based step numbers with
    // candidates and bounds named — and the whole rejected batch leaves the
    // picture untouched.
    let mut huge = vec![json!([0, 0]), json!([2, 0]), json!([2, 2])];
    huge.extend(std::iter::repeat_n(json!([0, 2]), 1022));
    assert_eq!(huge.len(), 1025);
    let rejected = process.exchange(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":"1 1 纯黑"},
            {"type":"polygon","points":[[0,0],[2,0]],"color":"纯黑","fill":true},
            {"type":"polygon","points":[[0,0],[2,0],[0,2]],"color":"彩虹","fill":true},
            {"type":"polygon","points":[[300,0],[310,0],[300,10]],"color":"纯黑","fill":true},
            {"type":"polygon","points": huge, "color":"纯黑","fill":true}
        ]}}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(text.contains("批量预校验未通过"), "{text}");
    assert!(text.contains("- 第 2 步（polygon）："), "{text}");
    assert!(text.contains("至少需要 3 个顶点"), "{text}");
    assert!(text.contains("- 第 3 步（polygon）："), "{text}");
    assert!(text.contains("最接近的候选"), "{text}");
    assert!(text.contains("- 第 4 步（polygon）："), "{text}");
    assert!(text.contains("坐标超出允许范围"), "{text}");
    assert!(text.contains("- 第 5 步（polygon）："), "{text}");
    assert!(text.contains("最多允许 1024 个顶点"), "{text}");
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-polygon","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), initial_png);

    // A fully clipped polygon warns with its 1-based step number instead of
    // failing, and the second step draws normally.
    let warned = process.request(
        7,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"polygon","points":[[200,200],[220,200],[200,220]],"color":"纯黑","fill":true},
            {"type":"pixels","pixels":"7 0 纯黑"}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步（polygon）"), "{text}");
    assert!(!text.contains("第 2 步"), "{text}");

    // The docs list the eighteen ops with `polygon` and its vertex rules.
    let listed = process.request(8, "tools/list", json!({}));
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "18 种操作",
        "polygon",
        "3 到 1024",
        "奇偶",
        "- 清为空格",
        "不是 H2 白豆",
    ] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
    let create = tool(&listed, "create_canvas")["description"]
        .as_str()
        .unwrap_or_default();
    assert!(create.contains("polygon"), "{create}");
    assert!(create.contains("18 种操作"), "{create}");

    let docs = tempfile::tempdir().expect("instructions output directory");
    let mut fresh = Process::spawn(
        docs.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            docs.path().as_os_str(),
        ],
    );
    let initialized = fresh.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "polygon-doc-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    // #75 (T3): the slim instructions steer the flat-fill use of `polygon` and
    // leave the vertex rules to the `draw_batch` description asserted above.
    for phrase in ["18 种操作", "polygon", "闭合", "symmetry"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
}

/// #68 (T5): `rounded_rect` runs end to end over the protocol layer —
/// `create_canvas` initial ops stamp the pixel-circle corner fill, `draw_batch`
/// hollows cells with `-` (空格, never H2) and strokes the 1-cell outline with a
/// thick brush in one undo step, out-of-range corners and unknown colors are
/// aggregated at their 1-based step numbers with candidates and leave the
/// picture untouched, a fully clipped rounded rect warns without failing, and
/// the tool docs list the `rounded_rect` op with its radius rules.
#[test]
fn stdio_rounded_rect_op_rounds_corners_and_undoes_end_to_end() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let black = [0u8, 0, 0, 255];
    let red = [0xFCu8, 0x3D, 0x46, 255];

    // `create_canvas` initial ops accept `rounded_rect`: the 8×8 fill with
    // `radius` 3 keeps `.######.` on the first and last row and a full
    // `########` in between, and the initial picture is no undo step.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","background":"empty","preview":"pixel","ops":[
            {"type":"rounded_rect","x0":0,"y0":0,"x1":7,"y1":7,"radius":3,"color":"纯黑","fill":true}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = response_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    for (x, y) in [
        (1, 0),
        (6, 0),
        (0, 1),
        (0, 6),
        (3, 3),
        (1, 7),
        (6, 7),
        (7, 1),
    ] {
        assert_eq!(rgba_at(&initial, x, y), black, "fill ({x},{y})");
    }
    for (x, y) in [(0, 0), (7, 0), (0, 7), (7, 7)] {
        assert_eq!(rgba_at(&initial, x, y)[3], 0, "corner notch ({x},{y})");
    }

    // `draw_batch` hollows the 4×4 `radius` 2 box (the pixel circle of
    // diameter 4) with `-` and strokes the plain rounded rect with a 2×2
    // brush — 12 + 8 written cells in one undo step.
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"rounded_rect","x0":2,"y0":2,"x1":5,"y1":5,"radius":2,"color":"-","fill":true},
            {"type":"rounded_rect","x0":0,"y0":6,"x1":2,"y1":7,"radius":0,"color":"正红","fill":false,"brush":2}
        ]}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量已执行 2 步"), "{text}");
    assert!(text.contains("共绘制 20 个格"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    let drawn_img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgba8();
    for (x, y) in [
        (3, 2),
        (4, 2),
        (2, 3),
        (5, 3),
        (2, 4),
        (5, 4),
        (3, 5),
        (4, 5),
    ] {
        assert_eq!(rgba_at(&drawn_img, x, y)[3], 0, "hollowed ({x},{y})");
    }
    assert_eq!(rgba_at(&drawn_img, 2, 2), black, "the corner notch stays");
    for (x, y) in [(0, 6), (3, 6), (0, 7), (3, 7)] {
        assert_eq!(rgba_at(&drawn_img, x, y), red, "brush stroke ({x},{y})");
    }

    // One undo restores the initial fill exactly.
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), initial_png);

    // Out-of-range corners and an unknown color are aggregated at their
    // 1-based step numbers with candidates and bounds named — and the whole
    // rejected batch leaves the picture untouched.
    let rejected = process.exchange(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":"4 4 正红"},
            {"type":"rounded_rect","x0":300,"y0":0,"x1":310,"y1":10,"radius":2,"color":"纯黑","fill":true},
            {"type":"rounded_rect","x0":0,"y0":0,"x1":3,"y1":3,"radius":1,"color":"彩虹","fill":true}
        ]}}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(text.contains("批量预校验未通过"), "{text}");
    assert!(text.contains("- 第 2 步（rounded_rect）："), "{text}");
    assert!(text.contains("坐标超出允许范围"), "{text}");
    assert!(text.contains("- 第 3 步（rounded_rect）："), "{text}");
    assert!(text.contains("最接近的候选"), "{text}");
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-rounded-rect","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), initial_png);

    // A fully clipped rounded rect warns with its 1-based step number instead
    // of failing, and the second step draws normally.
    let warned = process.request(
        7,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"rounded_rect","x0":200,"y0":200,"x1":210,"y1":210,"radius":2,"color":"纯黑","fill":true},
            {"type":"pixels","pixels":"7 0 纯黑"}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步（rounded_rect）"), "{text}");
    assert!(!text.contains("第 2 步"), "{text}");

    // The docs list the eighteen ops with `rounded_rect` and its radius rules.
    let listed = process.request(8, "tools/list", json!({}));
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "18 种操作",
        "rounded_rect",
        "反序自动归一化",
        "钳位",
        "radius 为 0",
        "- 清为空格",
        "不是 H2 白豆",
    ] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
    let create = tool(&listed, "create_canvas")["description"]
        .as_str()
        .unwrap_or_default();
    assert!(create.contains("rounded_rect"), "{create}");
    assert!(create.contains("18 种操作"), "{create}");

    let docs = tempfile::tempdir().expect("instructions output directory");
    let mut fresh = Process::spawn(
        docs.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            docs.path().as_os_str(),
        ],
    );
    let initialized = fresh.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "rounded-rect-doc-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    // #75 (T3): the slim instructions steer the flat-fill use of
    // `rounded_rect` and leave the radius rules to the `draw_batch` description
    // asserted above.
    for phrase in ["18 种操作", "rounded_rect", "symmetry"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
}

/// #56 (T1) / #55 / #73 (T1): the server instructions, the six tool
/// descriptions and the `create_canvas` guidance text describe only the kept
/// capabilities — no retired tool, no retired op type and no single-stroke
/// tool is named any more — and the `draw_batch` description still steers one
/// call per multiple strokes.
#[test]
fn stdio_instructions_and_descriptions_only_describe_kept_capabilities() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "copy-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let listed = process.request(2, "tools/list", json!({}));

    let mut copy = initialized["instructions"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    for name in [
        "create_canvas",
        "list_colors",
        "match_colors",
        "draw_batch",
        "undo",
        "save_image",
    ] {
        copy.push('\n');
        copy.push_str(
            tool(&listed, name)["description"]
                .as_str()
                .unwrap_or_default(),
        );
    }
    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"221"}}),
    );
    copy.push('\n');
    copy.push_str(created["content"][0]["text"].as_str().unwrap_or_default());

    // Retired tools, retired op types and the retired single-stroke tools.
    let retired = [
        "redo",
        "fill_background",
        "move_region",
        "flip_region",
        "inspect_canvas",
        "draw_motif",
        "motif",
        "draw_pixels",
        "draw_line",
        "draw_rect",
        "draw_triangle",
        "draw_circle",
        "draw_ellipse",
        "draw_diamond",
        "draw_curve",
    ];
    for name in retired {
        assert!(!copy.contains(name), "{name} still mentioned in: {copy}");
    }

    // #70 (T7) / #75 (T3): the kept surface stays documented — the symmetric
    // scope and its sub-operation rules are named, and no out-of-scope drawing
    // ability (gradient / dithering / pixel text) is ever promised. Dithering
    // may only appear as the flat-shading prohibition 「避免抖动」.
    for phrase in ["symmetry", "axis", "center_x", "嵌套不超过 2 层"] {
        assert!(copy.contains(phrase), "{phrase} missing from: {copy}");
    }
    for out_of_scope in ["gradient", "dither", "渐变", "像素文字"] {
        assert!(
            !copy.contains(out_of_scope),
            "{out_of_scope} promised in: {copy}"
        );
    }
    assert!(
        copy.contains("避免抖动"),
        "flat-shading prohibition missing from: {copy}"
    );
    for (start, _) in copy.match_indices("抖动") {
        assert!(
            copy[..start].ends_with("避免"),
            "dithering promised instead of avoided in: {copy}"
        );
    }

    // The batch description still steers one call per multiple strokes.
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    assert!(batch.contains("多笔"), "{batch}");
    assert!(batch.contains("一次"), "{batch}");
}

/// #41 / #56 / #66 (T3) / #68 (T5) / #69 (T6) / #65 (T2) / #70 (T7): every
/// field of every `draw_batch` op still carries a Chinese `description`, and
/// the eighteen kept op wire names stay frozen.
#[test]
fn stdio_tools_list_describes_every_batch_op_field_in_chinese() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));
    let input = &tool(&listed, "draw_batch")["inputSchema"];
    let variants = batch_ops(input);
    assert_eq!(variants.len(), 18, "{input}");

    // The wire names of the op discriminators stay frozen.
    let kept_ops = [
        "pixels",
        "line",
        "rect",
        "triangle",
        "circle",
        "ellipse",
        "diamond",
        "curve",
        "grid",
        "polygon",
        "rounded_rect",
        "flood_fill",
        "replace_color",
        "copy_region",
        "mirror",
        "outline",
        "sprite",
        "symmetry",
    ];
    let mut seen = Vec::new();
    for op in &variants {
        let tag = op["properties"]["type"]["const"]
            .as_str()
            .expect("type const");
        seen.push(tag);
        let description = op["description"].as_str().unwrap_or_default();
        assert!(
            has_chinese(description),
            "{tag} op description lost: {description}"
        );
        let mut fields = 0;
        for (name, property) in op["properties"].as_object().expect("op properties") {
            if name == "type" {
                continue;
            }
            fields += 1;
            let description = property["description"].as_str().unwrap_or_default();
            assert!(!description.is_empty(), "{tag}.{name} lost its description");
            assert!(
                has_chinese(description),
                "{tag}.{name} description is not Chinese: {description}"
            );
        }
        assert!(fields > 0, "{tag} declared no payload fields");
    }
    // #67 (T4): the `curve` payload freezes its field set to the sampled-path
    // contract — points, color, the optional closed-fill flag and the stroke
    // brush — so a drifted `fill` cannot pass silently.
    let curve = op_variant(&variants, "curve");
    let mut curve_fields: Vec<&str> = curve["properties"]
        .as_object()
        .expect("curve properties")
        .keys()
        .map(String::as_str)
        .filter(|name| *name != "type")
        .collect();
    curve_fields.sort_unstable();
    assert_eq!(curve_fields, ["brush", "color", "fill", "points"]);
    // #70 (T7): the `symmetry` payload freezes its field set to the scope
    // contract — the axis, the two half-integer centers and the recursive
    // sub-operation list.
    let symmetry = op_variant(&variants, "symmetry");
    let mut symmetry_fields: Vec<&str> = symmetry["properties"]
        .as_object()
        .expect("symmetry properties")
        .keys()
        .map(String::as_str)
        .filter(|name| *name != "type")
        .collect();
    symmetry_fields.sort_unstable();
    assert_eq!(symmetry_fields, ["axis", "center_x", "center_y", "ops"]);
    seen.sort_unstable();
    let mut expected: Vec<&str> = kept_ops.to_vec();
    expected.sort_unstable();
    assert_eq!(seen, expected);
}

/// #41 / #56 / #55 / #73 / #78 (T1): the JSON Schemas on the wire carry
/// machine-readable bounds — the single-pack `palette` enum `["221"]`, the
/// 1..=128 canvas sides, the diameter and ellipse sides of at least 1 (without
/// the wrong 128 bound), the `brush` enum, `points` / `ops` length bounds,
/// `steps >= 1` and `match_colors`' `colors` 1..=64 / `top_k` 1..=10 — on the
/// six tools and inside the `draw_batch` op payloads alike,
/// `additionalProperties: false` survives, and the constraints stay
/// declarations only: the runtime still accepts exactly the free-string
/// `palette` values, so a deprecated `"24"` reaches the tool layer and answers
/// with the clear 色卡包 error instead of a generic deserialization failure.
#[test]
fn stdio_tools_list_declares_machine_readable_schema_constraints() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    for name in ["create_canvas", "list_colors", "match_colors"] {
        let input = &tool(&listed, name)["inputSchema"];
        let palette = resolve(input, &input["properties"]["palette"]);
        assert_eq!(palette["enum"], json!(["221"]), "{name}: {palette}");
        // #78 (T1): the schema text is single-pack wording too — the removed
        // 24 / 144 tables never show up in the published description.
        let description = palette["description"].as_str().unwrap_or_default();
        assert!(!description.contains("24"), "{name}: {description}");
        assert!(!description.contains("144"), "{name}: {description}");
    }

    // #46: `list_colors` publishes the `series` filter with its nine legal MARD
    // letters and a Chinese field description, and `deny_unknown_fields` stays
    // `additionalProperties: false`.
    let list_colors = &tool(&listed, "list_colors")["inputSchema"];
    let series = resolve(list_colors, &list_colors["properties"]["series"]);
    assert_eq!(series["type"], "string", "{series}");
    assert_eq!(
        series["enum"],
        json!(["A", "B", "C", "D", "E", "F", "G", "H", "M"]),
        "{series}"
    );
    assert!(
        has_chinese(series["description"].as_str().unwrap_or_default()),
        "{series}"
    );
    assert_eq!(list_colors["additionalProperties"], false, "{list_colors}");

    // #55 / #73 (T1): `match_colors` publishes the machine-readable bounds of
    // the perceptual match — `colors` 1..=64 items, `top_k` 1..=10 — with a
    // Chinese description on every field and a strict request body.
    let match_colors = &tool(&listed, "match_colors")["inputSchema"];
    let colors = resolve(match_colors, &match_colors["properties"]["colors"]);
    assert_eq!(colors["type"], "array", "{colors}");
    assert_eq!(colors["minItems"], 1, "{colors}");
    assert_eq!(colors["maxItems"], 64, "{colors}");
    let top_k = resolve(match_colors, &match_colors["properties"]["top_k"]);
    assert_eq!(top_k["type"], "integer", "{top_k}");
    assert_eq!(top_k["minimum"], 1, "{top_k}");
    assert_eq!(top_k["maximum"], 10, "{top_k}");
    for field in ["colors", "palette", "top_k"] {
        let schema = &match_colors["properties"][field];
        assert!(
            has_chinese(schema["description"].as_str().unwrap_or_default()),
            "{field}: {schema}"
        );
    }
    assert_eq!(
        match_colors["additionalProperties"], false,
        "{match_colors}"
    );

    let create = &tool(&listed, "create_canvas")["inputSchema"];
    for name in ["width", "height"] {
        let side = &create["properties"][name];
        assert_eq!(side["minimum"], 1, "{name}: {side}");
        assert_eq!(side["maximum"], 128, "{name}: {side}");
    }

    let batch = &tool(&listed, "draw_batch")["inputSchema"];
    let variants = batch_ops(batch);

    // #56: the single-stroke shapes publish their bounds inside the
    // `draw_batch` op payloads now — the >= 1 diameter and ellipse sides
    // (without the wrong 128 bound).
    let diameter = &op_variant(&variants, "circle")["properties"]["diameter"];
    assert_eq!(diameter["minimum"], 1, "{diameter}");
    // Values above 512 clamp at runtime instead of being rejected, so neither
    // the diameter nor the ellipse sides declare a maximum (never 128).
    assert!(diameter.get("maximum").is_none(), "{diameter}");
    for name in ["width", "height"] {
        let side = &op_variant(&variants, "ellipse")["properties"][name];
        assert_eq!(side["minimum"], 1, "{name}: {side}");
        assert!(side.get("maximum").is_none(), "{name}: {side}");
    }

    for tag in [
        "pixels",
        "line",
        "rect",
        "triangle",
        "circle",
        "ellipse",
        "diamond",
        "curve",
        "polygon",
        "rounded_rect",
    ] {
        let brush = &op_variant(&variants, tag)["properties"]["brush"];
        assert_eq!(brush["enum"], json!([1, 2, 4, 8]), "{tag}: {brush}");
    }

    let points = &op_variant(&variants, "curve")["properties"]["points"];
    assert_eq!(points["minItems"], 2, "{points}");
    assert_eq!(points["maxItems"], 1024, "{points}");

    // #67 (T4): `curve.fill` publishes the machine-readable boolean with the
    // false default spelled out in its Chinese description.
    let fill = &op_variant(&variants, "curve")["properties"]["fill"];
    assert_eq!(fill["type"], "boolean", "{fill}");
    let fill_description = fill["description"].as_str().unwrap_or_default();
    assert!(has_chinese(fill_description), "{fill}");
    assert!(fill_description.contains("默认 false"), "{fill}");

    let ops = &batch["properties"]["ops"];
    assert_eq!(ops["minItems"], 1, "{ops}");
    assert_eq!(ops["maxItems"], 1024, "{ops}");

    // #58 (T3): `create_canvas`'s optional initial `ops` shares the batch
    // bounds (1..=1024 steps), both `create_canvas` and `draw_batch` publish the
    // `preview` enum `pixel` / `grid` / `none` with a Chinese field
    // description, and the strict field sets stay `additionalProperties: false`.
    let create_ops = &create["properties"]["ops"];
    assert_eq!(create_ops["minItems"], 1, "{create_ops}");
    assert_eq!(create_ops["maxItems"], 1024, "{create_ops}");
    for name in ["create_canvas", "draw_batch"] {
        let input = &tool(&listed, name)["inputSchema"];
        let preview = &input["properties"]["preview"];
        assert_eq!(preview["type"], "string", "{name}: {preview}");
        assert_eq!(
            preview["enum"],
            json!(["pixel", "grid", "none"]),
            "{name}: {preview}"
        );
        assert!(
            has_chinese(preview["description"].as_str().unwrap_or_default()),
            "{name}: {preview}"
        );
        assert_eq!(input["additionalProperties"], false, "{name}: {input}");
    }

    let steps = &tool(&listed, "undo")["inputSchema"]["properties"]["steps"];
    assert_eq!(steps["minimum"], 1, "{steps}");

    // #62 (T7): `save_image` publishes `return_preview` as the machine-readable
    // enum `pixel` / `all` / `none` with the machine-readable `pixel` default
    // and a Chinese field description, and the strict field set survives.
    let save = &tool(&listed, "save_image")["inputSchema"];
    let return_preview = &save["properties"]["return_preview"];
    assert_eq!(return_preview["type"], "string", "{return_preview}");
    assert_eq!(
        return_preview["enum"],
        json!(["pixel", "all", "none"]),
        "{return_preview}"
    );
    assert_eq!(return_preview["default"], "pixel", "{return_preview}");
    assert!(
        has_chinese(return_preview["description"].as_str().unwrap_or_default()),
        "{return_preview}"
    );
    assert_eq!(save["additionalProperties"], false, "{save}");

    // #48 / #60 (T5): `replace_color` publishes the two mutually exclusive
    // forms as optional fields — `from` / `to` (nullable color strings) and a
    // non-empty `map` — plus the four optional region coordinates, and strict
    // fields in its batch payload.
    let replace = op_variant(&variants, "replace_color");
    for name in ["from", "to"] {
        let field = resolve(replace, &replace["properties"][name]);
        assert_eq!(
            field["type"],
            serde_json::json!(["string", "null"]),
            "{name}: {field}"
        );
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
        assert!(
            replace["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item != name),
            "{name} must stay optional: {replace}"
        );
    }
    let map = resolve(replace, &replace["properties"]["map"]);
    assert_eq!(map["minProperties"], 1, "{map}");
    assert_eq!(map["additionalProperties"]["type"], "string", "{map}");
    let map_description = map["description"].as_str().unwrap_or_default();
    assert!(has_chinese(map_description), "{map}");
    assert!(map_description.contains("互斥"), "{map}");
    for name in ["x0", "y0", "x1", "y1"] {
        let field = resolve(replace, &replace["properties"][name]);
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
        assert!(
            replace["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item != name),
            "{name} must stay optional: {replace}"
        );
    }
    assert_eq!(replace["additionalProperties"], false, "{replace}");

    // #60 (T5): `copy_region` publishes the optional `skip_empty` boolean whose
    // description spells out both behaviours (整块覆盖 vs 透明叠加).
    let copy = op_variant(&variants, "copy_region");
    let skip_empty = resolve(copy, &copy["properties"]["skip_empty"]);
    assert_eq!(skip_empty["type"], "boolean", "{skip_empty}");
    let skip_description = skip_empty["description"].as_str().unwrap_or_default();
    assert!(has_chinese(skip_description), "{skip_empty}");
    assert!(skip_description.contains("空格"), "{skip_empty}");
    assert!(
        copy["required"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item != "skip_empty"),
        "skip_empty must stay optional: {copy}"
    );
    assert_eq!(copy["additionalProperties"], false, "{copy}");

    // #56: `DrawOp` reuses the kept request structs, so the batch payloads
    // publish the same bounds and the eighteen frozen op names — the four
    // removed op types are gone from the schema entirely.
    assert_eq!(variants.len(), 18, "{batch}");

    // #64 (T1): the `grid` payload publishes the signed anchor range, the
    // `rows` floor and the 1..=8 `scale` enum.
    let grid = op_variant(&variants, "grid");
    for name in ["x", "y"] {
        let field = resolve(grid, &grid["properties"][name]);
        assert_eq!(field["type"], "integer", "{name}: {field}");
        assert_eq!(field["minimum"], -128, "{name}: {field}");
        assert_eq!(field["maximum"], 256, "{name}: {field}");
    }
    let grid_rows = resolve(grid, &grid["properties"]["rows"]);
    assert_eq!(grid_rows["minItems"], 1, "{grid_rows}");
    let grid_scale = resolve(grid, &grid["properties"]["scale"]);
    assert_eq!(
        grid_scale["enum"],
        json!([1, 2, 3, 4, 5, 6, 7, 8]),
        "{grid_scale}"
    );

    // #70 (T7): the `symmetry` payload publishes the `x` / `y` / `both` axis
    // enum, the numeric half-integer centers and the bounded recursive
    // sub-operation list (its items ride the same `DrawOp` `$ref`).
    let symmetry = op_variant(&variants, "symmetry");
    let axis = resolve(symmetry, &symmetry["properties"]["axis"]);
    assert_eq!(axis["type"], "string", "{axis}");
    assert_eq!(axis["enum"], json!(["x", "y", "both"]), "{axis}");
    for name in ["center_x", "center_y"] {
        let field = resolve(symmetry, &symmetry["properties"][name]);
        assert_eq!(field["type"], json!(["number", "null"]), "{name}: {field}");
        assert!(field["format"] == "double", "{name}: {field}");
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
    }
    let sub_ops = resolve(symmetry, &symmetry["properties"]["ops"]);
    assert_eq!(sub_ops["minItems"], 1, "{sub_ops}");
    assert_eq!(sub_ops["maxItems"], 1024, "{sub_ops}");
    let items = &sub_ops["items"];
    assert!(items.get("$ref").is_some(), "symmetry.ops items: {items}");
    assert_eq!(
        resolve(batch, items)["oneOf"]
            .as_array()
            .expect("oneOf")
            .len(),
        18
    );

    // #66 (T3): the `polygon` payload publishes the 3..=1024 vertex bounds and
    // the signed coordinate range each vertex coordinate declares (the pair
    // item is a `$ref`, so resolve it against the tool schema).
    let polygon = op_variant(&variants, "polygon");
    let polygon_points = &polygon["properties"]["points"];
    assert_eq!(polygon_points["minItems"], 3, "{polygon_points}");
    assert_eq!(polygon_points["maxItems"], 1024, "{polygon_points}");
    let vertex = resolve(batch, &polygon_points["items"]["items"]);
    assert_eq!(vertex["minimum"], -128, "{vertex}");
    assert_eq!(vertex["maximum"], 256, "{vertex}");

    // #68 (T5): the `rounded_rect` payload publishes the signed corner range
    // and the `radius` floor without a maximum — an oversized radius clamps to
    // half the short side at runtime instead of being rejected.
    let rounded = op_variant(&variants, "rounded_rect");
    for name in ["x0", "y0", "x1", "y1"] {
        let field = resolve(rounded, &rounded["properties"][name]);
        assert_eq!(field["type"], "integer", "{name}: {field}");
        assert_eq!(field["minimum"], -128, "{name}: {field}");
        assert_eq!(field["maximum"], 256, "{name}: {field}");
    }
    let radius = resolve(rounded, &rounded["properties"]["radius"]);
    assert_eq!(radius["type"], "integer", "{radius}");
    assert_eq!(radius["minimum"], 0, "{radius}");
    assert!(radius.get("maximum").is_none(), "{radius}");

    // #65 (T2): the `sprite` payload publishes the signed anchor range, the
    // 1..=8 `scale` enum and the clockwise `rotate` enum 0/90/180/270, and both
    // request bodies publish the request-scoped `sprites` template map as at
    // most 64 named templates (`maxProperties: 64`).
    let sprite = op_variant(&variants, "sprite");
    for name in ["x", "y"] {
        let field = resolve(sprite, &sprite["properties"][name]);
        assert_eq!(field["type"], "integer", "{name}: {field}");
        assert_eq!(field["minimum"], -128, "{name}: {field}");
        assert_eq!(field["maximum"], 256, "{name}: {field}");
    }
    let sprite_scale = resolve(sprite, &sprite["properties"]["scale"]);
    assert_eq!(
        sprite_scale["enum"],
        json!([1, 2, 3, 4, 5, 6, 7, 8]),
        "{sprite_scale}"
    );
    let rotate = resolve(sprite, &sprite["properties"]["rotate"]);
    assert_eq!(rotate["type"], "integer", "{rotate}");
    assert_eq!(rotate["enum"], json!([0, 90, 180, 270]), "{rotate}");
    for name in [
        "name", "x", "y", "scale", "rotate", "flip_x", "flip_y", "legend",
    ] {
        let field = resolve(sprite, &sprite["properties"][name]);
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "sprite.{name}: {field}"
        );
    }
    assert_eq!(sprite["additionalProperties"], false, "{sprite}");
    for name in ["create_canvas", "draw_batch"] {
        let input = &tool(&listed, name)["inputSchema"];
        let sprites = resolve(input, &input["properties"]["sprites"]);
        assert_eq!(sprites["maxProperties"], json!(64), "{name}: {sprites}");
        assert!(
            has_chinese(sprites["description"].as_str().unwrap_or_default()),
            "{name}: {sprites}"
        );
    }

    // #69 (T6): the `mirror` payload publishes the `horizontal` / `vertical`
    // axis enum and keeps the half-integer `center`, `skip_empty` and the four
    // region coordinates optional; `outline` publishes the 4|8 `connectivity`
    // enum and keeps its `color` / `background` / region fields strict.
    let mirror = op_variant(&variants, "mirror");
    let axis = resolve(mirror, &mirror["properties"]["axis"]);
    assert_eq!(axis["type"], "string", "{axis}");
    assert_eq!(axis["enum"], json!(["horizontal", "vertical"]), "{axis}");
    let center = resolve(mirror, &mirror["properties"]["center"]);
    assert_eq!(center["type"], json!(["number", "null"]), "{center}");
    for name in ["x0", "y0", "x1", "y1", "center", "skip_empty"] {
        let field = resolve(mirror, &mirror["properties"][name]);
        assert!(
            mirror["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item != name),
            "{name} must stay optional: {mirror}"
        );
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
    }
    assert_eq!(mirror["additionalProperties"], false, "{mirror}");
    let outline = op_variant(&variants, "outline");
    let connectivity = resolve(outline, &outline["properties"]["connectivity"]);
    assert_eq!(connectivity["type"], "integer", "{connectivity}");
    assert_eq!(connectivity["enum"], json!([4, 8]), "{connectivity}");
    let outline_color = resolve(outline, &outline["properties"]["color"]);
    let outline_color_description = outline_color["description"].as_str().unwrap_or_default();
    assert!(
        outline_color_description.contains("清为空格"),
        "{outline_color}"
    );
    assert!(
        outline_color_description.contains("不是 H2 白豆"),
        "{outline_color}"
    );
    let background = resolve(outline, &outline["properties"]["background"]);
    assert!(
        has_chinese(background["description"].as_str().unwrap_or_default()),
        "{background}"
    );
    for name in ["x0", "y0", "x1", "y1", "background"] {
        let field = resolve(outline, &outline["properties"][name]);
        assert!(
            outline["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item != name),
            "{name} must stay optional: {outline}"
        );
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
    }
    assert_eq!(outline["additionalProperties"], false, "{outline}");

    // `deny_unknown_fields` stays `additionalProperties: false` everywhere.
    assert_eq!(create["additionalProperties"], false, "{create}");
    assert_eq!(
        op_variant(&variants, "circle")["additionalProperties"],
        false
    );

    // The bounds express the contract, they are not a new runtime gate: the
    // trimmed and blank `palette` values the parse has always taken still
    // work, while the removed `"24"` / `"144"` tables and any other value are
    // clear tool errors naming the one supported pack — never a silent
    // fallback to 221 and never a generic deserialization failure.
    let padded = process.request(
        3,
        "tools/call",
        json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": "  221  "}}),
    );
    assert_ne!(padded["isError"], true, "{padded}");
    assert!(
        padded["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("已锁定色卡包 mard-221（pack_id=1）")
    );
    let blank = process.request(
        4,
        "tools/call",
        json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": "  "}}),
    );
    assert_ne!(blank["isError"], true, "{blank}");
    assert!(
        blank["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("已锁定色卡包 mard-221（pack_id=1）")
    );
    for bad in ["  24  ", "144", "25"] {
        let unknown = process.exchange(
            5,
            "tools/call",
            json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": bad}}),
        );
        assert!(tool_failed(&unknown), "{bad} -> {unknown}");
        let text = failure_text(&unknown);
        assert!(text.contains("色卡包参数无效"), "{bad} -> {text}");
        assert!(text.contains("mard-221"), "{bad} -> {text}");
    }
}

/// #41 / #56 / #55 / #73 (T1): the six tools carry standard MCP Tool
/// Annotations — `list_colors` / `match_colors` are the read-only tools,
/// `create_canvas` / `undo` are destructive, `draw_batch` is non-idempotent,
/// and only `save_image` reaches outside the canvas.
#[test]
fn stdio_every_tool_declares_standard_mcp_annotations() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    // name, title, readOnlyHint, destructiveHint, idempotentHint, openWorldHint
    let expected: [(&str, &str, bool, bool, bool, bool); 6] = [
        ("create_canvas", "新建像素图纸", false, true, false, false),
        ("list_colors", "查询色表", true, false, true, false),
        ("match_colors", "感知色差匹配", true, false, true, false),
        ("draw_batch", "批量有序绘制", false, false, false, false),
        ("undo", "撤回绘制步骤", false, true, false, false),
        // #81 (T4): the default export is the data trio, so the title no longer
        // says "PNG" only.
        ("save_image", "导出图纸与数据包", false, false, false, true),
    ];
    let tools = listed["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), expected.len(), "{listed}");
    for (name, title, read_only, destructive, idempotent, open_world) in expected {
        let annotations = &tool(&listed, name)["annotations"];
        assert!(annotations.is_object(), "{name} has no annotations");
        assert_eq!(annotations["title"], title, "{name}");
        assert_ne!(
            annotations["title"], name,
            "{name} annotations must not repeat the tool name"
        );
        assert_eq!(annotations["readOnlyHint"], read_only, "{name}");
        assert_eq!(annotations["destructiveHint"], destructive, "{name}");
        assert_eq!(annotations["idempotentHint"], idempotent, "{name}");
        assert_eq!(annotations["openWorldHint"], open_world, "{name}");
    }

    let mut read_only: Vec<_> = tools
        .iter()
        .filter(|tool| tool["annotations"]["readOnlyHint"] == true)
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    read_only.sort_unstable();
    assert_eq!(read_only, ["list_colors", "match_colors"], "{read_only:?}");
    let open_world: Vec<_> = tools
        .iter()
        .filter(|tool| tool["annotations"]["openWorldHint"] == true)
        .collect();
    assert_eq!(open_world.len(), 1, "{open_world:?}");
    assert_eq!(open_world[0]["name"], "save_image");
    let mut destructive: Vec<_> = tools
        .iter()
        .filter(|tool| tool["annotations"]["destructiveHint"] == true)
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    destructive.sort_unstable();
    assert_eq!(destructive, ["create_canvas", "undo"], "{destructive:?}");
    let mut idempotent: Vec<_> = tools
        .iter()
        .filter(|tool| tool["annotations"]["idempotentHint"] == true)
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    idempotent.sort_unstable();
    assert_eq!(
        idempotent,
        ["list_colors", "match_colors"],
        "{idempotent:?}"
    );
}

/// A typo'd or retired parameter must fail the whole five-tool call with an
/// explicit unknown-field error — never be silently ignored — and the canvas
/// and the undo history must stay exactly as they were.
#[test]
fn stdio_tool_requests_reject_unknown_fields_without_touching_the_canvas() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"unknown-fields-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let painted = response_png(&drawn);

    let bad = [
        (
            "create_canvas",
            json!({"width":4,"height":4,"bg_color":"正红"}),
            "bg_color",
        ),
        ("list_colors", json!({"format":"hex"}), "format"),
        (
            "match_colors",
            json!({"colors":["#FF8800"],"tolerance":1}),
            "tolerance",
        ),
        ("draw_batch", json!({"ops":[],"format":"png"}), "format"),
        ("undo", json!({"count":1}), "count"),
        (
            "save_image",
            json!({"filename":"typo","format":"png"}),
            "format",
        ),
    ];
    let mut id = 4u64;
    for (name, arguments, field) in bad {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        );
        id += 1;
        assert!(tool_failed(&response), "{name} {arguments} -> {response}");
        let text = failure_text(&response);
        assert!(text.contains("unknown field"), "{name} -> {text}");
        assert!(text.contains(field), "{name} -> {text}");
    }
    assert_eq!(
        std::fs::read_dir(output.path()).unwrap().count(),
        0,
        "the rejected save_image must not write a file"
    );

    // The canvas is exactly the painted one and the history holds only the one
    // step from the pixels op: the rejects recorded nothing.
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"single-typo","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(response_png(&still), painted);
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    id += 1;
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// `draw_batch` applies the same unknown-field rule to every op payload —
/// including the retired circle/ellipse `cx`/`cy`/`radius`/`rx`/`ry` — while
/// the diamond bounding-box sides stay legal, and a rejected batch touches
/// neither the canvas nor the undo history.
#[test]
fn stdio_batch_ops_reject_unknown_fields_without_touching_the_canvas() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"batch-unknown-fields-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let painted = response_png(&drawn);

    let circle = r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"正红","fill":true"#;
    let ellipse =
        r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":4,"color":"正红","fill":true"#;
    let bad: [(&str, &str); 20] = [
        (
            r#"{"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"正红","width":2}"#,
            "width",
        ),
        (
            r#"{"type":"rect","x0":0,"y0":0,"x1":3,"y1":3,"color":"正红","fill":true,"border":1}"#,
            "border",
        ),
        (
            r#"{"type":"triangle","x0":0,"y0":0,"x1":3,"y1":0,"x2":0,"y2":3,"color":"正红","fill":false,"width":2}"#,
            "width",
        ),
        (&format!("{circle},\"cx\":0}}"), "cx"),
        (&format!("{circle},\"cy\":0}}"), "cy"),
        (&format!("{circle},\"radius\":2}}"), "radius"),
        (&format!("{circle},\"rx\":2}}"), "rx"),
        (&format!("{circle},\"ry\":2}}"), "ry"),
        (&format!("{ellipse},\"cx\":0}}"), "cx"),
        (&format!("{ellipse},\"cy\":0}}"), "cy"),
        (&format!("{ellipse},\"radius\":2}}"), "radius"),
        (&format!("{ellipse},\"rx\":2}}"), "rx"),
        (&format!("{ellipse},\"ry\":2}}"), "ry"),
        (
            r#"{"type":"diamond","x":2,"y":2,"width":3,"height":3,"color":"正红","fill":true,"radius":1}"#,
            "radius",
        ),
        (
            r#"{"type":"curve","points":[[0,0],[4,4]],"color":"正红","width":2}"#,
            "width",
        ),
        (
            r#"{"type":"flood_fill","x":0,"y":0,"color":"正红","tolerance":2}"#,
            "tolerance",
        ),
        (
            r#"{"type":"replace_color","from":"正红","to":"纯黑","tolerance":2}"#,
            "tolerance",
        ),
        (
            r#"{"type":"replace_color","from":"正红","to":"纯黑","src":"正红"}"#,
            "src",
        ),
        (
            r#"{"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}"#,
            "offset_x",
        ),
        (
            r#"{"type":"pixels","pixels":"1 0 正红","width":2}"#,
            "width",
        ),
    ];
    let mut id = 4u64;
    for (op, field) in bad {
        let response = process.exchange(
            id,
            "tools/call",
            json!({
                "name": "draw_batch",
                "arguments": {"ops": [
                    {"type":"pixels","pixels":"3 0 正红"},
                    serde_json::from_str::<Value>(op).unwrap()
                ]}
            }),
        );
        id += 1;
        assert!(tool_failed(&response), "{op} -> {response}");
        let text = failure_text(&response);
        assert!(text.contains("unknown field"), "{op} -> {text}");
        assert!(text.contains(field), "{op} -> {text}");
    }

    // Rejected batches left the canvas and the single undo step untouched.
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"batch-typo","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(response_png(&still), painted);

    // The diamond bounding-box sides remain the legal parameters: one batch step.
    let diamond = process.request(
        id,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"diamond","x":4,"y":4,"width":3,"height":1,"color":"A4","fill":true}
            ]}
        }),
    );
    id += 1;
    assert_ne!(diamond["isError"], true, "{diamond}");
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    id += 1;
    assert_eq!(response_png(&undone), painted);
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    id += 1;
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #46: `list_colors` appends each bead's uppercase `#RRGGBB` value after the
/// unchanged `{name} {code}` prefix, and the optional `series` filter — trimmed
/// and case-insensitive — lists exactly one MARD series of the palette in use.
/// An illegal series (`Z`, an empty value) is a tool error naming the legal
/// series, and the `tools/list` description and schema advertise the same
/// contract.
#[test]
fn stdio_list_colors_reports_hex_and_filters_by_series() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    let listed = process.request(2, "tools/list", json!({}));
    let description = tool(&listed, "list_colors")["description"]
        .as_str()
        .expect("list_colors description")
        .to_string();
    assert!(description.contains("#RRGGBB"), "{description}");
    assert!(description.contains("series"), "{description}");
    assert!(
        description.contains("A、B、C、D、E、F、G、H、M"),
        "{description}"
    );

    /// The `{code}` of every `{name} {code} #RRGGBB` line, header excluded.
    fn color_codes(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|line| line.contains(" #"))
            .map(|line| line.split_whitespace().nth(1).expect("code"))
            .collect()
    }

    // Without a canvas the 221 palette is listed: name, code and uppercase hex.
    let all = process.request(
        3,
        "tools/call",
        json!({"name": "list_colors", "arguments": {}}),
    );
    assert_ne!(all["isError"], true, "{all}");
    let text = all["content"][0]["text"].as_str().unwrap();
    for literal in [
        "纯白 H1 #FDFBFF",
        "雪白 H2 #FEFFFF",
        "乳白 H18 #FFFDF0",
        "暖白 H19 #F6EFE2",
    ] {
        assert!(text.contains(literal), "{literal} missing from {text}");
    }
    assert_eq!(color_codes(text).len(), 221, "{text}");

    // Each MARD series filters to exactly that series, tolerating case and
    // surrounding whitespace on the way in.
    let mut id = 4u64;
    for (series, count) in [
        ("A", 26),
        ("B", 32),
        ("C", 29),
        ("D", 26),
        ("E", 24),
        ("F", 25),
        ("G", 21),
        ("H", 23),
        ("M", 15),
    ] {
        let listed = process.request(
            id,
            "tools/call",
            json!({
                "name": "list_colors",
                "arguments": {"series": format!("  {}  ", series.to_ascii_lowercase())}
            }),
        );
        id += 1;
        assert_ne!(listed["isError"], true, "series {series}: {listed}");
        let text = listed["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(&format!("色系 {series}")), "{text}");
        let codes = color_codes(text);
        assert_eq!(codes.len(), count, "series {series}: {codes:?}");
        assert!(
            codes.iter().all(|code| code.starts_with(series)),
            "series {series} leaked: {codes:?}"
        );
    }

    // The padded lowercase listing is byte-identical to the uppercase one.
    let mut texts = Vec::new();
    for series in ["H", " h "] {
        let listed = process.request(
            id,
            "tools/call",
            json!({"name": "list_colors", "arguments": {"series": series}}),
        );
        id += 1;
        texts.push(listed["content"][0]["text"].as_str().unwrap().to_string());
    }
    assert_eq!(texts[0], texts[1], "{texts:?}");

    // An illegal series is a tool error naming the legal ones.
    for bad in ["Z", "", "   ", "AA"] {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name": "list_colors", "arguments": {"series": bad}}),
        );
        id += 1;
        assert!(tool_failed(&response), "{bad} -> {response}");
        let text = failure_text(&response);
        assert!(
            text.contains("A、B、C、D、E、F、G、H、M"),
            "{bad} must name the legal series: {text}"
        );
    }

    // On a canvas the filter follows the locked palette and ignores `palette`.
    process.request(
        id,
        "tools/call",
        json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": "221"}}),
    );
    id += 1;
    let locked = process.request(
        id,
        "tools/call",
        json!({"name": "list_colors", "arguments": {"palette": "221", "series": "F"}}),
    );
    id += 1;
    assert_ne!(locked["isError"], true, "{locked}");
    let text = locked["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("当前图纸已锁定色卡包 mard-221（pack_id=1），以下为该色卡包的颜色。"),
        "{text}"
    );
    assert!(text.contains("中国红 F5 #E7002F"), "{text}");
    assert_eq!(
        color_codes(text),
        [
            "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13",
            "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24", "F25"
        ],
        "{text}"
    );
    let _ = id;
}

/// #40 / #56: the `curve` op accepts at most 1024 path points. An over-long
/// path is a tool error that names the cap, the limit is visible in the
/// `draw_batch` description and the `curve` payload schema, and the rejected
/// calls change neither the canvas nor the undo history.
#[test]
fn stdio_curve_point_cap_rejects_paths_over_1024_points() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"curve-cap-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));

    let listed = process.request(2, "tools/list", json!({}));
    let tools = listed["tools"].as_array().expect("tools");
    let description = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} tool"))["description"]
            .as_str()
            .expect("tool description")
            .to_string()
    };
    let batch_description = description("draw_batch");
    assert!(
        batch_description.contains("2 MiB（2097152 字节）"),
        "{batch_description}"
    );
    assert!(batch_description.contains("65536"), "{batch_description}");
    assert!(batch_description.contains("1024"), "{batch_description}");
    assert!(description("undo").contains("大于等于 1"));
    let input = &tool(&listed, "draw_batch")["inputSchema"];
    let points_desc = op_variant(&batch_ops(input), "curve")["properties"]["points"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(points_desc.contains("1024"), "{points_desc}");

    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        4,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let painted = response_png(&drawn);

    let points: Vec<Value> = (0..1025).map(|i| json!([i % 8, i / 8 % 8])).collect();
    assert_eq!(points.len(), 1025);
    let single = process.exchange(
        5,
        "tools/call",
        one_op("curve", json!({"points":points.clone(),"color":"正红"})),
    );
    assert!(tool_failed(&single), "{single}");
    let text = failure_text(&single);
    assert!(text.contains("曲线最多允许"), "{text}");
    assert!(text.contains("1024"), "{text}");

    let batch = process.exchange(
        6,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":"7 7 明黄"},
            {"type":"curve","points":points,"color":"正红"}
        ]}}),
    );
    assert!(tool_failed(&batch), "{batch}");
    let text = failure_text(&batch);
    assert!(text.contains("整批已拒绝"), "{text}");
    assert!(text.contains("1024"), "{text}");

    // The rejected calls painted nothing and recorded no step: the canvas is
    // still the one-bead picture with exactly one undo step.
    let still = process.request(
        7,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"curve-cap","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), painted);
    let undone = process.request(8, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(9, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #54 / #67 (T4): `curve` `fill: true` closes the sampled path and fills the
/// loop through both entry points — the fill ignores `brush`, `-` clears to
/// 空格 (never H2) and each batch records one undo step. The expected petal
/// `#####` / `.###.` is the hand-derived literal art the rasterizer tests
/// lock.
#[test]
fn stdio_curve_fill_closes_the_loop_ignores_the_brush_and_undoes() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let black = [0u8, 0, 0, 255];
    let red = [0xFCu8, 0x3D, 0x46, 255];
    let petal = [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, 0),
        (1, 1),
        (2, 1),
        (3, 1),
    ];

    // `create_canvas` initial ops accept the closed fill: the petal fills over
    // an empty background and the initial picture is no undo step.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","background":"empty","preview":"pixel","ops":[
            {"type":"curve","points":[[0,0],[2,2],[4,0]],"color":"纯黑","fill":true}
        ]}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = response_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    for (x, y) in petal {
        assert_eq!(rgba_at(&initial, x, y), black, "fill ({x},{y})");
    }
    assert_eq!(rgba_at(&initial, 0, 1)[3], 0, "outside the fill");
    assert_eq!(
        rgba_at(&initial, 7, 7)[3],
        0,
        "empty background stays empty"
    );

    // `draw_batch` fills the same loop in 正红 with `brush: 8` — the fill
    // ignores the brush, so exactly the same eight cells come back filled.
    let thick = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"curve","points":[[0,0],[2,2],[4,0]],"color":"正红","fill":true,"brush":8}
        ]}}),
    );
    assert_ne!(thick["isError"], true, "{thick}");
    let text = thick["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量已执行 1 步"), "{text}");
    assert!(text.contains("共绘制 8 个格"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    let thick_png = response_png(&thick);
    let thick_img = image::load_from_memory(&thick_png).unwrap().to_rgba8();
    for (x, y) in petal {
        assert_eq!(rgba_at(&thick_img, x, y), red, "thick fill ({x},{y})");
    }
    assert_eq!(rgba_at(&thick_img, 0, 1)[3], 0, "brush leaked outside");

    // `color: "-"` clears the loop to 空格 — never an H2 bead.
    let cleared = process.request(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"curve","points":[[0,0],[2,2],[4,0]],"color":"-","fill":true}
        ]}}),
    );
    assert_ne!(cleared["isError"], true, "{cleared}");
    let cleared_img = image::load_from_memory(&response_png(&cleared))
        .unwrap()
        .to_rgba8();
    for (x, y) in petal {
        assert_eq!(rgba_at(&cleared_img, x, y)[3], 0, "cleared ({x},{y})");
    }

    // One undo per batch: the red loop comes back, then the initial petal, and
    // the history ends there.
    let undone = process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), thick_png);
    let undone = process.request(6, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), initial_png);
    let empty = process.exchange(7, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #54 / #67 (T4): a closed fill with fewer than 3 path points is aggregated
/// at its 1-based step number and rejects the whole batch without touching the
/// canvas or its undo history, while a legal fill that clips down to zero
/// cells warns (non-blocking) with its step number, draws nothing and keeps
/// the batch atomic — one undo step for the whole batch.
#[test]
fn stdio_curve_fill_rejects_short_paths_with_step_numbers_and_warns_when_fully_clipped() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let black = [0u8, 0, 0, 255];

    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let blank_png = response_png(&created);

    // Two path points cannot close a fill: the whole batch is rejected at the
    // step number with the closed-fill minimum named.
    let rejected = process.exchange(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":"0 0 纯黑"},
            {"type":"curve","points":[[0,0],[4,4]],"color":"纯黑","fill":true}
        ]}}),
    );
    assert!(tool_failed(&rejected), "{rejected}");
    let text = failure_text(&rejected);
    assert!(text.contains("批量预校验未通过"), "{text}");
    assert!(text.contains("- 第 2 步（curve）："), "{text}");
    assert!(text.contains("闭合填充"), "{text}");
    assert!(text.contains("3 个路径点"), "{text}");
    let still = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-curve","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), blank_png);

    // A legal fill that clips down to zero cells warns with its 1-based step
    // number, the second step draws normally and the batch is one undo step.
    let warned = process.request(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"curve","points":[[200,200],[210,200],[205,210]],"color":"纯黑","fill":true},
            {"type":"pixels","pixels":"7 7 纯黑"}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步（curve）"), "{text}");
    assert!(!text.contains("第 2 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    let warned_img = image::load_from_memory(&response_png(&warned))
        .unwrap()
        .to_rgba8();
    assert_eq!(rgba_at(&warned_img, 7, 7), black, "the second step drew");
    let undone = process.request(6, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), blank_png);
    let empty = process.exchange(7, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #40: one `draw_batch` shares a `pixels` budget — at most 2 MiB of raw
/// `pixels` bytes and 65536 parsed stamps summed over every `pixels` op —
/// enforced before the first op runs, so an over-budget batch changes neither
/// the canvas nor the undo history.
#[test]
fn stdio_batch_pixels_budget_rejects_aggregate_bytes_and_stamps() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"batch-budget-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    );
    let painted = response_png(&drawn);

    // Two 1 MiB payloads plus one more byte exceed the 2 MiB byte budget while
    // every single payload stays inside its own per-call limit.
    let mib = " ".repeat(1024 * 1024);
    let bytes = process.exchange(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":mib.clone()},
            {"type":"pixels","pixels":mib},
            {"type":"pixels","pixels":" "}
        ]}}),
    );
    assert!(tool_failed(&bytes), "{bytes}");
    let text = failure_text(&bytes);
    assert!(text.contains("2 MiB（2097152 字节）"), "{text}");
    assert!(text.contains("2097153"), "{text}");

    // 40000 + 25537 stamps across two ops exceed the 65536-stamp budget.
    let stamps = process.exchange(
        5,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"pixels","pixels":"0 0 H2 ".repeat(40000)},
            {"type":"pixels","pixels":"0 0 H2 ".repeat(25537)}
        ]}}),
    );
    assert!(tool_failed(&stamps), "{stamps}");
    let text = failure_text(&stamps);
    assert!(text.contains("65536"), "{text}");
    assert!(text.contains("65537"), "{text}");

    // Both batches were rejected before executing: canvas and history are the
    // one-bead picture with exactly one undo step.
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"budget-still","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), painted);
    let undone = process.request(7, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(8, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #40: `undo({ steps: 0 })` is a tool error demanding `>= 1` and reverts
/// nothing; omitting `steps` still reverts exactly one step, and `steps` beyond
/// the history still reverts every available step.
#[test]
fn stdio_undo_rejects_zero_steps_without_reverting_anything() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"undo-zero-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    );
    let blank = response_png(&created);
    let first = response_png(&process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 纯黑"})),
    ));
    let second = response_png(&process.request(
        4,
        "tools/call",
        one_op("pixels", json!({"pixels":"3 3 正红"})),
    ));

    let zero = process.exchange(
        5,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":0}}),
    );
    assert!(tool_failed(&zero), "{zero}");
    let text = failure_text(&zero);
    assert!(text.contains("大于等于 1"), "{text}");

    // Nothing was reverted: both steps are still there.
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"undo-zero","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), second);
    let one = process.request(7, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&one), first);
    let rest = process.request(
        8,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":2}}),
    );
    assert_eq!(response_png(&rest), blank);
    let empty = process.exchange(9, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #48 / #56: the `replace_color` op over the wire rewrites whole-canvas and
/// region scopes — Chinese names, MARD codes and `-` on both sides, reversed
/// region endpoints normalized — clears beads to empty cells and vice versa,
/// and rejects an unknown color, a partial region and an out-of-canvas
/// endpoint as whole-call errors that leave the canvas and the undo history
/// untouched.
#[test]
fn stdio_replace_color_rewrites_whole_canvas_regions_and_empty_cells() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221"}}),
    );
    let drawn = process.request(
        3,
        "tools/call",
        one_op(
            "pixels",
            json!({"pixels": "0 0 正红 1 0 正红 3 0 纯黑 0 2 F5 0 3 -"}),
        ),
    );
    let painted = response_png(&drawn);
    let painted_img = image::load_from_memory(&painted).unwrap();
    // (2,2) keeps its white bead while (0,3) was cleared to an empty cell.
    assert_eq!(cell(&painted_img.to_rgb8(), 2, 2), [254, 255, 255]);
    assert_eq!(painted_img.to_rgba8().get_pixel(0, 24).0[3], 0);

    // Whole canvas: a Chinese name resolves as `from`, a code as `to`.
    let replaced = process.request(
        4,
        "tools/call",
        one_op("replace_color", json!({"from":"正红","to":"明黄"})),
    );
    assert_ne!(replaced["isError"], true, "{replaced}");
    let text = replaced["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("共绘制 2 个格"), "{text}");
    let yellow = response_png(&replaced);
    let yellow_img = image::load_from_memory(&yellow).unwrap().to_rgb8();
    assert_eq!(cell(&yellow_img, 0, 0), [0xFB, 0xED, 0x56]);
    assert_eq!(cell(&yellow_img, 1, 0), [0xFB, 0xED, 0x56]);
    assert_eq!(cell(&yellow_img, 3, 0), [0, 0, 0]);
    assert_eq!(cell(&yellow_img, 0, 2), [0xE7, 0x00, 0x2F]);
    assert_eq!(cell(&yellow_img, 2, 2), [254, 255, 255]);

    // Region with reversed endpoints: the white beads inside it become 湖蓝,
    // while the white bead and the empty cell outside the region stay put.
    let filled = process.request(
        5,
        "tools/call",
        one_op(
            "replace_color",
            json!({"from": "雪白", "to": "湖蓝", "x0": 7, "y0": 7, "x1": 5, "y1": 5}),
        ),
    );
    let text = filled["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("共绘制 9 个格"), "{text}");
    let filled_png = response_png(&filled);
    let filled_img = image::load_from_memory(&filled_png).unwrap();
    assert_eq!(cell(&filled_img.to_rgb8(), 6, 6), [0x41, 0xCC, 0xFF]);
    assert_eq!(cell(&filled_img.to_rgb8(), 5, 5), [0x41, 0xCC, 0xFF]);
    assert_eq!(cell(&filled_img.to_rgb8(), 4, 4), [254, 255, 255]);
    assert_eq!(filled_img.to_rgba8().get_pixel(0, 24).0[3], 0);

    // `-` as `to` clears beads back to empty cells, never H2 white beads.
    let cleared = process.request(
        6,
        "tools/call",
        one_op("replace_color", json!({"from":"明黄","to":"-"})),
    );
    let text = cleared["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("共绘制 2 个格"), "{text}");
    let cleared_png = response_png(&cleared);
    let cleared_img = image::load_from_memory(&cleared_png).unwrap();
    assert_eq!(cleared_img.to_rgba8().get_pixel(0, 0).0[3], 0);
    assert_eq!(cleared_img.to_rgba8().get_pixel(8, 0).0[3], 0);
    assert_eq!(cell(&cleared_img.to_rgb8(), 3, 0), [0, 0, 0]);

    // `-` as `from` matches only empty cells (the two just cleared plus the one
    // from the pixels op stay out of the region here).
    let refilled = process.request(
        7,
        "tools/call",
        one_op(
            "replace_color",
            json!({"from": "-", "to": "纯黑", "x0": 0, "y0": 0, "x1": 1, "y1": 0}),
        ),
    );
    let text = refilled["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("共绘制 2 个格"), "{text}");
    let refilled_img = image::load_from_memory(&response_png(&refilled)).unwrap();
    assert_eq!(cell(&refilled_img.to_rgb8(), 0, 0), [0, 0, 0]);
    assert_eq!(cell(&refilled_img.to_rgb8(), 1, 0), [0, 0, 0]);

    // A region-limited replace touches only its rectangle.
    let region = process.request(
        8,
        "tools/call",
        one_op(
            "replace_color",
            json!({"from": "C4", "to": "H7", "x0": 5, "y0": 5, "x1": 6, "y1": 6}),
        ),
    );
    let text = region["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("共绘制 4 个格"), "{text}");
    let region_png = response_png(&region);
    let region_img = image::load_from_memory(&region_png).unwrap().to_rgb8();
    assert_eq!(cell(&region_img, 5, 5), [0, 0, 0]);
    assert_eq!(cell(&region_img, 6, 6), [0, 0, 0]);
    assert_eq!(cell(&region_img, 7, 7), [0x41, 0xCC, 0xFF]);

    // A one-cell replace of exactly the white bead the sheet was filled with
    // changes only that cell.
    let background_replace = process.request(
        9,
        "tools/call",
        one_op(
            "replace_color",
            json!({"from": "雪白", "to": "中国红", "x0": 4, "y0": 0, "x1": 4, "y1": 0}),
        ),
    );
    let text = background_replace["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("共绘制 1 个格"), "{text}");
    let probed = response_png(&background_replace);
    let probed_img = image::load_from_memory(&probed).unwrap().to_rgb8();
    assert_eq!(cell(&probed_img, 4, 0), [0xE7, 0x00, 0x2F]);

    // Illegal colors, a partial region and an out-of-canvas endpoint reject the
    // whole call: the frame and the undo history are exactly as before.
    let bad = [
        (
            one_op("replace_color", json!({"from":"彩虹","to":"纯黑"})),
            "未知颜色",
        ),
        (
            one_op("replace_color", json!({"from":"纯黑","to":"彩虹"})),
            "未知颜色",
        ),
        (
            one_op("replace_color", json!({"from":"彩虹","to":"彩虹"})),
            "未知颜色",
        ),
        (
            one_op("replace_color", json!({"from":"a99","to":"纯黑"})),
            "未知颜色",
        ),
        (
            one_op(
                "replace_color",
                json!({"from":"正红","to":"纯黑","x0":0,"y0":0,"x1":3}),
            ),
            "全给或全省略",
        ),
        (
            one_op(
                "replace_color",
                json!({"from":"正红","to":"纯黑","x0":0,"y0":0,"x1":3,"y1":9}),
            ),
            "越界",
        ),
    ];
    let mut id = 11u64;
    for (arguments, expected) in bad {
        let response = process.exchange(id, "tools/call", arguments);
        id += 1;
        assert!(tool_failed(&response), "{response}");
        let text = failure_text(&response);
        assert!(text.contains(expected), "-> {text}");
    }
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"replace-rejects","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(response_png(&still), probed);
    // History: one undo step back over the last replace, so the rejects added
    // nothing.
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), region_png);
}

/// #48 / #56: `replace_color` history semantics over the wire — same-target and
/// zero-match calls record no undo step, an effective replace records one —
/// and the `draw_batch` `replace_color` op runs in order with the other ops as
/// one atomic undo step while an illegal color rejects the whole batch without
/// touching the canvas.
#[test]
fn stdio_replace_color_keeps_history_and_composes_inside_batches() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let blank = response_png(&process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"221","preview":"pixel"}}),
    ));
    let painted = response_png(&process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 正红 3 0 纯黑"})),
    ));
    assert_ne!(painted, blank);
    let yellow = response_png(&process.request(
        4,
        "tools/call",
        one_op("replace_color", json!({"from":"正红","to":"明黄"})),
    ));
    assert_ne!(yellow, painted);

    // Undo reverts the replace.
    let undone = process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), painted);

    // Same target and zero matches: no change and no undo step.
    for (id, arguments) in [
        (
            6u64,
            one_op("replace_color", json!({"from":"明黄","to":"A4"})),
        ),
        (
            7u64,
            one_op(
                "replace_color",
                json!({"from":"纯黑","to":"明黄","x0":5,"y0":5,"x1":7,"y1":7}),
            ),
        ),
    ] {
        let noop = process.request(id, "tools/call", arguments);
        let text = noop["content"][0]["text"].as_str().unwrap().to_string();
        assert!(text.contains("共绘制 0 个格"), "{text}");
        assert_eq!(response_png(&noop), painted);
    }

    // An effective replace records one step.
    let replaced = process.request(
        8,
        "tools/call",
        one_op("replace_color", json!({"from":"纯黑","to":"中国红"})),
    );
    assert!(
        replaced["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("共绘制 1 个格")
    );
    let replaced_png = response_png(&replaced);

    // One batch runs pixels (including a `-` clear), a `from: "-"` region fill
    // that sees that clear and a recolor, in order as one undo step, counting
    // every rewritten cell.
    let batch = process.request(
        9,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"pixels","pixels":"7 0 纯黑 5 1 -"},
                {"type":"replace_color","from":"-","to":"明黄","x0":5,"y0":1,"x1":5,"y1":1},
                {"type":"replace_color","from":"纯黑","to":"湖蓝"}
            ]}
        }),
    );
    assert_ne!(batch["isError"], true, "{batch}");
    let text = batch["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("批量已执行 3 步"), "{text}");
    assert!(text.contains("共绘制 4 个格"), "{text}");
    let batch_png = response_png(&batch);
    let batch_img = image::load_from_memory(&batch_png).unwrap().to_rgb8();
    assert_eq!(cell(&batch_img, 7, 0), [0x41, 0xCC, 0xFF]);
    assert_eq!(cell(&batch_img, 5, 1), [0xFB, 0xED, 0x56]);
    assert_eq!(cell(&batch_img, 3, 0), [0xE7, 0x00, 0x2F]);
    let undone = process.request(10, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), replaced_png);

    // A batch holding an illegal color is rejected whole, with the canvas and
    // the history untouched.
    let bad = process.exchange(
        11,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"pixels","pixels":"0 4 纯黑"},
                {"type":"replace_color","from":"彩虹","to":"纯黑"}
            ]}
        }),
    );
    assert!(tool_failed(&bad), "{bad}");
    let text = failure_text(&bad);
    assert!(text.contains("整批已拒绝"), "{text}");
    assert!(text.contains("未知颜色"), "{text}");
    let still = process.request(
        12,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"replace-batch","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), replaced_png);

    // A batch whose replace changes nothing commits no undo step: the next
    // undo still steps over the effective replace onto the pixels picture.
    let undone = process.request(13, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), painted);
    let before_noop_batch = response_png(&process.request(
        14,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"before-noop-batch","output":"pixel"}}),
    ));
    assert_eq!(before_noop_batch, painted);
    let noop_batch = process.request(
        15,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [{"type":"replace_color","from":"正红","to":"F2"}]}
        }),
    );
    assert_ne!(noop_batch["isError"], true, "{noop_batch}");
    assert_eq!(response_png(&noop_batch), before_noop_batch);
    let text = noop_batch["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("共绘制 0 个格"), "{text}");
    let undone = process.request(16, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), blank);
}

/// #60 (T5): `copy_region`'s `skip_empty` over the wire — `false` covers the
/// destination block cell for cell (source 空格 included), `true` overlays
/// only the source's beads and keeps the destination cells under source 空格.
#[test]
fn stdio_copy_region_skip_empty_overlays_only_beads() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":6,"height":1,"palette":"221"}}),
    );
    // Row: [正红, 空格, 纯黑, 纯黑, 纯黑, 纯黑].
    process.request(
        3,
        "tools/call",
        one_op(
            "pixels",
            json!({"pixels":"0 0 正红 1 0 - 2 0 纯黑 3 0 纯黑 4 0 纯黑 5 0 纯黑"}),
        ),
    );
    // Source [正红, 空格] onto (2, 0) with skip_empty, onto (4, 0) without.
    let copied = process.request(
        4,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":0,"tx":2,"ty":0,"skip_empty":true},
            {"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":0,"tx":4,"ty":0,"skip_empty":false}
        ]}}),
    );
    assert!(!tool_failed(&copied), "{copied}");
    let text = copied["content"][0]["text"].as_str().unwrap();
    // 1 changed cell in the overlay + 2 in the covered block.
    assert!(text.contains("共绘制 3 个格"), "{text}");
    let img = image::load_from_memory(&tool_png(&copied)).unwrap();
    let rgb = img.to_rgb8();
    let red = [0xFC, 0x3D, 0x46];
    let black = [0, 0, 0];
    // The overlay copy keeps 纯黑 under the source's 空格 …
    assert_eq!(cell(&rgb, 2, 0), red, "overlay bead");
    assert_eq!(cell(&rgb, 3, 0), black, "overlay keeps the bead");
    // … the covered block gets the 空格 too.
    assert_eq!(cell(&rgb, 4, 0), red, "covered bead");
    assert_eq!(img.to_rgba8().get_pixel(40, 0).0[3], 0, "covered 空格");
    // The source stays put.
    assert_eq!(cell(&rgb, 0, 0), red, "source bead");
    assert_eq!(img.to_rgba8().get_pixel(8, 0).0[3], 0, "source 空格");
}

/// #60 (T5): `copy_region` destination clipping over the wire — an overhanging
/// destination writes its surviving cells (fed from the matching source
/// cells), a fully clipped destination warns with its 1-based step number and
/// leaves the sheet untouched, while source endpoints and the dx/dy vs tx/ty
/// exclusivity keep rejecting whole calls.
#[test]
fn stdio_copy_region_clips_the_destination_and_warns_when_fully_clipped() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":2,"palette":"221"}}),
    );
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 正红"})),
    );
    assert!(!tool_failed(&drawn), "{drawn}");

    // dx=3: the 2-cell source lands at (3..5, 0) and keeps (3, 0), fed from
    // source (0, 0) — 正红.
    let copied = process.request(
        4,
        "tools/call",
        one_op(
            "copy_region",
            json!({"x0":0,"y0":0,"x1":1,"y1":0,"dx":3,"dy":0}),
        ),
    );
    assert!(!tool_failed(&copied), "{copied}");
    let text = copied["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("共绘制 1 个格"), "{text}");
    let img = image::load_from_memory(&tool_png(&copied))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&img, 3, 0), [0xFC, 0x3D, 0x46], "clipped destination");
    assert_eq!(cell(&img, 2, 0), [254, 255, 255], "outside the block");
    let copied_png = tool_png(&copied);

    // A fully clipped destination warns with its step number and changes
    // nothing.
    let warned = process.request(
        5,
        "tools/call",
        one_op(
            "copy_region",
            json!({"x0":0,"y0":0,"x1":0,"y1":0,"tx":9,"ty":0}),
        ),
    );
    assert!(!tool_failed(&warned), "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(text.contains("第 1 步"), "{text}");
    assert!(text.contains("copy_region"), "{text}");
    assert!(text.contains("共绘制 0 个格"), "{text}");
    let still = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"clip-kept","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), copied_png);

    // Source endpoints and the addressing exclusivity still reject whole calls.
    let mut id = 7u64;
    for (arguments, expected) in [
        (
            one_op(
                "copy_region",
                json!({"x0":0,"y0":0,"x1":9,"y1":0,"dx":1,"dy":0}),
            ),
            "坐标越界",
        ),
        (
            one_op(
                "copy_region",
                json!({"x0":0,"y0":0,"x1":0,"y1":0,"dx":1,"dy":0,"tx":2,"ty":0}),
            ),
            "只能给一组",
        ),
        (
            one_op("copy_region", json!({"x0":0,"y0":0,"x1":0,"y1":0})),
            "只能给一组",
        ),
    ] {
        let response = process.exchange(id, "tools/call", arguments);
        id += 1;
        assert!(tool_failed(&response), "{response}");
        assert!(failure_text(&response).contains(expected), "{response}");
    }
    let final_png = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"rejects-kept","output":"pixel"}}),
    );
    assert_eq!(tool_png(&final_png), copied_png);
}

/// #60 (T5): `replace_color` accepts exactly two parameter forms over the
/// wire — `from` + `to` together, or a non-empty `map` alone. Both forms at
/// once (互斥), half a pair, an empty map and no parameters at all are whole
/// call errors that leave the sheet untouched.
#[test]
fn stdio_replace_color_rejects_ambiguous_parameter_combinations() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":2,"height":1,"palette":"221"}}),
    );
    let drawn = process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 正红"})),
    );
    let painted = tool_png(&drawn);

    let bad = [
        (
            r#"{"from":"正红","to":"纯黑","map":{"正红":"纯黑"}}"#,
            "互斥",
        ),
        (r#"{"from":"正红","map":{"正红":"纯黑"}}"#, "互斥"),
        (r#"{"to":"纯黑","map":{"正红":"纯黑"}}"#, "互斥"),
        (r#"{"from":"正红"}"#, "to"),
        (r#"{"to":"纯黑"}"#, "from"),
        (r#"{"map":{}}"#, "map"),
        (r#"{}"#, "from"),
    ];
    let mut id = 4u64;
    for (arguments, expected) in bad {
        let payload: Value = serde_json::from_str(arguments).unwrap();
        let response = process.exchange(id, "tools/call", one_op("replace_color", payload));
        id += 1;
        assert!(tool_failed(&response), "{arguments} -> {response}");
        let text = failure_text(&response);
        assert!(text.contains(expected), "{arguments} -> {text}");
    }
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"combo-kept","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), painted);
}

/// #60 (T5): the `map` form replaces in one pass over the wire — `A→B, B→C`
/// never chains — conflicting sources are rejected whole, and identity or
/// zero-match maps report zero written cells without recording an undo step.
#[test]
fn stdio_replace_color_map_replaces_in_one_pass_and_rejects_conflicts() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":3,"height":1,"palette":"221"}}),
    );
    process.request(
        3,
        "tools/call",
        one_op("pixels", json!({"pixels":"0 0 正红 1 0 纯黑 2 0 正红"})),
    );

    // 正红→纯黑 and 纯黑→明黄 in one pass: the 正红 cells end at 纯黑, only
    // the original 纯黑 cell becomes 明黄.
    let replaced = process.request(
        4,
        "tools/call",
        one_op(
            "replace_color",
            json!({"map":{"正红":"纯黑","纯黑":"明黄"}}),
        ),
    );
    assert!(!tool_failed(&replaced), "{replaced}");
    let text = replaced["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("共绘制 3 个格"), "{text}");
    let img = image::load_from_memory(&tool_png(&replaced))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&img, 0, 0), [0, 0, 0], "no chaining on (0, 0)");
    assert_eq!(cell(&img, 1, 0), [0xFB, 0xED, 0x56], "the original 纯黑");
    assert_eq!(cell(&img, 2, 0), [0, 0, 0], "no chaining on (2, 0)");
    let replaced_png = tool_png(&replaced);

    // Two spellings of 正红 (F2) with different targets conflict and reject
    // the whole call without touching the sheet.
    let conflict = process.exchange(
        5,
        "tools/call",
        one_op("replace_color", json!({"map":{"正红":"纯黑","F2":"明黄"}})),
    );
    assert!(tool_failed(&conflict), "{conflict}");
    assert!(failure_text(&conflict).contains("冲突"), "{conflict}");

    // Identity and zero-match maps write nothing and record no undo step: the
    // summary keeps reporting two undo steps (pixels + the map replace).
    for (id, arguments) in [
        (6u64, json!({"map":{"明黄":"A4"}})),
        (7u64, json!({"map":{"中国红":"纯黑"}})),
    ] {
        let noop = process.request(id, "tools/call", one_op("replace_color", arguments));
        assert_ne!(noop["isError"], true, "{noop}");
        let text = noop["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("共绘制 0 个格"), "{text}");
        assert!(text.contains("可撤回 2 步"), "{text}");
    }
    let still = process.request(
        8,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"map-kept","output":"pixel"}}),
    );
    assert_eq!(tool_png(&still), replaced_png);
}

/// #60 (T5) / #75 (T3): the `draw_batch` description documents the unified
/// pixels/copy/replace contract — the down-right clipped brush footprint with
/// no grid alignment, `skip_empty`'s two behaviours and the mutually exclusive
/// `from`/`to` vs `map` forms — and the retired grid-alignment wording is gone
/// from the descriptions and the slim instructions alike.
#[test]
fn stdio_tool_descriptions_document_skip_empty_map_and_the_pixels_contract() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "t5-contract-doc-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let listed = process.request(2, "tools/list", json!({}));

    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in ["skip_empty", "map", "互斥", "不串色", "向右下", "透明叠加"] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
    // #75 (T3): the slim instructions defer the pixels/copy/replace contract to
    // the `draw_batch` description asserted above.
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    // The retired thick-brush alignment rule and the retired destination
    // rejection are gone from both documents.
    for retired in ["必须是 N 的倍数", "或目标越界整次拒绝"] {
        assert!(!batch.contains(retired), "{retired} still in: {batch}");
        assert!(
            !instructions.contains(retired),
            "{retired} still in: {instructions}"
        );
    }
}

/// #62 (T7): the `undo` description and the server instructions document the
/// tightened undo limit and its one-way semantics — the history holds at most
/// 16 steps and 「撤回后无法再恢复」 — without naming any retired capability.
#[test]
fn stdio_undo_description_and_instructions_document_the_16_step_limit() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "t7-undo-doc-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let listed = process.request(2, "tools/list", json!({}));

    let undo = tool(&listed, "undo")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in ["16 步", "撤回后无法再恢复", "大于等于 1"] {
        assert!(undo.contains(phrase), "{phrase} missing from: {undo}");
    }
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    for phrase in ["16 步", "撤回后无法再恢复"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
}

/// #62 (T7) / #75 (T3): the `save_image` description documents the
/// `return_preview` rules — `pixel` (the default) attaches only the light 8x
/// pixel-art PNG and never the pattern sheet, `none` attaches no PNG at all,
/// `all` attaches every exported PNG — and the `draw_batch` description keeps
/// documenting the aggregated pre-validation (at most the first 10
/// step-numbered errors) and the closest-candidate suggestions next to the
/// embedded canvas summary; the slim instructions only keep the export step.
#[test]
fn stdio_tool_descriptions_document_the_export_preview_and_batch_diagnostics() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "t7-preview-doc-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let listed = process.request(2, "tools/list", json!({}));
    let instructions = initialized["instructions"].as_str().unwrap_or_default();

    let save = tool(&listed, "save_image")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "return_preview",
        "只附带 1 张 8 倍像素画",
        "不附带任何 PNG",
        "全部 PNG",
    ] {
        assert!(save.contains(phrase), "{phrase} missing from: {save}");
    }
    // #75 (T3): the slim instructions keep the export step in the workflow and
    // leave the `return_preview` matrix to the `save_image` description.
    for phrase in ["save_image", "导出"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }

    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    // #75 (T3): the aggregated pre-validation stays documented on `draw_batch`
    // and is no longer repeated in the instructions.
    for phrase in ["预校验", "前 10 条", "最接近的候选", "画布摘要"] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
}

/// #60 (T5): `create_canvas`'s initial `ops` run through the same structures
/// and pipeline as `draw_batch` — unaligned thick-brush `pixels`, transparent
/// `copy_region` and the `replace_color` map behave identically in one call,
/// and the built picture starts with zero undo steps.
#[test]
fn stdio_create_canvas_ops_share_the_pixels_copy_and_replace_contract() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":2,"background":"empty","palette":"221","preview":"pixel","ops":[
            {"type":"pixels","pixels":"0 0 正红 2 0 纯黑 3 0 纯黑","brush":1},
            {"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":0,"tx":2,"ty":0,"skip_empty":true},
            {"type":"replace_color","map":{"纯黑":"明黄"}}
        ]}}),
    );
    assert!(!tool_failed(&created), "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let img = image::load_from_memory(&tool_png(&created)).unwrap();
    let rgb = img.to_rgb8();
    // Row 0: [正红, 空格, 正红, 明黄] — the overlay copy kept the 纯黑 bead
    // under the source 空格 and the map then recolored it in one pass.
    assert_eq!(cell(&rgb, 0, 0), [0xFC, 0x3D, 0x46], "(0, 0)");
    assert_eq!(img.to_rgba8().get_pixel(8, 0).0[3], 0, "(1, 0) 空格");
    assert_eq!(cell(&rgb, 2, 0), [0xFC, 0x3D, 0x46], "(2, 0)");
    assert_eq!(cell(&rgb, 3, 0), [0xFB, 0xED, 0x56], "(3, 0)");
    // Row 1 stays empty.
    for x in 0..4 {
        assert_eq!(img.to_rgba8().get_pixel(x * 8, 8).0[3], 0, "({x}, 1)");
    }
}

#[test]
fn stdio_save_image_rejects_empty_stems_and_dot_dash_prefixed_names() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"filename-rules-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4}}),
    );
    let mut id = 2;
    for (filename, mode) in [
        (".png", "both"),
        ("..png", "both"),
        (".a.png", "pixel"),
        (".hidden.png", "pixel"),
        ("-a.png", "both"),
        ("-foo.png", "pixel"),
    ] {
        id += 1;
        let saved = process.request(
            id,
            "tools/call",
            json!({"name":"save_image","arguments":{"filename":filename,"output":mode}}),
        );
        assert_eq!(saved["isError"], true, "{filename} -> {saved}");
    }
    assert_eq!(
        std::fs::read_dir(output.path()).unwrap().count(),
        0,
        "a rejected save_image must leave no file (and no temp file) behind"
    );
}

#[test]
fn stdio_save_image_reports_lowercase_output_and_paired_names() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"output-mode-text-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4}}),
    );
    let pixel = process.request(
        3,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"lower-pixel","output":"pixel"}}),
    );
    assert_ne!(pixel["isError"], true, "{pixel}");
    let text = pixel["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("output=pixel"), "{text}");
    assert!(!text.contains("output=Pixel"), "{text}");
    let both = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"lower-both","output":"both"}}),
    );
    assert_ne!(both["isError"], true, "{both}");
    let text = both["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("output=both"), "{text}");
    assert!(!text.contains("output=Both"), "{text}");
    // The companion is the base plus `-pattern` before the extension.
    assert!(text.contains("lower-both.png"), "{text}");
    assert!(text.contains("lower-both-pattern.png"), "{text}");
    assert!(std::fs::read(output.path().join("lower-both.png")).is_ok());
    assert!(std::fs::read(output.path().join("lower-both-pattern.png")).is_ok());
    assert!(!output.path().join("lower-both-pattern-1.png").exists());
}

#[test]
fn stdio_save_image_preflights_an_explicit_collision_before_writing() {
    let output = tempfile::tempdir().unwrap();
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(1,"initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"collision-preflight-test","version":"1"}}));
    process.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4}}),
    );
    std::fs::write(output.path().join("taken-pattern.png"), b"keep").unwrap();
    let saved = process.request(
        3,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"taken","output":"both"}}),
    );
    assert_eq!(saved["isError"], true, "{saved}");
    let text = saved["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("已存在"), "{text}");
    assert!(
        saved["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block["type"] != "image"),
        "the preflight error must not encode or return any PNG: {saved}"
    );
    assert!(!output.path().join("taken.png").exists());
    assert_eq!(
        std::fs::read(output.path().join("taken-pattern.png")).unwrap(),
        b"keep"
    );
    assert_eq!(
        std::fs::read_dir(output.path()).unwrap().count(),
        1,
        "the collision preflight leaves no partial file and no temp file"
    );
}

/// #43: `--version` / `-V` print `pixeldraw <version>` and exit 0 without a
/// JSON-RPC handshake. The CLI decides the info commands before it resolves
/// the default output directory, so `current_dir()` cannot affect them (the
/// "current_dir() runs only on the default branch" fact is pinned by the unit
/// tests in `src/main.rs`, which also drive these paths with a failing
/// `current_dir`). #83 (T6): the printed version is pinned to the literal
/// `0.3.0` (an explicit frozen-contract update from the `CARGO_PKG_VERSION`
/// round-trip), so a version bump must update this assertion on purpose.
#[test]
fn cli_version_prints_the_version_without_a_handshake() {
    let cwd = tempfile::tempdir().expect("working directory");
    for flag in ["--version", "-V"] {
        let mut version = Process::spawn(cwd.path(), &[std::ffi::OsStr::new(flag)]);
        let line = version
            .stdout
            .recv_timeout(TIMEOUT)
            .expect("version stdout timed out or closed")
            .expect("read version");
        assert_eq!(line, "pixeldraw 0.3.0");
        assert!(version.wait().success(), "{flag} must exit 0");
        // That line is everything the command says: no JSON-RPC follows.
        assert!(
            version.stdout.recv_timeout(TIMEOUT).is_err(),
            "{flag} must not start a JSON-RPC handshake"
        );
    }
}

/// #43: an explicit `--output-dir` is used verbatim and never falls back to the
/// default `<cwd>/output` branch: the exports land in the named directory and
/// the working directory stays untouched (no `output` directory appears in
/// it).
#[test]
fn explicit_output_dir_lands_exports_without_touching_the_working_directory() {
    let cwd = tempfile::tempdir().expect("working directory");
    let output = tempfile::tempdir().expect("explicit output directory");
    assert_ne!(output.path(), cwd.path());
    let mut process = Process::spawn(
        cwd.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "explicit-output-dir-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4}}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let saved = process.request(
        3,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"explicit-dir","output":"both"}}),
    );
    assert_ne!(saved["isError"], true, "{saved}");
    for name in ["explicit-dir.png", "explicit-dir-pattern.png"] {
        assert!(
            output.path().join(name).is_file(),
            "{name} must land in the explicit --output-dir"
        );
    }
    assert!(
        !cwd.path().join("output").exists(),
        "the default <cwd>/output branch must not run for an explicit --output-dir"
    );
    assert_eq!(
        std::fs::read_dir(cwd.path()).unwrap().count(),
        0,
        "the working directory stays untouched"
    );
}

/// #70 (T7): the end-to-end closing composition over the protocol layer — one
/// `create_canvas` (with `sprites` and initial ops) and one `draw_batch`
/// together use all eight new primitives and the request-scoped templates
/// (`grid`, `sprite`, `symmetry`, `polygon`, `rounded_rect`, `mirror`,
/// `outline`, `curve` closed fill + `sprites`), and the hand-derived grid lands
/// cell for cell — including the mirrored curve fill overwriting the earlier
/// ring cells. Unknown fields are rejected at the op and the nested sub-op
/// layer, twelve bad steps still report only the first ten numbered lines, a
/// fully clipped `symmetry` child warns in the nested wording, and the whole
/// batch is exactly one undo step that restores the `create_canvas` picture.
#[test]
fn stdio_symmetry_and_every_new_primitive_compose_end_to_end() {
    fn assert_grid(image: &image::RgbaImage, rows: &[&str; 8]) {
        for (y, row) in rows.iter().enumerate() {
            for (x, mark) in row.chars().enumerate() {
                let expected = match mark {
                    'K' => [0u8, 0, 0, 255],
                    'R' => [0xFCu8, 0x3D, 0x46, 255],
                    '.' => [0u8, 0, 0, 0],
                    other => panic!("unexpected grid mark {other}"),
                };
                assert_eq!(
                    rgba_at(image, x as u32, y as u32),
                    expected,
                    "cell ({x}, {y}) of row {y}: {row}"
                );
            }
        }
    }

    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    // One-call build: a character matrix, a placed template and a symmetric
    // bead — on an empty canvas, so 空格 stays transparent.
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{
            "width":8,"height":8,"palette":"221","background":"empty","preview":"pixel",
            "sprites":{"点":{"legend":{"b":"正红"},"rows":["b"]}},
            "ops":[
                {"type":"grid","x":0,"y":0,"legend":{"a":"纯黑"},"rows":["a.",".a"]},
                {"type":"sprite","name":"点","x":2,"y":0},
                {"type":"symmetry","axis":"x","ops":[{"type":"pixels","pixels":"0 2 正红"}]}
            ]
        }}),
    );
    assert_ne!(created["isError"], true, "{created}");
    let text = created["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("可撤回 0 步"), "{text}");
    let initial_png = tool_png(&created);
    let initial = image::load_from_memory(&initial_png).unwrap().to_rgba8();
    // Hand-derived rows: `K . R . . . . .` / `. K . . . . . .` /
    // `R . . . . . . R` / five empty rows — (0,2)'s mirror at cx2 = 7 is (7,2).
    assert_grid(
        &initial,
        &[
            "K.R.....", ".K......", "R......R", "........", "........", "........", "........",
            "........",
        ],
    );

    // The batch composes the remaining primitives over that picture: a filled
    // square polygon, a radius-0 rounded rect (= rect), a mirror copy of it,
    // a one-cell ring around the two blocks and — inside a `symmetry` scope —
    // a closed curve fill whose writes land on both sides.
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"preview":"pixel","ops":[
            {"type":"polygon","points":[[4,4],[6,4],[6,6],[4,6]],"color":"纯黑","fill":true},
            {"type":"rounded_rect","x0":0,"y0":4,"x1":1,"y1":5,"radius":0,"color":"正红","fill":true},
            {"type":"mirror","axis":"horizontal","center":3.5,"x0":0,"y0":4,"x1":1,"y1":5},
            {"type":"outline","color":"纯黑","connectivity":4,"x0":3,"y0":3,"x1":7,"y1":6},
            {"type":"symmetry","axis":"x","ops":[
                {"type":"curve","points":[[0,7],[1,5],[3,7]],"fill":true,"color":"正红"}
            ]}
        ]}}),
    );
    assert_ne!(drawn["isError"], true, "{drawn}");
    let text = drawn["content"][0]["text"].as_str().unwrap();
    // 5 top-level steps plus the `symmetry` child: 6 executed steps, one undo.
    assert!(text.contains("批量已执行 6 步"), "{text}");
    assert!(text.contains("可撤回 1 步"), "{text}");
    assert!(!text.contains("非阻塞警告"), "{text}");
    let final_grid = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgba8();
    // Hand-derived rows over the initial picture:
    // `....KKKK` — the ring row above the blocks;
    // `RR.KKKRR` — rounded rect + ring column + polygon + mirrored rect;
    // `RRR.KRRR` — the curve fill (cols 0-2) plus its mirror (cols 5-7) over
    //              the earlier ring row, with the ring at (4,6) surviving;
    // `RRRRRRRR` — the closing edge plus its mirror.
    assert_grid(
        &final_grid,
        &[
            "K.R.....", ".K......", "R......R", "....KKKK", "RR.KKKRR", "RR.KKKRR", "RRR.KRRR",
            "RRRRRRRR",
        ],
    );

    // One undo step restores the whole `create_canvas` picture.
    let undone = process.request(4, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), initial_png);
    let kept = process.request(
        5,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-compose","output":"pixel"}}),
    );
    let kept_png = tool_png(&kept);

    // Unknown fields are rejected at both layers — in a sub-operation and in
    // the `symmetry` payload itself — and neither touches the picture.
    let mut id = 6u64;
    for payload in [
        json!({"type":"symmetry","axis":"x","ops":[
            {"type":"pixels","pixels":"0 0 纯黑","colour":"红"}
        ]}),
        json!({"type":"symmetry","axis":"x","ops":[
            {"type":"pixels","pixels":"0 0 纯黑"}
        ],"flip":true}),
    ] {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_batch","arguments":{"ops":[payload]}}),
        );
        id += 1;
        assert!(tool_failed(&response), "{response}");
        assert!(
            failure_text(&response).contains("unknown field"),
            "{}",
            failure_text(&response)
        );
    }

    // Twelve bad steps aggregate to the first ten numbered lines and name the
    // total; the picture stays as it was.
    let bad_rect = || json!({"type":"rect","x0":0,"y0":0,"x1":0,"y1":0,"color":"彩虹","fill":true});
    let flooded = process.exchange(
        id,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":vec![bad_rect(); 12]}}),
    );
    id += 1;
    assert!(tool_failed(&flooded), "{flooded}");
    let text = failure_text(&flooded);
    assert!(text.contains("- 第 10 步（rect）："), "{text}");
    assert!(!text.contains("- 第 11 步"), "{text}");
    assert!(
        text.contains("（共 12 条错误，仅显示前 10 条。）"),
        "{text}"
    );
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"kept-compose-2","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(tool_png(&still), kept_png);

    // A fully clipped `symmetry` child warns in the nested wording and the
    // scope itself stays the stamped family.
    let warned = process.request(
        id,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"symmetry","axis":"x","ops":[
                {"type":"grid","x":200,"y":200,"legend":{"a":"纯黑"},"rows":["a"]}
            ]}
        ]}}),
    );
    assert_ne!(warned["isError"], true, "{warned}");
    let text = warned["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("非阻塞警告（不影响本次结果）："), "{text}");
    assert!(
        text.contains(
            "- 第 1 步（symmetry）：子操作第 1 步（grid）参数合法，但裁剪后没有格子落入画布，该子操作未写入任何格子。"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "- 第 1 步（symmetry）参数合法，但裁剪后没有格子落入画布，本步未写入任何格子。"
        ),
        "{text}"
    );
}

/// #70 (T7) / #75 (T3): the documentation closing pass — the `create_canvas` /
/// `draw_batch` descriptions and the server instructions all document the
/// complete kept op surface: the eight new primitives and the request-scoped
/// `sprites` templates, with the `symmetry` scope's axis, half-integer
/// centers, nesting cap and expanded step counting spelled out next to the
/// honest 18-op count (on `draw_batch`, the op contract reference), and no
/// out-of-scope drawing ability ever promised.
#[test]
fn stdio_tool_descriptions_document_the_symmetry_scope_and_every_new_primitive() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "closing-doc-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let listed = process.request(2, "tools/list", json!({}));

    for name in ["create_canvas", "draw_batch"] {
        let description = tool(&listed, name)["description"]
            .as_str()
            .unwrap_or_default();
        // The eight new primitives and the request-scoped templates — the
        // #75 (T3) slim `create_canvas` description names them and defers the
        // per-op contracts to `draw_batch`.
        for phrase in [
            "grid",
            "sprite",
            "sprites",
            "polygon",
            "rounded_rect",
            "curve",
            "mirror",
            "outline",
            "symmetry",
        ] {
            assert!(
                description.contains(phrase),
                "{phrase} missing from {name}: {description}"
            );
        }
    }
    // The `symmetry` scope contract: axis, half-integer centers, nesting
    // cap and expanded step counting — kept on the batch op reference.
    let batch = tool(&listed, "draw_batch")["description"]
        .as_str()
        .unwrap_or_default();
    for phrase in [
        "18 种操作",
        "axis",
        "center_x",
        "center_y",
        "0.5",
        "嵌套不超过 2 层",
        "1024 步",
        "- 清为空格（不是 H2 白豆）",
    ] {
        assert!(
            batch.contains(phrase),
            "{phrase} missing from draw_batch: {batch}"
        );
    }
    for name in ["create_canvas", "draw_batch"] {
        let description = tool(&listed, name)["description"]
            .as_str()
            .unwrap_or_default();
        assert!(
            description.contains("18 种操作"),
            "18 种操作 missing from {name}: {description}"
        );
    }

    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    for phrase in [
        "grid",
        "sprite",
        "sprites",
        "polygon",
        "rounded_rect",
        "curve",
        "mirror",
        "outline",
        "symmetry",
        "18 种操作",
        "axis",
        "center_x",
        "四向对称",
        "嵌套不超过 2 层",
    ] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }

    // The spec's out-of-scope abilities are never promised anywhere; #75 (T3):
    // dithering may only appear as the flat-shading prohibition 「避免抖动」.
    let mut copy = instructions.to_string();
    for name in ["create_canvas", "draw_batch"] {
        copy.push('\n');
        copy.push_str(
            tool(&listed, name)["description"]
                .as_str()
                .unwrap_or_default(),
        );
    }
    for out_of_scope in ["gradient", "dither", "渐变", "像素文字"] {
        assert!(
            !copy.contains(out_of_scope),
            "{out_of_scope} promised in: {copy}"
        );
    }
    for (start, _) in copy.match_indices("抖动") {
        assert!(
            copy[..start].ends_with("避免"),
            "dithering promised instead of avoided in: {copy}"
        );
    }
}

/// #55 / #73 (T1), highest seam: `match_colors` runs end to end over the
/// protocol layer — before any canvas it matches inside the requested `palette`
/// and normalizes each input color to an uppercase `#RRGGBB`, a created canvas
/// locks the answer to its palette (an explicit `palette` is ignored and the
/// first line says so), `top_k` picks the candidate count, and a repeated call
/// answers byte-identically.
#[test]
fn stdio_match_colors_matches_the_locked_palette_end_to_end() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());

    let matched = process.request(
        2,
        "tools/call",
        json!({"name":"match_colors","arguments":{
            "colors":["#FEFFFF"," #fF8800 "],
            "palette":"221",
            "top_k":2
        }}),
    );
    assert!(!tool_failed(&matched), "{matched}");
    assert_eq!(
        matched["content"][0]["text"].as_str().unwrap(),
        "色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：\n\
         #FEFFFF -> 雪白 H2 #FEFFFF (Δ=0.000) | 纯白 H1 #FDFBFF (Δ=0.010)\n\
         #FF8800 -> 橙黄 A7 #FE8B4C (Δ=0.035) | 橘橙 A10 #F77C31 (Δ=0.039)"
    );
    let again = process.request(
        3,
        "tools/call",
        json!({"name":"match_colors","arguments":{
            "colors":["#FEFFFF"," #fF8800 "],
            "palette":"221",
            "top_k":2
        }}),
    );
    assert_eq!(
        serde_json::to_string(&again["result"]).unwrap(),
        serde_json::to_string(&matched["result"]).unwrap(),
        "a repeated call must answer byte-identically"
    );

    // With a canvas the answer is locked to the canvas's pack and the first
    // line says so — the exact beads stay the same single-pack ranking.
    let created = process.request(
        4,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"221","preview":"pixel"}}),
    );
    assert!(!tool_failed(&created), "{created}");
    let locked = process.request(
        5,
        "tools/call",
        json!({"name":"match_colors","arguments":{"colors":["#FDFBFF"],"palette":"221","top_k":3}}),
    );
    assert!(!tool_failed(&locked), "{locked}");
    let text = locked["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text,
        "当前图纸已锁定色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：\n\
         #FDFBFF -> 纯白 H1 #FDFBFF (Δ=0.000) | 雪白 H2 #FEFFFF (Δ=0.010) | 乳白 H18 #FFFDF0 (Δ=0.022)"
    );

    let short = process.request(
        6,
        "tools/call",
        json!({"name":"match_colors","arguments":{"colors":["#FDFBFF"],"top_k":1}}),
    );
    assert_eq!(
        short["content"][0]["text"].as_str().unwrap(),
        "当前图纸已锁定色卡包 mard-221（pack_id=1），Δ 为 Oklab 感知色差（0 为精确命中，越小越接近）：\n\
         #FDFBFF -> 纯白 H1 #FDFBFF (Δ=0.000)"
    );
}

/// #55 / #73 (T1), highest seam: every bad `match_colors` input rejects the
/// whole call — `colors` outside 1..=64, `top_k` outside 1..=10 and the
/// aggregated illegal-hex list with 1-based positions and raw values (capped at
/// ten items) — while the call stays pure reading: the canvas, its locked
/// palette and the undo history are exactly what they were.
#[test]
fn stdio_match_colors_rejects_bad_input_and_never_touches_the_canvas() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"221","preview":"pixel"}}),
    );
    let blank = tool_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[{"type":"pixels","pixels":"0 0 纯黑"}]}}),
    );
    let painted = tool_png(&drawn);

    let mut id = 4u64;
    let mut call = |arguments: Value| {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"match_colors","arguments":arguments}),
        );
        id += 1;
        assert!(tool_failed(&response), "{response}");
        failure_text(&response)
    };

    let empty = call(json!({"colors":[]}));
    assert!(
        empty.contains("colors") && empty.contains("不能为空"),
        "{empty}"
    );

    let mut oversized = Vec::new();
    oversized.extend(std::iter::repeat_n("#000000", 65));
    let oversized = call(json!({"colors":oversized}));
    assert!(
        oversized.contains("64") && oversized.contains("65"),
        "{oversized}"
    );

    for bad in [0, 11] {
        let text = call(json!({"colors":["#000000"],"top_k":bad}));
        assert!(
            text.contains("top_k") && text.contains("1 到 10") && text.contains(&format!("{bad}")),
            "top_k={bad}: {text}"
        );
    }

    let aggregated = call(json!({"colors":["#FEFFFF","fff","#FF880011","red",""]}));
    assert!(aggregated.contains("共 4 个非法色值"), "{aggregated}");
    assert!(
        aggregated.contains("第 2 项「fff」") && aggregated.contains("3 位简写"),
        "{aggregated}"
    );
    assert!(
        aggregated.contains("第 3 项「#FF880011」") && aggregated.contains("8 位"),
        "{aggregated}"
    );
    assert!(
        aggregated.contains("第 4 项「red」") && aggregated.contains("非法字符"),
        "{aggregated}"
    );
    assert!(
        aggregated.contains("第 5 项「」") && aggregated.contains("空字符串"),
        "{aggregated}"
    );

    let mut many = vec!["#FEFFFF"];
    many.extend(std::iter::repeat_n("zzz", 12));
    let capped = call(json!({"colors":many}));
    assert!(
        capped.contains("共 12 个非法色值") && capped.contains("前 10"),
        "{capped}"
    );
    assert!(capped.contains("第 2 项"), "{capped}");
    assert!(capped.contains("第 11 项"), "{capped}");
    assert!(!capped.contains("第 12 项"), "{capped}");

    // Pure reading, on the success path and every rejection alike: the canvas
    // is still the painted one and the history still holds exactly the one
    // draw_batch step.
    let matched = process.request(
        id,
        "tools/call",
        json!({"name":"match_colors","arguments":{"colors":["#FEFFFF"],"top_k":1}}),
    );
    id += 1;
    assert!(!tool_failed(&matched), "{matched}");
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"after-match","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(tool_png(&still), painted);
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(tool_png(&undone), blank);
    let empty_undo = process.exchange(id + 1, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty_undo), "{empty_undo}");
}

/// Whether the copy names a retired geometry parameter (`cx` / `cy` / `rx` /
/// `ry`) as a bare token — historical-errata noise the slim instructions and
/// tool descriptions must not carry. Letters around a match (the `ry` inside
/// `symmetry`, say) do not count as naming the parameter.
fn mentions_retired_param(text: &str) -> bool {
    for token in ["cx", "cy", "rx", "ry"] {
        for (start, _) in text.match_indices(token) {
            let before = text[..start].chars().next_back();
            let after = text[start + token.len()..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphabetic());
            if edge(before) && edge(after) {
                return true;
            }
        }
    }
    false
}

/// #55 / #75 (T3): the server instructions read like one compact perler-bead
/// workflow note instead of a historical errata list — exactly the six kept
/// tools, the complete eighteen-op list, the recommended single-round workflow
/// (palette → canvas → batch → export), the flat-shading style guide and the
/// merge-your-strokes etiquette, with no retired-parameter noise and well
/// under the pre-slim 2,945-character budget.
#[test]
fn stdio_instructions_slim_to_a_flat_shading_single_round_workflow() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = Process::spawn(
        output.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            output.path().as_os_str(),
        ],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "slim-instructions-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap_or_default();

    // Exactly the six kept tools, each named.
    assert!(instructions.contains("6 个工具"), "{instructions}");
    for name in [
        "create_canvas",
        "draw_batch",
        "list_colors",
        "match_colors",
        "undo",
        "save_image",
    ] {
        assert!(
            instructions.contains(name),
            "{name} missing from: {instructions}"
        );
    }

    // The complete eighteen-op list, count and names together.
    assert!(instructions.contains("18 种操作"), "{instructions}");
    for op in [
        "pixels",
        "line",
        "rect",
        "triangle",
        "circle",
        "ellipse",
        "diamond",
        "curve",
        "grid",
        "polygon",
        "rounded_rect",
        "flood_fill",
        "replace_color",
        "copy_region",
        "mirror",
        "outline",
        "sprite",
        "symmetry",
    ] {
        assert!(
            instructions.contains(op),
            "op {op} missing from: {instructions}"
        );
    }

    // The recommended single-round workflow, in order.
    for phrase in ["定精简色盘", "铺底", "补色块", "自查", "导出"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }
    let workflow = instructions
        .split("推荐单轮工作流")
        .nth(1)
        .unwrap_or_default();
    let steps: Vec<usize> = ["match_colors", "create_canvas", "draw_batch", "save_image"]
        .iter()
        .map(|step| {
            workflow
                .find(step)
                .unwrap_or_else(|| panic!("{step} missing from the workflow: {instructions}"))
        })
        .collect();
    assert!(
        steps.windows(2).all(|pair| pair[0] < pair[1]),
        "single-round workflow out of order: {instructions}"
    );

    // One submission per multiple strokes, never parallel drawing calls.
    for phrase in ["合并", "禁止并行"] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }

    // The perler-bead style guide: clean flat shading, a restrained palette,
    // no dithering and no stray single beads — plus which op family to reach
    // for in each situation.
    for phrase in [
        "扁平色块",
        "flat shading",
        "克制",
        "避免抖动",
        "零散",
        "精细局部",
        "大块面",
        "对称结构",
        "包边",
    ] {
        assert!(
            instructions.contains(phrase),
            "{phrase} missing from: {instructions}"
        );
    }

    // No historical noise: no redo guidance, no retired parameters, no
    // internal names, no errata talk.
    for noise in [
        "redo",
        "重做",
        "已废弃",
        "已废止",
        "旧参数",
        "勘误",
        "内部函数",
    ] {
        assert!(
            !instructions.contains(noise),
            "{noise} still in: {instructions}"
        );
    }
    assert!(
        !mentions_retired_param(instructions),
        "retired parameter named in: {instructions}"
    );

    // The slim budget: clearly below the pre-slim 2,945 characters.
    let length = instructions.chars().count();
    assert!(
        length <= 1_200,
        "instructions grew to {length} chars: {instructions}"
    );
}

/// #55 / #75 (T3): the six tool descriptions drop the historical errata —
/// retired diamond parameters, internal names, `redo` steering and duplicated
/// op-by-op explanations — while every key contract stays discoverable (size
/// and step caps, whole-batch rejection on an illegal color, clipping and
/// out-of-range rules, export modes and filename rules), and the six together
/// stay well under the pre-slim 6,859-character budget.
#[test]
fn stdio_tool_descriptions_stay_slim_and_keep_the_key_contracts() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    let mut total = 0usize;
    for name in [
        "create_canvas",
        "list_colors",
        "match_colors",
        "draw_batch",
        "undo",
        "save_image",
    ] {
        let description = tool(&listed, name)["description"]
            .as_str()
            .unwrap_or_default();
        assert!(!description.is_empty(), "{name} lost its description");
        total += description.chars().count();
        for noise in [
            "redo",
            "重做",
            "已废弃",
            "已废止",
            "旧参数",
            "勘误",
            "内部函数",
        ] {
            assert!(
                !description.contains(noise),
                "{noise} still in {name}: {description}"
            );
        }
        assert!(
            !mentions_retired_param(description),
            "retired parameter named in {name}: {description}"
        );
    }
    assert!(total <= 5_200, "the six descriptions grew to {total} chars");

    // Key contracts stay discoverable next to the schema constraints.
    let description = |name: &str| {
        tool(&listed, name)["description"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let create = description("create_canvas");
    for phrase in [
        "1 到 128",
        "色卡包",
        "锁定",
        "不覆盖已有图纸",
        "background_color",
        "互斥",
    ] {
        assert!(create.contains(phrase), "{phrase} missing from: {create}");
    }
    let batch = description("draw_batch");
    for phrase in [
        "1024 步",
        "2 MiB（2097152 字节）",
        "65536",
        "16384",
        "整批拒绝",
        "裁剪",
        "-128",
        "256",
        "颜色非法",
    ] {
        assert!(batch.contains(phrase), "{phrase} missing from: {batch}");
    }
    let save = description("save_image");
    for phrase in [
        "pixel",
        "pattern",
        "both",
        // #81 (T4): the data trio and its `output=all` combination are part of
        // the published contract now.
        "bfp",
        "all",
        ".manifest.json",
        "canvas_sha256",
        "不覆盖",
        "-pattern",
        "200 字节",
        "Windows 设备名",
        "return_preview",
    ] {
        assert!(save.contains(phrase), "{phrase} missing from: {save}");
    }
    let undo = description("undo");
    for phrase in ["16 步", "大于等于 1", "撤回后无法再恢复"] {
        assert!(undo.contains(phrase), "{phrase} missing from: {undo}");
    }
    let matched = description("match_colors");
    for phrase in ["Oklab", "top_k", "1 到 10", "聚合报错", "只读"] {
        assert!(matched.contains(phrase), "{phrase} missing from: {matched}");
    }
    let list = description("list_colors");
    for phrase in ["#RRGGBB", "series", "A、B、C、D、E、F、G、H、M"] {
        assert!(list.contains(phrase), "{phrase} missing from: {list}");
    }
}

/// #55 / #76 (T4): the repo docs name every tool `tools/list` publishes, so a
/// reader never meets a stale surface. Lightweight on purpose — the tool-name
/// sets must agree, the prose is free to differ.
#[test]
fn stdio_repo_docs_name_every_published_tool() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|entry| entry["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names.len(), 6, "{listed}");

    for (path, doc) in [
        ("AGENTS.md", include_str!("../AGENTS.md")),
        ("README.md", include_str!("../README.md")),
        ("README.zh-CN.md", include_str!("../README.zh-CN.md")),
    ] {
        for name in &names {
            assert!(doc.contains(*name), "{path} does not name {name}");
        }
    }
}
