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
            "copy_region",
            "create_canvas",
            "draw_batch",
            "draw_circle",
            "draw_curve",
            "draw_diamond",
            "draw_ellipse",
            "draw_line",
            "draw_motif",
            "draw_pixels",
            "draw_rect",
            "draw_triangle",
            "fill_background",
            "flip_region",
            "flood_fill",
            "inspect_canvas",
            "list_colors",
            "move_region",
            "redo",
            "replace_color",
            "save_image",
            "undo"
        ]
    );

    let created = process.request(
        3,
        "tools/call",
        json!({
            "name": "create_canvas", "arguments": {"width": 8, "height": 8, "palette": "24"}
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
            "name": "draw_pixels",
            "arguments": {"pixels": "0 0 C4\n4 0 A4\n0 4 B5\n4 4 F5", "brush": 4}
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
        json!({
            "name": "save_image", "arguments": {"filename": "first-icon.png"}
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
    let reference = save["inputSchema"]["properties"]["output"]["$ref"]
        .as_str()
        .unwrap();
    let output_schema = save["inputSchema"]
        .pointer(reference.trim_start_matches('#'))
        .unwrap();
    assert_eq!(output_schema["enum"], json!(["pixel", "pattern", "both"]));
    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"background":"empty"}}),
    );
    let blank = image::load_from_memory(&response_png(&created))
        .unwrap()
        .to_rgba8();
    assert!(blank.pixels().all(|p| p.0[3] == 0));
    process.request(
        4,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 H2 1 0 H7 2 0 A1 2 0 -"}}),
    );
    let saved = process.request(
        5,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"test","output":"both"}}),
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
fn stdio_shapes_and_fill_export_the_same_state_as_pixels() {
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
        for batch in [false, true] {
            call(
                "create_canvas",
                json!({"width":8,"height":8,"background":background}),
            );
            let ops = vec![
                json!({"type":"line","x0":0,"y0":0,"x1":7,"y1":0,"color":"f5"}),
                json!({"type":"rect","x0":0,"y0":1,"x1":3,"y1":3,"color":"H7","fill":true}),
                json!({"type":"flood_fill","x":7,"y":7,"color":"A4"}),
                json!({"type":"pixels","pixels":"0 0 -"}),
            ];
            let preview = if batch {
                call("draw_batch", json!({"ops":ops}))
            } else {
                let mut result = Value::Null;
                for (mut op, name) in
                    ops.into_iter()
                        .zip(["draw_line", "draw_rect", "flood_fill", "draw_pixels"])
                {
                    op.as_object_mut().unwrap().remove("type");
                    result = call(name, op);
                }
                result
            };
            let name = format!("{background}-{batch}");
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
            let expected = call("draw_pixels", json!({"pixels":pixels}));
            assert_eq!(response_png(&preview), response_png(&expected));
            let control = format!("{name}-control");
            call("save_image", json!({"filename":control,"output":"both"}));
            for suffix in [".png", "-pattern.png"] {
                assert_eq!(
                    std::fs::read(output.path().join(format!("{name}{suffix}"))).unwrap(),
                    std::fs::read(output.path().join(format!("{control}{suffix}"))).unwrap(),
                    "{background}, batch={batch}, {suffix}"
                );
            }
        }
    }
}

#[test]
fn stdio_fill_background_overwrites_existing_pixels() {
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
            "clientInfo": {"name": "fill-background-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let schema = process.request(2, "tools/list", json!({}));
    let tool = schema["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "fill_background")
        .expect("fill_background tool");
    assert!(tool["description"].as_str().unwrap().contains("每一个格子"));
    let required = tool["inputSchema"]["required"]
        .as_array()
        .expect("fill_background parameters");
    assert!(required.iter().any(|name| name == "color"));

    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let same = process.request(
        4,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"H2"}}),
    );
    assert_ne!(same["isError"], true, "{same}");
    assert!(
        same["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("改写 0 个")
    );
    let no_undo = process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(no_undo["isError"], true, "{no_undo}");

    process.request(
        6,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 H7 7 7 A4 3 3 F2"}}),
    );
    let rejected = process.request(
        7,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"彩虹"}}),
    );
    assert_eq!(rejected["isError"], true, "{rejected}");

    let filled = process.request(
        8,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"中国红"}}),
    );
    let image = image::load_from_memory(&response_png(&filled))
        .unwrap()
        .to_rgb8();
    assert!(image.pixels().all(|pixel| pixel.0 == [0xE7, 0x00, 0x2F]));

    let undone = process.request(
        9,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":1}}),
    );
    let restored = image::load_from_memory(&response_png(&undone))
        .unwrap()
        .to_rgb8();
    assert_eq!(restored.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(restored.get_pixel(56, 56).0, [0xFB, 0xED, 0x56]);
    assert_eq!(restored.get_pixel(24, 24).0, [0xFC, 0x3D, 0x46]);
    assert_eq!(restored.get_pixel(8, 0).0, [254, 255, 255]);

    process.request(
        10,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"background":"empty","palette":"24"}}),
    );
    let black = process.request(
        11,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"纯黑"}}),
    );
    let black_img = image::load_from_memory(&response_png(&black))
        .unwrap()
        .to_rgba8();
    assert!(black_img.pixels().all(|pixel| pixel.0 == [0, 0, 0, 255]));
    let cleared = process.request(12, "tools/call", json!({"name":"undo","arguments":{}}));
    let cleared_img = image::load_from_memory(&response_png(&cleared))
        .unwrap()
        .to_rgba8();
    assert!(cleared_img.pixels().all(|pixel| pixel.0[3] == 0));
}

#[test]
fn stdio_create_canvas_background_color_updates_when_refilled() {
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
            "clientInfo": {"name": "background-color-test", "version": "1"}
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
    assert!(description.contains("fill_background"));
    let properties = &tool["inputSchema"]["properties"];
    assert!(properties["background_color"].is_object(), "{properties}");
    let required = tool["inputSchema"]["required"].as_array();
    assert!(
        required.is_none_or(|names| !names.iter().any(|name| name == "background_color")),
        "background_color must stay optional: {required:?}"
    );

    let created = process.request(
        3,
        "tools/call",
        json!({
            "name": "create_canvas",
            "arguments": {"width": 8, "height": 8, "palette": "24", "background_color": "正红"}
        }),
    );
    assert_ne!(created["isError"], true, "{created}");
    assert!(
        created["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("背景为 正红（F2）")
    );
    let red = image::load_from_memory(&response_png(&created))
        .unwrap()
        .to_rgb8();
    assert!(red.pixels().all(|pixel| pixel.0 == [0xFC, 0x3D, 0x46]));

    let omitted = process.request(
        4,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    assert!(
        omitted["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("背景为 雪白（H2）")
    );
    let white = image::load_from_memory(&response_png(&omitted))
        .unwrap()
        .to_rgb8();
    assert!(white.pixels().all(|pixel| pixel.0 == [254, 255, 255]));

    let rejected = process.request(
        5,
        "tools/call",
        json!({
            "name": "create_canvas",
            "arguments": {
                "width": 8,
                "height": 8,
                "palette": "24",
                "background": "empty",
                "background_color": "纯黑"
            }
        }),
    );
    assert_eq!(rejected["isError"], true, "{rejected}");
    let still_white = process.request(
        6,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"H2"}}),
    );
    assert!(
        still_white["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("改写 0 个")
    );
    assert!(
        still_white["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("当前背景色为 雪白（H2）")
    );
    let no_undo = process.request(7, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(no_undo["isError"], true, "{no_undo}");

    process.request(
        8,
        "tools/call",
        json!({
            "name": "create_canvas",
            "arguments": {"width": 8, "height": 8, "palette": "24", "background_color": "F2"}
        }),
    );
    process.request(
        9,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 H7"}}),
    );
    let filled = process.request(
        10,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"中国红"}}),
    );
    assert!(
        filled["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("当前背景色为 中国红（F5）")
    );
    let china = image::load_from_memory(&response_png(&filled))
        .unwrap()
        .to_rgb8();
    assert!(china.pixels().all(|pixel| pixel.0 == [0xE7, 0x00, 0x2F]));

    let undone = process.request(11, "tools/call", json!({"name":"undo","arguments":{}}));
    let restored = image::load_from_memory(&response_png(&undone))
        .unwrap()
        .to_rgb8();
    assert_eq!(restored.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(restored.get_pixel(8, 0).0, [0xFC, 0x3D, 0x46]);
    let remembered = process.request(
        12,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"正红"}}),
    );
    let remembered_text = remembered["content"][0]["text"].as_str().unwrap();
    assert!(remembered_text.contains("改写 1 个"), "{remembered_text}");
    assert!(
        remembered_text.contains("当前背景色为 正红（F2）"),
        "{remembered_text}"
    );
}

#[test]
fn stdio_move_region_changes_preview_and_pattern_codes() {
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
            "clientInfo": {"name": "move-region-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let listed = process.request(2, "tools/list", json!({}));
    let tools = listed["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 22);
    let move_tool = tools
        .iter()
        .find(|tool| tool["name"] == "move_region")
        .expect("move_region tool");
    let required = move_tool["inputSchema"]["required"].as_array().unwrap();
    for name in ["x0", "y0", "x1", "y1"] {
        assert!(required.iter().any(|item| item == name), "{required:?}");
    }
    assert!(required.iter().all(|item| item != "dx" && item != "tx"));

    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        4,
        "tools/call",
        json!({
            "name": "draw_pixels",
            "arguments": {"pixels": "0 0 F5 1 0 H7 0 1 A4 1 1 - 3 0 C4"}
        }),
    );
    let before = response_png(&drawn);
    assert_ne!(before, blank);

    let moved = process.request(
        5,
        "tools/call",
        json!({
            "name": "move_region",
            "arguments": {"x0": 1, "y0": 1, "x1": 0, "y1": 0, "dx": 3, "dy": 1}
        }),
    );
    assert_ne!(moved["isError"], true, "{moved}");
    let text = moved["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, "已将 (0,0)-(1,1) 的内容移动到 (3,1)-(4,2)。");
    let after = response_png(&moved);
    assert_ne!(after, before);
    let preview = image::load_from_memory(&after).unwrap().to_rgba8();
    assert_eq!(preview.get_pixel(0, 0).0, [254, 255, 255, 255]);
    assert_eq!(preview.get_pixel(8, 8).0, [254, 255, 255, 255]);
    assert_eq!(preview.get_pixel(24, 0).0, [0x41, 0xCC, 0xFF, 255]);
    assert_eq!(preview.get_pixel(24, 8).0, [0xE7, 0x00, 0x2F, 255]);
    assert_eq!(preview.get_pixel(32, 8).0, [0, 0, 0, 255]);
    assert_eq!(preview.get_pixel(24, 16).0, [0xFB, 0xED, 0x56, 255]);
    assert_eq!(preview.get_pixel(32, 16).0[3], 0);

    process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"moved","output":"pattern"}}),
    );
    process.request(
        7,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    process.request(
        8,
        "tools/call",
        json!({
            "name": "draw_pixels",
            "arguments": {"pixels": "3 0 C4 3 1 F5 4 1 H7 3 2 A4 4 2 -"}
        }),
    );
    process.request(
        9,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"moved-control","output":"pattern"}}),
    );
    assert_eq!(
        std::fs::read(output.path().join("moved.png")).unwrap(),
        std::fs::read(output.path().join("moved-control.png")).unwrap()
    );
}

fn tool_failed(response: &Value) -> bool {
    response.get("error").is_some() || response["result"]["isError"] == true
}

fn cell(image: &image::RgbImage, x: u32, y: u32) -> [u8; 3] {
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
    let tools = listed["tools"].as_array().expect("tools");
    let circle = tools
        .iter()
        .find(|tool| tool["name"] == "draw_circle")
        .expect("draw_circle");
    let ellipse = tools
        .iter()
        .find(|tool| tool["name"] == "draw_ellipse")
        .expect("draw_ellipse");
    let circle_desc = circle["description"].as_str().unwrap();
    assert!(circle_desc.contains("直径"));
    assert!(circle_desc.contains("diameter"));
    assert!(ellipse["description"].as_str().unwrap().contains("width"));
    let circle_props = &circle["inputSchema"]["properties"];
    for name in ["x", "y", "diameter", "color", "fill"] {
        assert!(circle_props[name].is_object(), "{circle_props}");
    }
    for retired in ["cx", "cy", "radius"] {
        assert!(circle_props.get(retired).is_none(), "{circle_props}");
    }
    let ellipse_props = &ellipse["inputSchema"]["properties"];
    for name in ["x", "y", "width", "height"] {
        assert!(ellipse_props[name].is_object(), "{ellipse_props}");
    }
    for retired in ["cx", "cy", "rx", "ry"] {
        assert!(ellipse_props.get(retired).is_none(), "{ellipse_props}");
    }

    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let white = [254, 255, 255];
    let black = [0, 0, 0];

    let dot = process.request(
        4,
        "tools/call",
        json!({"name":"draw_circle","arguments":{"x":0,"y":0,"diameter":1,"color":"H7","fill":true}}),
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
        json!({"name":"draw_circle","arguments":{"x":1,"y":1,"diameter":2,"color":"H7","fill":true}}),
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
        json!({"name":"draw_circle","arguments":{"x":2,"y":2,"diameter":4,"color":"H7","fill":true}}),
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
        json!({"x":8,"y":0,"diameter":4,"color":"H7","fill":true}),
        json!({"x":0,"y":-1,"diameter":4,"color":"H7","fill":true}),
    ] {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_circle","arguments":arguments}),
        );
        assert!(tool_failed(&response), "{arguments} -> {response}");
        id += 1;
    }
    for arguments in [
        json!({"x":0,"y":0,"width":4,"height":3,"color":"H7","fill":true,"rx":1}),
        json!({"cx":0,"cy":0,"rx":2,"ry":1,"color":"H7","fill":true}),
        json!({"x":0,"y":0,"width":0,"height":4,"color":"H7","fill":true}),
    ] {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_ellipse","arguments":arguments}),
        );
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
        json!({"name":"draw_circle","arguments":{"x":6,"y":0,"diameter":5,"color":"H7","fill":true}}),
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
        json!({"name":"draw_ellipse","arguments":{"x":2,"y":2,"width":4,"height":4,"color":"H7","fill":true}}),
    );
    assert_eq!(response_png(&square), disk_png);

    process.request(id + 6, "tools/call", json!({"name":"undo","arguments":{}}));
    let ring = process.request(
        id + 7,
        "tools/call",
        json!({"name":"draw_circle","arguments":{"x":0,"y":0,"diameter":8,"color":"H7","fill":false,"brush":2}}),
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
        json!({"name":"draw_circle","arguments":{"x":0,"y":0,"diameter":8,"color":"H7","fill":false}}),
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
fn stdio_diamond_uses_center_and_half_axes() {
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
    let tools = listed["tools"].as_array().expect("tools");
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert!(names.contains(&"draw_diamond"), "{names:?}");
    let diamond = tools
        .iter()
        .find(|tool| tool["name"] == "draw_diamond")
        .expect("draw_diamond");
    let desc = diamond["description"].as_str().unwrap();
    assert!(desc.contains("中心格"), "{desc}");
    assert!(desc.contains("菱形半轴"), "{desc}");
    assert!(desc.contains("2*rx+1"), "{desc}");
    assert!(desc.contains("2*ry+1"), "{desc}");
    assert!(desc.contains("奇数"), "{desc}");
    assert!(desc.contains("1 格轮廓"), "{desc}");
    assert!(desc.contains("不是左上角"), "{desc}");
    assert!(desc.contains("已废止的椭圆"), "{desc}");
    assert!(desc.contains("必须在图纸内"), "{desc}");
    let props = &diamond["inputSchema"]["properties"];
    for name in ["cx", "cy", "rx", "ry", "color", "fill", "brush"] {
        assert!(props[name].is_object(), "{name} missing from {props}");
    }
    for retired in ["x", "y", "width", "height", "diameter", "radius"] {
        assert!(props.get(retired).is_none(), "{retired} in {props}");
    }
    let ellipse = tools
        .iter()
        .find(|tool| tool["name"] == "draw_ellipse")
        .expect("draw_ellipse");
    let ellipse_props = &ellipse["inputSchema"]["properties"];
    for retired in ["cx", "cy", "rx", "ry"] {
        assert!(
            ellipse_props.get(retired).is_none(),
            "ellipse still has {retired}"
        );
    }

    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let created = process.request(
        4,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"diamond-blank","output":"pixel"}}),
    );
    let blank_png = response_png(&created);

    let drawn = process.request(
        5,
        "tools/call",
        json!({"name":"draw_diamond","arguments":{"cx":3,"cy":3,"rx":2,"ry":2,"color":"H7","fill":true}}),
    );
    let img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgb8();
    let white = [254, 255, 255];
    let black = [0, 0, 0];
    for x in 0..8u32 {
        for y in 0..8u32 {
            let inside = (x as i32 - 3).abs() + (y as i32 - 3).abs() <= 2;
            let expect = if inside { black } else { white };
            assert_eq!(cell(&img, x, y), expect, "{x},{y}");
        }
    }
    assert_eq!(cell(&img, 3, 3), black);
    assert_eq!(cell(&img, 5, 5), white);
    assert_eq!(cell(&img, 1, 1), white);

    process.request(6, "tools/call", json!({"name":"undo","arguments":{}}));
    let bar = process.request(
        7,
        "tools/call",
        json!({"name":"draw_diamond","arguments":{"cx":1,"cy":3,"rx":0,"ry":2,"color":"F5","fill":true}}),
    );
    let bar_img = image::load_from_memory(&response_png(&bar))
        .unwrap()
        .to_rgb8();
    let red = [0xE7, 0x00, 0x2F];
    for y in 1..=5u32 {
        assert_eq!(cell(&bar_img, 1, y), red, "vertical bar y={y}");
    }
    assert_eq!(cell(&bar_img, 0, 3), white);
    assert_eq!(cell(&bar_img, 2, 3), white);

    process.request(8, "tools/call", json!({"name":"undo","arguments":{}}));
    let cleared = process.request(
        9,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"diamond-cleared","output":"pixel"}}),
    );
    assert_eq!(response_png(&cleared), blank_png);

    let batch = process.request(
        10,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"diamond","cx":4,"cy":2,"rx":1,"ry":0,"color":"H7","fill":false},
                {"type":"line","x0":0,"y0":7,"x1":2,"y1":7,"color":"A4"}
            ]}
        }),
    );
    assert!(!tool_failed(&batch), "{batch}");
    let batch_png = response_png(&batch);
    let batch_img = image::load_from_memory(&batch_png).unwrap().to_rgb8();
    // ry = 0 is a horizontal bar of length 2*rx+1 centered on (4, 2).
    for x in 3..=5u32 {
        assert_eq!(cell(&batch_img, x, 2), black, "horizontal bar x={x}");
    }
    assert_eq!(cell(&batch_img, 4, 1), white);
    assert_eq!(cell(&batch_img, 4, 3), white);
    let yellow = [0xFB, 0xED, 0x56];
    assert_eq!(cell(&batch_img, 0, 7), yellow);

    let bad_batch = process.exchange(
        11,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"line","x0":0,"y0":0,"x1":3,"y1":0,"color":"A4"},
                {"type":"diamond","cx":8,"cy":0,"rx":2,"ry":2,"color":"H7","fill":true}
            ]}
        }),
    );
    assert!(tool_failed(&bad_batch), "{bad_batch}");
    let unknown_field = process.exchange(
        12,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"diamond","cx":1,"cy":1,"rx":2,"ry":2,"color":"H7","fill":true,"width":5,"height":5}
            ]}
        }),
    );
    assert!(tool_failed(&unknown_field), "{unknown_field}");
    let direct = process.exchange(
        13,
        "tools/call",
        json!({"name":"draw_diamond","arguments":{"cx":3,"cy":3,"rx":2,"ry":1,"color":"H7","fill":true,"x":0,"diameter":4}}),
    );
    assert!(tool_failed(&direct), "{direct}");

    let still = process.request(
        14,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"diamond-still","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), batch_png);
}

#[test]
fn stdio_motif_places_named_patterns() {
    let output = tempfile::tempdir().unwrap();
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
            "clientInfo": {"name": "motif-test", "version": "1"}
        }),
    );
    let instructions = initialized["instructions"].as_str().unwrap();
    assert!(instructions.contains("draw_motif"), "{instructions}");
    assert!(instructions.contains("十字（3×3、5 格）"), "{instructions}");
    assert!(instructions.contains("face=1 为 1 格"), "{instructions}");
    assert!(instructions.contains("face=6 为 6 格"), "{instructions}");
    assert!(instructions.contains(".#../####/..#."), "{instructions}");
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let listed = process.request(2, "tools/list", json!({}));
    let tools = listed["tools"].as_array().expect("tools");
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert!(names.contains(&"draw_motif"), "{names:?}");
    let motif = tools
        .iter()
        .find(|tool| tool["name"] == "draw_motif")
        .expect("draw_motif");
    let desc = motif["description"].as_str().unwrap();
    for fragment in [
        "十字（3×3、5 格）",
        "叉（3×3、5 格）",
        "品字-缺左上（2×2、3 格）",
        "品字-缺右上（2×2、3 格）",
        "斜线-短（2×2、2 格）",
        "斜线-长（3×3、3 格）",
        "四点（3×3、4 格）",
        "T字-下（3×3、5 格）",
        "T字-上（3×3、5 格）",
        "T字-右（3×3、5 格）",
        "T字-左（3×3、5 格）",
        "拐角-左上（2×2、3 格）",
        "拐角-右上（2×2、3 格）",
        "拐角-左下（2×2、3 格）",
        "拐角-右下（2×2、3 格）",
        "箭头-上（3×4、6 格）",
        "箭头-下（3×4、6 格）",
        "箭头-左（4×3、6 格）",
        "箭头-右（4×3、6 格）",
        "对勾（3×3、4 格）",
        "感叹号（1×5、4 格）",
        "四芒闪光（3×3、4 格）",
        "五角星（5×5、13 格）",
        "闪电（3×5、7 格）",
        "小爱心（5×4、11 格）",
        "水滴（3×4、7 格）",
        "小花（5×5、13 格）",
        "骰子面（3×3，face=1 为 1 格、face=2 为 2 格、face=3 为 3 格、face=4 为 4 格、face=5 为 5 格、face=6 为 6 格）",
        "扑克-红心（5×4、11 格，与小爱心同一点阵）",
        "扑克-方块（5×5、13 格）",
        "扑克-梅花（5×5、12 格）",
        "扑克-黑桃（5×5、13 格）",
        ".#../####/..#.",
        "不改成箭头-右的左右镜像",
    ] {
        assert!(desc.contains(fragment), "missing {fragment} in {desc}");
    }
    let props = &motif["inputSchema"]["properties"];
    for name in ["name", "x", "y", "color", "scale", "face"] {
        assert!(props[name].is_object(), "{name} missing from {props}");
    }
    let required = motif["inputSchema"]["required"].as_array().unwrap();
    for name in ["name", "x", "y", "color"] {
        assert!(required.iter().any(|item| item == name), "{required:?}");
    }
    assert!(
        required
            .iter()
            .all(|item| item != "scale" && item != "face")
    );
    assert_eq!(props["scale"]["type"], "integer", "{}", props["scale"]);
    assert_eq!(props["scale"]["minimum"], 1);
    assert_eq!(props["scale"]["maximum"], 8);
    assert!(props["scale"]["type"].as_array().is_none());
    assert_eq!(props["face"]["type"], "integer", "{}", props["face"]);
    assert_eq!(props["face"]["minimum"], 1);
    assert_eq!(props["face"]["maximum"], 6);
    assert!(props["face"]["type"].as_array().is_none());
    let batch = tools
        .iter()
        .find(|tool| tool["name"] == "draw_batch")
        .expect("draw_batch");
    assert!(
        batch["description"].as_str().unwrap().contains("motif"),
        "{}",
        batch["description"]
    );

    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    assert!(
        created["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("draw_motif")
    );
    let blank = response_png(&created);
    let white = [254, 255, 255];
    let black = [0, 0, 0];

    let drawn = process.request(
        4,
        "tools/call",
        json!({"name":"draw_motif","arguments":{"name":"十字","x":1,"y":1,"color":"H7"}}),
    );
    let img = image::load_from_memory(&response_png(&drawn))
        .unwrap()
        .to_rgb8();
    let cross = [(2, 1), (1, 2), (2, 2), (3, 2), (2, 3)];
    for x in 0..8u32 {
        for y in 0..8u32 {
            let expect = if cross.contains(&(x, y)) {
                black
            } else {
                white
            };
            assert_eq!(cell(&img, x, y), expect, "{x},{y}");
        }
    }

    process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    let cleared = process.request(
        6,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"motif-blank","output":"pixel"}}),
    );
    assert_eq!(response_png(&cleared), blank);

    let batch_call = process.request(
        7,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"motif","name":"骰子面","x":0,"y":0,"color":"F5","face":5},
                {"type":"line","x0":0,"y0":7,"x1":2,"y1":7,"color":"A4"}
            ]}
        }),
    );
    let batch_png = response_png(&batch_call);
    let batch_img = image::load_from_memory(&batch_png).unwrap().to_rgb8();
    let red = [0xE7, 0x00, 0x2F];
    let yellow = [0xFB, 0xED, 0x56];
    for (x, y) in [(0, 0), (2, 0), (1, 1), (0, 2), (2, 2)] {
        assert_eq!(cell(&batch_img, x, y), red, "die {x},{y}");
    }
    assert_eq!(cell(&batch_img, 1, 0), white, "die gap");
    assert_eq!(cell(&batch_img, 0, 7), yellow);

    let cases = [
        (
            8u64,
            json!({"ops":[
                {"type":"pixels","pixels":"0 0 H7"},
                {"type":"motif","name":"没有","x":0,"y":0,"color":"H7"}
            ]}),
        ),
        (
            9,
            json!({"ops":[{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7"}]}),
        ),
        (
            10,
            json!({"ops":[{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":0}]}),
        ),
        (
            11,
            json!({"ops":[{"type":"motif","name":"骰子面","x":0,"y":0,"color":"H7","face":7}]}),
        ),
        (
            12,
            json!({"ops":[{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","face":1}]}),
        ),
        (
            13,
            json!({"ops":[{"type":"motif","name":"十字","x":0,"y":0,"color":"彩虹"}]}),
        ),
        (
            14,
            json!({"ops":[{"type":"motif","name":"十字","x":8,"y":0,"color":"H7"}]}),
        ),
        (
            15,
            json!({"ops":[{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale":9}]}),
        ),
        (
            16,
            json!({"ops":[{"type":"motif","name":"十字","x":0,"y":0,"color":"H7","brush":1}]}),
        ),
    ];
    for (id, arguments) in cases {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_batch","arguments": arguments}),
        );
        assert!(tool_failed(&response), "{response}");
    }
    let direct = process.exchange(
        17,
        "tools/call",
        json!({"name":"draw_motif","arguments":{"name":"十字","x":0,"y":0,"color":"H7","fill":true}}),
    );
    assert!(tool_failed(&direct), "{direct}");
    let still = process.request(
        18,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"motif-still","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), batch_png);

    process.request(19, "tools/call", json!({"name":"undo","arguments":{}}));
    let restored = process.request(
        20,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"motif-restored","output":"pixel"}}),
    );
    assert_eq!(response_png(&restored), blank);

    let clipped = process.request(
        21,
        "tools/call",
        json!({"name":"draw_motif","arguments":{"name":"感叹号","x":7,"y":5,"color":"H7","scale":2}}),
    );
    let clipped_img = image::load_from_memory(&response_png(&clipped))
        .unwrap()
        .to_rgb8();
    for (x, y) in [(7, 5), (7, 6), (7, 7)] {
        assert_eq!(cell(&clipped_img, x, y), black, "clipped {x},{y}");
    }
    assert_eq!(cell(&clipped_img, 6, 5), white);
    assert_eq!(cell(&clipped_img, 7, 4), white);

    process.request(
        22,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"24","background":"empty"}}),
    );
    let beads = process.request(
        23,
        "tools/call",
        json!({"name":"draw_motif","arguments":{"name":"斜线-短","x":0,"y":0,"color":"H2"}}),
    );
    let bead_png = tool_png(&beads);
    let bead_img = image::load_from_memory(&bead_png).unwrap().to_rgba8();
    assert_eq!((bead_img.width(), bead_img.height()), (32, 32));
    assert_eq!(bead_img.get_pixel(0, 0).0, [254, 255, 255, 255]);
    assert_eq!(bead_img.get_pixel(8, 8).0, [254, 255, 255, 255]);
    assert_eq!(bead_img.get_pixel(8, 0).0[3], 0);
    assert_eq!(bead_img.get_pixel(0, 8).0[3], 0);

    process.request(
        24,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":4,"height":4,"palette":"24"}}),
    );
    let spaces = process.request(
        25,
        "tools/call",
        json!({"name":"draw_motif","arguments":{"name":"斜线-短","x":0,"y":0,"color":"-"}}),
    );
    let space_png = tool_png(&spaces);
    let space_img = image::load_from_memory(&space_png).unwrap().to_rgba8();
    assert_eq!((space_img.width(), space_img.height()), (32, 32));
    assert_eq!(space_img.get_pixel(0, 0).0[3], 0);
    assert_eq!(space_img.get_pixel(8, 8).0[3], 0);
    assert_eq!(space_img.get_pixel(8, 0).0, [254, 255, 255, 255]);
    assert_eq!(space_img.get_pixel(0, 8).0, [254, 255, 255, 255]);
}

#[test]
fn stdio_motif_null_fields_reject_without_touching_history() {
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
            "clientInfo": {"name": "motif-null-test", "version": "1"}
        }),
    );
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let created = process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 H7"}}),
    );
    let painted = response_png(&drawn);

    let mut id = 4u64;
    let direct_bad = [
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":null}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":0}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":9}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":-1}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":1.5}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":"2"}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","scale":true}),
        json!({"name":"十字","x":0,"y":0,"color":"H7","face":null}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":null}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":0}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":7}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":-1}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":1.5}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":"6"}),
        json!({"name":"骰子面","x":0,"y":0,"color":"H7","face":false}),
    ];
    for arguments in direct_bad {
        let response = process.exchange(
            id,
            "tools/call",
            json!({"name":"draw_motif","arguments": arguments}),
        );
        id += 1;
        assert!(tool_failed(&response), "{arguments} -> {response}");
    }
    let batch_bad = [
        json!(null),
        json!(0),
        json!(9),
        json!(-1),
        json!(1.5),
        json!("8"),
        json!(false),
    ];
    for scale in batch_bad {
        let response = process.exchange(
            id,
            "tools/call",
            json!({
                "name": "draw_batch",
                "arguments": {"ops": [
                    {"type":"pixels","pixels":"1 0 F5"},
                    {"type":"motif","name":"十字","x":0,"y":0,"color":"H7","scale": scale}
                ]}
            }),
        );
        id += 1;
        assert!(tool_failed(&response), "scale {scale} -> {response}");
    }
    for face in [
        json!(null),
        json!(0),
        json!(9),
        json!(-1),
        json!(2.5),
        json!("1"),
        json!(true),
    ] {
        let response = process.exchange(
            id,
            "tools/call",
            json!({
                "name": "draw_batch",
                "arguments": {"ops": [
                    {"type":"pixels","pixels":"2 0 A4"},
                    {"type":"motif","name":"十字","x":1,"y":1,"color":"H7","face": face}
                ]}
            }),
        );
        id += 1;
        assert!(tool_failed(&response), "face {face} -> {response}");
    }

    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"motif-null-still","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(response_png(&still), painted);
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    id += 1;
    assert_eq!(response_png(&undone), blank);
    let empty = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");

    let scaled = process.request(
        id + 1,
        "tools/call",
        json!({"name":"draw_motif","arguments":{"name":"斜线-短","x":0,"y":0,"color":"H7","scale":8}}),
    );
    let img = image::load_from_memory(&response_png(&scaled))
        .unwrap()
        .to_rgb8();
    let black = [0, 0, 0];
    for x in 0..8u32 {
        for y in 0..8u32 {
            assert_eq!(cell(&img, x, y), black, "scale 8 {x},{y}");
        }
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
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);

    // One bead per step fills the 64-step undo history.
    for i in 0..64u32 {
        id += 1;
        let x = i % 8;
        let y = i / 8;
        let color = if i % 2 == 0 { "正红" } else { "纯黑" };
        let response = process.request(
            id,
            "tools/call",
            json!({"name":"draw_pixels","arguments":{"pixels":format!("{x} {y} {color}")}}),
        );
        assert_ne!(response["isError"], true, "{response}");
    }

    // The first op paints every cell and changes the remembered background;
    // the second is invalid, so the whole batch must roll back.
    id += 1;
    let failed = process.request(
        id,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[
            {"type":"fill_background","color":"明黄"},
            {"type":"line","x0":0,"y0":0,"x1":7,"y1":7,"color":"彩虹"}
        ]}}),
    );
    assert_eq!(failed["isError"], true, "{failed}");
    let text = failed["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("批量第 2 步失败，整批已拒绝"), "{text}");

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

    // All 64 earlier steps are still there: undoing them lands on the blank
    // canvas the history started from, and no step is left.
    id += 1;
    let undone = process.request(
        id,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":64}}),
    );
    assert_eq!(response_png(&undone), blank);
    id += 1;
    let none = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&none), "{none}");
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
        json!({"name":"save_image","arguments":{"filename":"blank-chart","output":"pattern"}}),
    );
    let blank_chart = image::load_from_memory(&tool_png(&blank_chart)).unwrap();

    id += 1;
    let drawn = process.request(
        id,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 H2 1 0 H2 2 0 F5"}}),
    );
    let preview = tool_png(&drawn);

    id += 1;
    let pixel = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"frame-pixel","output":"pixel"}}),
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
        json!({"name":"save_image","arguments":{"filename":"frame-pattern","output":"pattern"}}),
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
        json!({"name":"save_image","arguments":{"filename":"frame-both","output":"both"}}),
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

#[test]
fn stdio_draw_pixels_names_thick_brush_footprint_overflow() {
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
        json!({"name":"create_canvas","arguments":{"width":10,"height":10,"palette":"24"}}),
    );

    // The landing point (8, 0) is inside the 10×10 canvas and aligned to the
    // 4×4 grid, but the 4×4 footprint runs to x=12. The tool error must name
    // the brush and the footprint, not just report the landing point as
    // out of bounds.
    let failed = process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"8 0 正红","brush":4}}),
    );
    assert_eq!(failed["isError"], true, "{failed}");
    let text = failed["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("4×4"), "{text}");
    assert!(text.contains("(8..12, 0..4)"), "{text}");
    assert!(text.contains("0..10 x 0..10"), "{text}");

    // Brush 1 still gets the short coordinate-only wording.
    let thin = process.request(
        4,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"10 0 正红","brush":1}}),
    );
    assert_eq!(thin["isError"], true, "{thin}");
    let text = thin["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("坐标越界"), "{text}");
    assert!(!text.contains('×'), "{text}");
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
    // they do not cover stay on the H2 background bead (49 codes total).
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
        json!({"name":"save_image","arguments":{"filename":"big-pattern","output":"pattern"}}),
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
        json!({"name":"save_image","arguments":{"filename":"big-both","output":"both"}}),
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

/// #41, locking #39's result over the wire: every field of every `draw_batch`
/// op still carries a Chinese `description`, and it is still the very text the
/// matching single-tool parameter publishes.
#[test]
fn stdio_tools_list_describes_every_batch_op_field_in_chinese() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));
    let input = &tool(&listed, "draw_batch")["inputSchema"];
    let variants = batch_ops(input);
    assert_eq!(variants.len(), 15, "{input}");

    // The wire names of the op discriminators stay frozen.
    let single_tools = [
        ("line", "draw_line"),
        ("rect", "draw_rect"),
        ("triangle", "draw_triangle"),
        ("circle", "draw_circle"),
        ("ellipse", "draw_ellipse"),
        ("diamond", "draw_diamond"),
        ("curve", "draw_curve"),
        ("flood_fill", "flood_fill"),
        ("fill_background", "fill_background"),
        ("replace_color", "replace_color"),
        ("flip_region", "flip_region"),
        ("move_region", "move_region"),
        ("copy_region", "copy_region"),
        ("pixels", "draw_pixels"),
        ("motif", "draw_motif"),
    ];
    let mut seen = Vec::new();
    for op in &variants {
        let tag = op["properties"]["type"]["const"]
            .as_str()
            .expect("type const");
        seen.push(tag);
        let tool_name = single_tools
            .iter()
            .find(|(name, _)| *name == tag)
            .unwrap_or_else(|| panic!("unexpected op {tag}"))
            .1;
        let description = op["description"].as_str().unwrap_or_default();
        assert!(
            has_chinese(description),
            "{tag} op description lost: {description}"
        );
        let single = &tool(&listed, tool_name)["inputSchema"];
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
            assert!(
                single["properties"].get(name).is_some(),
                "{tag}.{name} has no {tool_name} counterpart: {}",
                single["properties"]
            );
            let expected = &resolve(single, &single["properties"][name])["description"];
            assert_eq!(
                &property["description"], expected,
                "{tag}.{name} drifted from {tool_name}"
            );
        }
        assert!(fields > 0, "{tag} declared no payload fields");
    }
    seen.sort_unstable();
    let mut expected: Vec<&str> = single_tools.iter().map(|(name, _)| *name).collect();
    expected.sort_unstable();
    assert_eq!(seen, expected);
}

/// #41: the JSON Schemas on the wire carry machine-readable bounds — the
/// `palette` enum, the 1..=128 canvas sides, the >= 1 diameter and ellipse
/// sides (without the wrong 128 bound), the `brush` enum, `points` / `ops`
/// length bounds and `steps >= 1` — on the single tools and inside the
/// `draw_batch` op payloads alike, `additionalProperties: false` survives, and
/// the constraints stay declarations only: the runtime still accepts exactly
/// the inputs `PaletteMode::parse` has always accepted.
#[test]
fn stdio_tools_list_declares_machine_readable_schema_constraints() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    for name in ["create_canvas", "list_colors"] {
        let input = &tool(&listed, name)["inputSchema"];
        let palette = resolve(input, &input["properties"]["palette"]);
        assert_eq!(
            palette["enum"],
            json!(["24", "144", "221"]),
            "{name}: {palette}"
        );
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

    let create = &tool(&listed, "create_canvas")["inputSchema"];
    for name in ["width", "height"] {
        let side = &create["properties"][name];
        assert_eq!(side["minimum"], 1, "{name}: {side}");
        assert_eq!(side["maximum"], 128, "{name}: {side}");
    }

    let circle = &tool(&listed, "draw_circle")["inputSchema"];
    let diameter = &circle["properties"]["diameter"];
    assert_eq!(diameter["minimum"], 1, "{diameter}");
    // Values above 512 clamp at runtime instead of being rejected, so neither
    // the diameter nor the ellipse sides declare a maximum (never 128).
    assert!(diameter.get("maximum").is_none(), "{diameter}");
    let ellipse = &tool(&listed, "draw_ellipse")["inputSchema"];
    for name in ["width", "height"] {
        let side = &ellipse["properties"][name];
        assert_eq!(side["minimum"], 1, "{name}: {side}");
        assert!(side.get("maximum").is_none(), "{name}: {side}");
    }

    for name in [
        "draw_pixels",
        "draw_line",
        "draw_rect",
        "draw_triangle",
        "draw_circle",
        "draw_ellipse",
        "draw_diamond",
        "draw_curve",
    ] {
        let input = &tool(&listed, name)["inputSchema"];
        let brush = resolve(input, &input["properties"]["brush"]);
        assert_eq!(brush["enum"], json!([1, 2, 4, 8]), "{name}: {brush}");
    }

    let points = &tool(&listed, "draw_curve")["inputSchema"]["properties"]["points"];
    assert_eq!(points["minItems"], 2, "{points}");
    assert_eq!(points["maxItems"], 1024, "{points}");

    let batch = &tool(&listed, "draw_batch")["inputSchema"];
    let ops = &batch["properties"]["ops"];
    assert_eq!(ops["minItems"], 1, "{ops}");
    assert_eq!(ops["maxItems"], 256, "{ops}");

    let steps = &tool(&listed, "undo")["inputSchema"]["properties"]["steps"];
    assert_eq!(steps["minimum"], 1, "{steps}");
    // #47: `redo` publishes the same `steps >= 1` bound and strict fields.
    let redo = &tool(&listed, "redo")["inputSchema"];
    let steps = &redo["properties"]["steps"];
    assert_eq!(steps["minimum"], 1, "{steps}");
    assert_eq!(redo["additionalProperties"], false, "{redo}");

    // #48: `replace_color` publishes required `from` / `to` color strings, the
    // four optional region coordinates and strict fields, and its batch
    // payload carries the same shape.
    let replace = &tool(&listed, "replace_color")["inputSchema"];
    for name in ["from", "to"] {
        let field = resolve(replace, &replace["properties"][name]);
        assert_eq!(field["type"], "string", "{name}: {field}");
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
        assert!(
            replace["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == name),
            "{name} must be required: {replace}"
        );
    }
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
    assert_eq!(
        op_variant(&batch_ops(batch), "replace_color")["additionalProperties"],
        false
    );

    // #49: `flip_region` publishes the four required region coordinates and
    // the `axis` enum with Chinese field descriptions, strict fields, and its
    // batch payload carries the same shape and enum.
    let flip = &tool(&listed, "flip_region")["inputSchema"];
    for name in ["x0", "y0", "x1", "y1", "axis"] {
        let field = resolve(flip, &flip["properties"][name]);
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
        assert!(
            flip["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == name),
            "{name} must be required: {flip}"
        );
    }
    let axis = resolve(flip, &flip["properties"]["axis"]);
    assert_eq!(axis["type"], "string", "{axis}");
    assert_eq!(axis["enum"], json!(["horizontal", "vertical"]), "{axis}");
    assert_eq!(flip["additionalProperties"], false, "{flip}");
    let flip_op = op_variant(&batch_ops(batch), "flip_region");
    assert_eq!(flip_op["additionalProperties"], false, "{flip_op}");
    assert_eq!(
        flip_op["properties"]["axis"]["enum"],
        json!(["horizontal", "vertical"]),
        "{flip_op}"
    );

    // #50: `inspect_canvas` publishes the four optional region coordinates as
    // 0..=127 integers and `grid_preview` as a boolean defaulting to `false`,
    // all with Chinese field descriptions and strict fields.
    let inspect = &tool(&listed, "inspect_canvas")["inputSchema"];
    for name in ["x0", "y0", "x1", "y1"] {
        let field = resolve(inspect, &inspect["properties"][name]);
        assert_eq!(field["type"], "integer", "{name}: {field}");
        assert_eq!(field["minimum"], 0, "{name}: {field}");
        assert_eq!(field["maximum"], 127, "{name}: {field}");
        assert!(
            has_chinese(field["description"].as_str().unwrap_or_default()),
            "{name}: {field}"
        );
        assert!(
            inspect["required"]
                .as_array()
                .is_none_or(|items| items.iter().all(|item| item != name)),
            "{name} must stay optional: {inspect}"
        );
    }
    let grid_preview = resolve(inspect, &inspect["properties"]["grid_preview"]);
    assert_eq!(grid_preview["type"], "boolean", "{grid_preview}");
    assert_eq!(grid_preview["default"], false, "{grid_preview}");
    assert!(
        has_chinese(grid_preview["description"].as_str().unwrap_or_default()),
        "{grid_preview}"
    );
    assert_eq!(inspect["additionalProperties"], false, "{inspect}");

    // `DrawOp` reuses the single-tool request structs, so the batch payloads
    // publish the same bounds and `draw_motif` keeps its untouched ranges.
    let variants = batch_ops(batch);
    assert_eq!(variants.len(), 15, "{batch}");
    let circle_op = op_variant(&variants, "circle");
    assert_eq!(circle_op["properties"]["diameter"]["minimum"], 1);
    for name in ["width", "height"] {
        assert_eq!(
            op_variant(&variants, "ellipse")["properties"][name]["minimum"],
            1
        );
    }
    for tag in [
        "pixels", "line", "rect", "triangle", "circle", "ellipse", "diamond", "curve",
    ] {
        let brush = &op_variant(&variants, tag)["properties"]["brush"];
        assert_eq!(brush["enum"], json!([1, 2, 4, 8]), "{tag}: {brush}");
    }
    let curve_op = &op_variant(&variants, "curve")["properties"]["points"];
    assert_eq!(curve_op["minItems"], 2, "{curve_op}");
    assert_eq!(curve_op["maxItems"], 1024, "{curve_op}");
    let motif_op = op_variant(&variants, "motif");
    for (name, max) in [("scale", 8), ("face", 6)] {
        let field = &motif_op["properties"][name];
        assert_eq!(field["minimum"], 1, "{name}: {field}");
        assert_eq!(field["maximum"], max, "{name}: {field}");
    }

    // `deny_unknown_fields` stays `additionalProperties: false` everywhere.
    assert_eq!(create["additionalProperties"], false, "{create}");
    assert_eq!(circle["additionalProperties"], false, "{circle}");
    assert_eq!(circle_op["additionalProperties"], false, "{circle_op}");

    // The bounds express the contract, they are not a new runtime gate: the
    // trimmed and blank `palette` values `PaletteMode::parse` has always taken
    // still work, and an unknown mode still fails with the same message.
    let padded = process.request(
        3,
        "tools/call",
        json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": "  24  "}}),
    );
    assert_ne!(padded["isError"], true, "{padded}");
    assert!(
        padded["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("已锁定 24 色模式")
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
            .contains("已锁定 221 色模式")
    );
    let unknown = process.exchange(
        5,
        "tools/call",
        json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": "25"}}),
    );
    assert!(tool_failed(&unknown), "{unknown}");
    let text = failure_text(&unknown);
    assert!(text.contains("色表参数无效"), "{text}");
}

/// #41: all 21 request structs (22 tools on the wire — `move_region` and
/// `copy_region` share one request struct but are separate tools) carry
/// standard MCP Tool Annotations: `list_colors` and `inspect_canvas` are the
/// read-only tools, `create_canvas` / `fill_background` / `undo` / `redo` are
/// destructive, every drawing and transplant tool is non-idempotent, and only
/// `save_image` reaches outside the canvas.
#[test]
fn stdio_every_tool_declares_standard_mcp_annotations() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));

    // name, title, readOnlyHint, destructiveHint, idempotentHint, openWorldHint
    let expected: [(&str, &str, bool, bool, bool, bool); 22] = [
        ("create_canvas", "新建像素图纸", false, true, false, false),
        ("list_colors", "查询色表", true, false, true, false),
        ("inspect_canvas", "只读画布检查", true, false, true, false),
        ("draw_pixels", "像素落点绘制", false, false, false, false),
        ("draw_line", "绘制直线", false, false, false, false),
        ("draw_rect", "绘制矩形", false, false, false, false),
        ("draw_triangle", "绘制三角形", false, false, false, false),
        ("draw_circle", "绘制像素圆", false, false, false, false),
        ("draw_ellipse", "绘制椭圆", false, false, false, false),
        ("draw_diamond", "绘制像素菱形", false, false, false, false),
        ("draw_motif", "盖预置小图形", false, false, false, false),
        ("draw_curve", "绘制曲线", false, false, false, false),
        ("flood_fill", "油漆桶填充", false, false, false, false),
        ("fill_background", "覆盖背景色", false, true, false, false),
        ("replace_color", "无状态换色", false, false, false, false),
        ("flip_region", "无状态区域镜像", false, false, false, false),
        ("move_region", "移动矩形区域", false, false, false, false),
        ("copy_region", "复制矩形区域", false, false, false, false),
        ("draw_batch", "批量有序绘制", false, false, false, false),
        ("undo", "撤回绘制步骤", false, true, false, false),
        ("redo", "重做绘制步骤", false, true, false, false),
        ("save_image", "导出 PNG 图像", false, false, false, true),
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
    assert_eq!(
        read_only,
        ["inspect_canvas", "list_colors"],
        "{read_only:?}"
    );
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
    assert_eq!(
        destructive,
        ["create_canvas", "fill_background", "redo", "undo"],
        "{destructive:?}"
    );
    let mut idempotent: Vec<_> = tools
        .iter()
        .filter(|tool| tool["annotations"]["idempotentHint"] == true)
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    idempotent.sort_unstable();
    assert_eq!(
        idempotent,
        ["inspect_canvas", "list_colors"],
        "{idempotent:?}"
    );
}

/// A typo'd or retired parameter must fail the whole single-tool call with an
/// explicit unknown-field error — never be silently ignored — and the canvas
/// and the undo history must stay exactly as they were.
#[test]
fn stdio_single_tools_reject_unknown_fields_without_touching_the_canvas() {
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
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 纯黑"}}),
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
            "inspect_canvas",
            json!({"grid_preview":true,"grid":true}),
            "grid",
        ),
        (
            "draw_pixels",
            json!({"pixels":"1 0 正红","width":2}),
            "width",
        ),
        (
            "draw_line",
            json!({"x0":0,"y0":0,"x1":3,"y1":0,"color":"正红","width":2}),
            "width",
        ),
        (
            "draw_rect",
            json!({"x0":0,"y0":0,"x1":3,"y1":3,"color":"正红","fill":true,"bg_color":"正红"}),
            "bg_color",
        ),
        (
            "draw_triangle",
            json!({"x0":0,"y0":0,"x1":3,"y1":0,"x2":0,"y2":3,"color":"正红","fill":false,"width":2}),
            "width",
        ),
        (
            "draw_circle",
            json!({"x":0,"y":0,"diameter":4,"color":"正红","fill":true,"radius":2}),
            "radius",
        ),
        (
            "draw_ellipse",
            json!({"x":0,"y":0,"width":4,"height":4,"color":"正红","fill":true,"rx":2}),
            "rx",
        ),
        (
            "draw_diamond",
            json!({"cx":2,"cy":2,"rx":1,"ry":1,"color":"正红","fill":true,"radius":1}),
            "radius",
        ),
        (
            "draw_motif",
            json!({"name":"十字","x":0,"y":0,"color":"正红","brush":1}),
            "brush",
        ),
        (
            "draw_curve",
            json!({"points":[[0,0],[4,4]],"color":"正红","width":2}),
            "width",
        ),
        ("undo", json!({"count":1}), "count"),
        ("redo", json!({"count":1}), "count"),
        (
            "flood_fill",
            json!({"x":0,"y":0,"color":"正红","tolerance":2}),
            "tolerance",
        ),
        (
            "fill_background",
            json!({"color":"正红","bg_color":"正红"}),
            "bg_color",
        ),
        (
            "replace_color",
            json!({"from":"正红","to":"纯黑","tolerance":2}),
            "tolerance",
        ),
        (
            "flip_region",
            json!({"x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","direction":"left"}),
            "direction",
        ),
        (
            "move_region",
            json!({"x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}),
            "offset_x",
        ),
        (
            "copy_region",
            json!({"x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}),
            "offset_x",
        ),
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
    // step from draw_pixels: the rejects recorded nothing.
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
/// the diamond half-axes `rx`/`ry` stay legal, and a rejected batch touches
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
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 纯黑"}}),
    );
    let painted = response_png(&drawn);

    let circle = r#"{"type":"circle","x":0,"y":0,"diameter":4,"color":"正红","fill":true"#;
    let ellipse =
        r#"{"type":"ellipse","x":0,"y":0,"width":4,"height":4,"color":"正红","fill":true"#;
    let bad: [(&str, &str); 25] = [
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
            r#"{"type":"diamond","cx":2,"cy":2,"rx":1,"ry":1,"color":"正红","fill":true,"radius":1}"#,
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
            r#"{"type":"fill_background","color":"正红","bg_color":"正红"}"#,
            "bg_color",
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
            r#"{"type":"flip_region","x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","brush":1}"#,
            "brush",
        ),
        (
            r#"{"type":"flip_region","x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","direction":"left"}"#,
            "direction",
        ),
        (
            r#"{"type":"move_region","x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}"#,
            "offset_x",
        ),
        (
            r#"{"type":"copy_region","x0":0,"y0":0,"x1":1,"y1":1,"dx":1,"dy":0,"offset_x":1}"#,
            "offset_x",
        ),
        (
            r#"{"type":"pixels","pixels":"1 0 正红","width":2}"#,
            "width",
        ),
        (
            r#"{"type":"motif","name":"十字","x":0,"y":0,"color":"正红","brush":1}"#,
            "brush",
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

    // The diamond half-axes rx/ry remain the legal parameters: one batch step.
    let diamond = process.request(
        id,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"diamond","cx":4,"cy":4,"rx":1,"ry":0,"color":"A4","fill":true}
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
        json!({"name": "create_canvas", "arguments": {"width": 4, "height": 4, "palette": "24"}}),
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
    assert!(text.contains("当前图纸已锁定以下色表。"), "{text}");
    assert!(text.contains("中国红 F5 #E7002F"), "{text}");
    assert_eq!(color_codes(text), ["F5", "F2", "F11"], "{text}");
    let _ = id;
}

/// #40: `draw_curve` accepts at most 1024 path points, in the single tool and
/// in the `draw_batch` `curve` op alike. An over-long path is a tool error that
/// names the cap, the new limits are visible in the tool descriptions, and the
/// rejected calls change neither the canvas nor the undo history.
#[test]
fn stdio_curve_point_cap_rejects_single_and_batch_paths() {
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
    assert!(description("draw_curve").contains("1024"));
    let batch_description = description("draw_batch");
    assert!(
        batch_description.contains("2 MiB（2097152 字节）"),
        "{batch_description}"
    );
    assert!(batch_description.contains("65536"), "{batch_description}");
    assert!(batch_description.contains("1024"), "{batch_description}");
    assert!(description("undo").contains("大于等于 1"));

    let created = process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        4,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 纯黑"}}),
    );
    let painted = response_png(&drawn);

    let points: Vec<Value> = (0..1025).map(|i| json!([i % 8, i / 8 % 8])).collect();
    assert_eq!(points.len(), 1025);
    let single = process.exchange(
        5,
        "tools/call",
        json!({"name":"draw_curve","arguments":{"points":points.clone(),"color":"正红"}}),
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
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let drawn = process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 纯黑"}}),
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
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let blank = response_png(&created);
    let first = response_png(&process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 纯黑"}}),
    ));
    let second = response_png(&process.request(
        4,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"3 3 正红"}}),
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

/// #47: `undo` → `redo` over the wire closes the loop — every replayed frame is
/// the byte-identical preview (cells and the background-derived source fill
/// included), the text reports both remaining counts, `steps: 0` and an empty
/// redo stack are tool errors, zero-change calls and a rejected batch keep the
/// redo history, and a new effective draw drops it.
#[test]
fn stdio_undo_redo_round_trip_restores_the_painted_frame() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let blank = response_png(&process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    ));
    let filled = response_png(&process.request(
        3,
        "tools/call",
        json!({"name":"fill_background","arguments":{"color":"正红"}}),
    ));
    let drawn = response_png(&process.request(
        4,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 纯黑"}}),
    ));
    // Moving the black bead off (0,0) fills the source with the remembered
    // background bead, so this preview also locks the restored background.
    let moved = response_png(&process.request(
        5,
        "tools/call",
        json!({"name":"move_region","arguments":{"x0":0,"y0":0,"x1":0,"y1":0,"tx":2,"ty":2}}),
    ));
    assert_ne!(moved, drawn);
    let moved_img = image::load_from_memory(&moved).unwrap().to_rgb8();
    assert_eq!(cell(&moved_img, 0, 0), [0xFC, 0x3D, 0x46]);
    assert_eq!(cell(&moved_img, 2, 2), [0, 0, 0]);

    let undone = process.request(
        6,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":3}}),
    );
    assert_eq!(response_png(&undone), blank);

    // The default replays exactly one step in chronological order.
    let one = process.request(7, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&one), filled);
    let text = one["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("已重做 1 步"), "{text}");
    assert!(text.contains("剩余可重做 2 步"), "{text}");
    assert!(text.contains("剩余可撤回 1 步"), "{text}");

    // Over-asking replays every remaining step and reports zero redo left.
    let rest = process.request(
        8,
        "tools/call",
        json!({"name":"redo","arguments":{"steps":5}}),
    );
    assert_eq!(response_png(&rest), moved);
    let text = rest["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("已重做 2 步"), "{text}");
    assert!(text.contains("剩余可重做 0 步"), "{text}");
    assert!(text.contains("剩余可撤回 3 步"), "{text}");

    let empty = process.exchange(9, "tools/call", json!({"name":"redo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
    assert!(failure_text(&empty).contains("没有可重做"));
    let zero = process.exchange(
        10,
        "tools/call",
        json!({"name":"redo","arguments":{"steps":0}}),
    );
    assert!(tool_failed(&zero), "{zero}");
    assert!(failure_text(&zero).contains("大于等于 1"));

    // A zero-change call records no step and keeps the redo step replayable.
    process.request(11, "tools/call", json!({"name":"undo","arguments":{}}));
    let noop = process.request(
        12,
        "tools/call",
        json!({"name":"flood_fill","arguments":{"x":5,"y":5,"color":"正红"}}),
    );
    assert_ne!(noop["isError"], true, "{noop}");
    let replay = process.request(13, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&replay), moved);

    // A rejected batch rolls back through abort_batch and keeps it too ...
    process.request(14, "tools/call", json!({"name":"undo","arguments":{}}));
    let bad = process.exchange(
        15,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[{"type":"line","x0":0,"y0":0,"x1":1,"y1":0,"color":"彩虹"}]}}),
    );
    assert!(tool_failed(&bad), "{bad}");
    let replay = process.request(16, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&replay), moved);

    // The replayed frames carry the remembered background color: moving the
    // black bead again refills its source with the F2 background bead.
    let shifted = process.request(
        17,
        "tools/call",
        json!({"name":"move_region","arguments":{"x0":2,"y0":2,"x1":2,"y1":2,"tx":4,"ty":4}}),
    );
    let shifted_img = image::load_from_memory(&response_png(&shifted))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&shifted_img, 2, 2), [0xFC, 0x3D, 0x46]);
    assert_eq!(cell(&shifted_img, 4, 4), [0, 0, 0]);

    // ... while a batch that writes commits one step and drops the history.
    process.request(18, "tools/call", json!({"name":"undo","arguments":{}}));
    let batch = process.request(
        19,
        "tools/call",
        json!({"name":"draw_batch","arguments":{"ops":[{"type":"pixels","pixels":"7 7 纯黑"}]}}),
    );
    assert_ne!(batch["isError"], true, "{batch}");
    let empty = process.exchange(20, "tools/call", json!({"name":"redo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}

/// #48: `replace_color` over the wire rewrites whole-canvas and region scopes —
/// Chinese names, MARD codes and `-` on both sides, reversed region endpoints
/// normalized in the answer text — keeps the remembered background color (even
/// when `from` is exactly that bead, proven by the source refill of a later
/// `move_region`), and rejects an unknown color, a partial region and an
/// out-of-canvas endpoint as whole-call errors that leave the canvas and the
/// undo history untouched.
#[test]
fn stdio_replace_color_rewrites_whole_canvas_regions_and_empty_cells() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let drawn = process.request(
        3,
        "tools/call",
        json!({
            "name": "draw_pixels",
            "arguments": {"pixels": "0 0 正红 1 0 正红 3 0 纯黑 0 2 F5 0 3 -"}
        }),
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
        json!({"name":"replace_color","arguments":{"from":"正红","to":"明黄"}}),
    );
    assert_ne!(replaced["isError"], true, "{replaced}");
    let text = replaced["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("整张图纸"), "{text}");
    assert!(text.contains("「正红」替换为「明黄」"), "{text}");
    assert!(text.contains("改写 2 个格"), "{text}");
    assert!(text.contains("当前背景色不变，仍为 雪白（H2）"), "{text}");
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
        json!({
            "name": "replace_color",
            "arguments": {"from": "雪白", "to": "湖蓝", "x0": 7, "y0": 7, "x1": 5, "y1": 5}
        }),
    );
    let text = filled["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("区域 (5,5)-(7,7) 内"), "{text}");
    assert!(text.contains("改写 9 个格"), "{text}");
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
        json!({"name":"replace_color","arguments":{"from":"明黄","to":"-"}}),
    );
    let text = cleared["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("改写 2 个格"), "{text}");
    let cleared_png = response_png(&cleared);
    let cleared_img = image::load_from_memory(&cleared_png).unwrap();
    assert_eq!(cleared_img.to_rgba8().get_pixel(0, 0).0[3], 0);
    assert_eq!(cleared_img.to_rgba8().get_pixel(8, 0).0[3], 0);
    assert_eq!(cell(&cleared_img.to_rgb8(), 3, 0), [0, 0, 0]);

    // `-` as `from` matches only empty cells (the two just cleared plus the one
    // from draw_pixels stay out of the region here).
    let refilled = process.request(
        7,
        "tools/call",
        json!({
            "name": "replace_color",
            "arguments": {"from": "-", "to": "纯黑", "x0": 0, "y0": 0, "x1": 1, "y1": 0}
        }),
    );
    let text = refilled["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("改写 2 个格"), "{text}");
    let refilled_img = image::load_from_memory(&response_png(&refilled)).unwrap();
    assert_eq!(cell(&refilled_img.to_rgb8(), 0, 0), [0, 0, 0]);
    assert_eq!(cell(&refilled_img.to_rgb8(), 1, 0), [0, 0, 0]);

    // A region-limited replace touches only its rectangle.
    let region = process.request(
        8,
        "tools/call",
        json!({
            "name": "replace_color",
            "arguments": {"from": "C4", "to": "H7", "x0": 5, "y0": 5, "x1": 6, "y1": 6}
        }),
    );
    let text = region["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("改写 4 个格"), "{text}");
    let region_png = response_png(&region);
    let region_img = image::load_from_memory(&region_png).unwrap().to_rgb8();
    assert_eq!(cell(&region_img, 5, 5), [0, 0, 0]);
    assert_eq!(cell(&region_img, 6, 6), [0, 0, 0]);
    assert_eq!(cell(&region_img, 7, 7), [0x41, 0xCC, 0xFF]);

    // `from` is exactly the remembered background bead; the remembered color
    // still refills a moved-away source with H2 white beads.
    let background_replace = process.request(
        9,
        "tools/call",
        json!({
            "name": "replace_color",
            "arguments": {"from": "雪白", "to": "中国红", "x0": 4, "y0": 0, "x1": 4, "y1": 0}
        }),
    );
    let text = background_replace["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("改写 1 个格"), "{text}");
    assert!(text.contains("当前背景色不变，仍为 雪白（H2）"), "{text}");
    let probe = process.request(
        10,
        "tools/call",
        json!({
            "name": "move_region",
            "arguments": {"x0": 4, "y0": 0, "x1": 4, "y1": 0, "dx": 0, "dy": 1}
        }),
    );
    let probe_img = image::load_from_memory(&response_png(&probe))
        .unwrap()
        .to_rgb8();
    assert_eq!(cell(&probe_img, 4, 0), [254, 255, 255]);
    assert_eq!(cell(&probe_img, 4, 1), [0xE7, 0x00, 0x2F]);
    let probed = response_png(&probe);

    // Illegal colors, a partial region and an out-of-canvas endpoint reject the
    // whole call: the frame and the undo history are exactly as before.
    let bad = [
        (
            json!({"name":"replace_color","arguments":{"from":"彩虹","to":"纯黑"}}),
            "未知颜色",
        ),
        (
            json!({"name":"replace_color","arguments":{"from":"纯黑","to":"彩虹"}}),
            "未知颜色",
        ),
        (
            json!({"name":"replace_color","arguments":{"from":"彩虹","to":"彩虹"}}),
            "未知颜色",
        ),
        (
            json!({"name":"replace_color","arguments":{"from":"A1","to":"纯黑"}}),
            "未知颜色",
        ),
        (
            json!({"name":"replace_color","arguments":{"from":"正红","to":"纯黑","x0":0,"y0":0,"x1":3}}),
            "全给或全省略",
        ),
        (
            json!({"name":"replace_color","arguments":{"from":"正红","to":"纯黑","x0":0,"y0":0,"x1":3,"y1":9}}),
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
    // History: one undo steps back over the move probe, so the rejects added
    // nothing.
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), response_png(&background_replace));
}

/// #48: `replace_color` history semantics over the wire — same-target and
/// zero-match calls record no undo step and keep the redo stack replayable,
/// an effective replace records one step and drops it — and the
/// `draw_batch` `replace_color` op runs in order with the other ops as one
/// atomic undo step while an illegal color rejects the whole batch without
/// touching the canvas.
#[test]
fn stdio_replace_color_keeps_history_and_composes_inside_batches() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let blank = response_png(&process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    ));
    let painted = response_png(&process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 正红 3 0 纯黑"}}),
    ));
    assert_ne!(painted, blank);
    let yellow = response_png(&process.request(
        4,
        "tools/call",
        json!({"name":"replace_color","arguments":{"from":"正红","to":"明黄"}}),
    ));
    assert_ne!(yellow, painted);

    // Undo leaves one replayable redo step behind.
    let undone = process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), painted);

    // Same target and zero matches: no change, no undo step, redo kept.
    for (id, arguments) in [
        (
            6u64,
            json!({"name":"replace_color","arguments":{"from":"明黄","to":"A4"}}),
        ),
        (
            7u64,
            json!({"name":"replace_color","arguments":{"from":"纯黑","to":"明黄","x0":5,"y0":5,"x1":7,"y1":7}}),
        ),
    ] {
        let noop = process.request(id, "tools/call", arguments);
        let text = noop["content"][0]["text"].as_str().unwrap().to_string();
        assert!(text.contains("内容无变化"), "{text}");
        assert!(text.contains("未记 undo、不清空 redo"), "{text}");
        assert_eq!(response_png(&noop), painted);
    }

    // The kept redo step still replays ...
    let replayed = process.request(8, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&replayed), yellow);
    let text = replayed["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("已重做 1 步"), "{text}");

    // ... while an effective replace records one step and drops it.
    process.request(9, "tools/call", json!({"name":"undo","arguments":{}}));
    let replaced = process.request(
        10,
        "tools/call",
        json!({"name":"replace_color","arguments":{"from":"纯黑","to":"中国红"}}),
    );
    assert!(
        replaced["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("改写 1 个格")
    );
    let replaced_png = response_png(&replaced);
    let empty = process.exchange(11, "tools/call", json!({"name":"redo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
    assert!(failure_text(&empty).contains("没有可重做"));

    // One batch runs pixels (including a `-` clear), a `from: "-"` region fill
    // that sees that clear and a recolor, in order as one undo step, counting
    // every rewritten cell.
    let batch = process.request(
        12,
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
    let undone = process.request(13, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), replaced_png);

    // A batch holding an illegal color is rejected whole, with the canvas and
    // the history untouched.
    let bad = process.exchange(
        14,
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
        15,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"replace-batch","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), replaced_png);

    // A batch whose replace changes nothing commits no undo step and keeps the
    // redo stack of the undo above replayable.
    process.request(16, "tools/call", json!({"name":"undo","arguments":{}}));
    let before_noop_batch = response_png(&process.request(
        17,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"before-noop-batch","output":"pixel"}}),
    ));
    let noop_batch = process.request(
        18,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [{"type":"replace_color","from":"正红","to":"F2"}]}
        }),
    );
    assert_ne!(noop_batch["isError"], true, "{noop_batch}");
    assert_eq!(response_png(&noop_batch), before_noop_batch);
    let replayed = process.request(19, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&replayed), replaced_png);
}

/// #49: `flip_region` mirrors one inclusive rectangle in place over the wire —
/// even and odd spans on both axes, empty cells moving along with beads — and
/// answers with the normalized region, the mirror axis and the changed-cell
/// count while the remembered background color stays. Reversed endpoints
/// normalize in the answer text, an already mirrored region or a 1×1 region
/// reports zero change with no undo step and a kept redo stack, and an unknown
/// axis or an out-of-canvas endpoint rejects the whole call with the frame and
/// the history untouched.
#[test]
fn stdio_flip_region_mirrors_regions_and_reports_changes() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    );
    let drawn = process.request(
        3,
        "tools/call",
        json!({
            "name": "draw_pixels",
            "arguments": {"pixels": "0 0 正红 1 0 纯黑 2 0 明黄 3 0 湖蓝 0 1 - 1 1 正红"}
        }),
    );
    let painted = response_png(&drawn);
    let painted_img = image::load_from_memory(&painted).unwrap().to_rgb8();
    assert_eq!(cell(&painted_img, 0, 0), [252, 61, 70]);
    assert_eq!(cell(&painted_img, 3, 0), [0x41, 0xCC, 0xFF]);

    // Even span on `horizontal`: the row reverses cell by cell.
    let flipped = process.request(
        4,
        "tools/call",
        json!({
            "name": "flip_region",
            "arguments": {"x0": 0, "y0": 0, "x1": 3, "y1": 0, "axis": "horizontal"}
        }),
    );
    assert_ne!(flipped["isError"], true, "{flipped}");
    let text = flipped["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("区域 (0,0)-(3,0)"), "{text}");
    assert!(text.contains("沿垂直中轴左右镜像翻转"), "{text}");
    assert!(text.contains("改写 4 个格"), "{text}");
    assert!(text.contains("当前背景色不变，仍为 雪白（H2）"), "{text}");
    let first = response_png(&flipped);
    let first_img = image::load_from_memory(&first).unwrap();
    let first_rgb = first_img.to_rgb8();
    assert_eq!(cell(&first_rgb, 0, 0), [0x41, 0xCC, 0xFF]);
    assert_eq!(cell(&first_rgb, 1, 0), [0xFB, 0xED, 0x56]);
    assert_eq!(cell(&first_rgb, 2, 0), [0, 0, 0]);
    assert_eq!(cell(&first_rgb, 3, 0), [252, 61, 70]);

    // Reversed endpoints on `vertical`: the answer names the normalized
    // region and both rows swap, the empty cell included.
    let swapped = process.request(
        5,
        "tools/call",
        json!({
            "name": "flip_region",
            "arguments": {"x0": 3, "y0": 1, "x1": 0, "y1": 0, "axis": "VERTICAL"}
        }),
    );
    assert_ne!(swapped["isError"], true, "{swapped}");
    let text = swapped["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("区域 (0,0)-(3,1)"), "{text}");
    assert!(text.contains("沿水平中轴上下镜像翻转"), "{text}");
    assert!(text.contains("改写 8 个格"), "{text}");
    let second = response_png(&swapped);
    let second_img = image::load_from_memory(&second).unwrap();
    let second_rgb = second_img.to_rgb8();
    // (0,0) took the empty cell from (0,1); the beads landed on row 1.
    assert_eq!(second_img.to_rgba8().get_pixel(0, 0).0[3], 0);
    assert_eq!(cell(&second_rgb, 1, 0), [252, 61, 70]);
    assert_eq!(cell(&second_rgb, 0, 1), [0x41, 0xCC, 0xFF]);
    assert_eq!(cell(&second_rgb, 3, 1), [252, 61, 70]);

    // Zero change: a mirrored span and a 1×1 region leave the frame byte-identical.
    for (id, arguments) in [
        (
            6u64,
            json!({"name":"flip_region","arguments":{"x0":2,"y0":0,"x1":5,"y1":0,"axis":"horizontal"}}),
        ),
        (
            7u64,
            json!({"name":"flip_region","arguments":{"x0":4,"y0":4,"x1":4,"y1":4,"axis":"vertical"}}),
        ),
    ] {
        let noop = process.request(id, "tools/call", arguments);
        let text = noop["content"][0]["text"].as_str().unwrap().to_string();
        assert!(text.contains("内容无变化"), "{text}");
        assert!(text.contains("翻转前后逐格一致"), "{text}");
        assert!(text.contains("未记 undo、不清空 redo"), "{text}");
        assert!(text.contains("当前背景色为 雪白（H2）"), "{text}");
        assert_eq!(response_png(&noop), second);
    }

    // An unknown axis and an out-of-canvas endpoint reject the whole call.
    let bad = [
        (
            json!({"name":"flip_region","arguments":{"x0":0,"y0":0,"x1":3,"y1":0,"axis":"diagonal"}}),
            "axis",
        ),
        (
            json!({"name":"flip_region","arguments":{"x0":0,"y0":0,"x1":1,"y1":1}}),
            "missing field",
        ),
        (
            json!({"name":"flip_region","arguments":{"x0":0,"y0":0,"x1":1,"y1":1,"axis":"horizontal","direction":"left"}}),
            "unknown field",
        ),
        (
            json!({"name":"flip_region","arguments":{"x0":0,"y0":0,"x1":8,"y1":8,"axis":"horizontal"}}),
            "越界",
        ),
        (
            json!({"name":"flip_region","arguments":{"x0":9,"y0":0,"x1":0,"y1":0,"axis":"horizontal"}}),
            "越界",
        ),
    ];
    let mut id = 8u64;
    for (arguments, expected) in bad {
        let response = process.exchange(id, "tools/call", arguments);
        id += 1;
        assert!(tool_failed(&response), "{response}");
        let text = failure_text(&response);
        assert!(text.contains(expected), "-> {text}");
    }
    // The rejects and the zero-change flips recorded nothing: the frame is
    // still the second flip's and one undo steps back to the first flip's.
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"flip-rejects","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(response_png(&still), second);
    let undone = process.request(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), first);
}

/// #49: the `draw_batch` `flip_region` op runs in order with the other ops as
/// one atomic undo step whose cell count includes the flipped cells, undo and
/// redo replay that whole step, a batch whose flips change nothing commits no
/// step and keeps the redo stack replayable, and an illegal axis or an
/// out-of-canvas region rejects the whole batch untouched.
#[test]
fn stdio_flip_region_composes_inside_batches_with_undo_redo() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let blank = response_png(&process.request(
        2,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":8,"height":8,"palette":"24"}}),
    ));
    let painted = response_png(&process.request(
        3,
        "tools/call",
        json!({"name":"draw_pixels","arguments":{"pixels":"0 0 正红 1 0 纯黑"}}),
    ));
    assert_ne!(painted, blank);

    // One batch paints and flips in order: two painted cells plus the six the
    // mirror changes, all as one undo step.
    let batch = process.request(
        4,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"pixels","pixels":"3 0 明黄 3 1 -"},
                {"type":"flip_region","x0":0,"y0":0,"x1":3,"y1":1,"axis":"horizontal"}
            ]}
        }),
    );
    assert_ne!(batch["isError"], true, "{batch}");
    let text = batch["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("批量已执行 2 步"), "{text}");
    assert!(text.contains("共绘制 8 个格"), "{text}");
    let batch_png = response_png(&batch);
    let batch_img = image::load_from_memory(&batch_png).unwrap();
    let batch_rgb = batch_img.to_rgb8();
    assert_eq!(cell(&batch_rgb, 0, 0), [0xFB, 0xED, 0x56]);
    assert_eq!(cell(&batch_rgb, 3, 0), [252, 61, 70]);
    assert_eq!(batch_img.to_rgba8().get_pixel(0, 8).0[3], 0);
    assert_eq!(cell(&batch_rgb, 3, 1), [254, 255, 255]);

    // One undo reverts the whole batch, one redo replays it whole.
    let undone = process.request(5, "tools/call", json!({"name":"undo","arguments":{}}));
    assert_eq!(response_png(&undone), painted);
    let replayed = process.request(6, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&replayed), batch_png);

    // A batch whose flips change nothing commits no undo step and keeps the
    // redo stack of the undo below replayable.
    process.request(7, "tools/call", json!({"name":"undo","arguments":{}}));
    let noop_batch = process.request(
        8,
        "tools/call",
        json!({
            "name": "draw_batch",
            "arguments": {"ops": [
                {"type":"flip_region","x0":2,"y0":0,"x1":5,"y1":0,"axis":"horizontal"},
                {"type":"flip_region","x0":4,"y0":4,"x1":4,"y1":4,"axis":"vertical"}
            ]}
        }),
    );
    assert_ne!(noop_batch["isError"], true, "{noop_batch}");
    let text = noop_batch["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("批量已执行 2 步"), "{text}");
    assert!(text.contains("共绘制 0 个格"), "{text}");
    assert_eq!(response_png(&noop_batch), painted);
    let replayed = process.request(9, "tools/call", json!({"name":"redo","arguments":{}}));
    assert_eq!(response_png(&replayed), batch_png);

    // A batch holding an illegal axis or an out-of-canvas region is rejected
    // whole, with the canvas untouched.
    let bad = [
        (
            json!({
                "name": "draw_batch",
                "arguments": {"ops": [
                    {"type":"pixels","pixels":"0 4 纯黑"},
                    {"type":"flip_region","x0":0,"y0":0,"x1":3,"y1":0,"axis":"diagonal"}
                ]}
            }),
            "翻转轴向",
        ),
        (
            json!({
                "name": "draw_batch",
                "arguments": {"ops": [
                    {"type":"pixels","pixels":"0 4 纯黑"},
                    {"type":"flip_region","x0":0,"y0":0,"x1":8,"y1":8,"axis":"vertical"}
                ]}
            }),
            "越界",
        ),
    ];
    let mut id = 10u64;
    for (arguments, expected) in bad {
        let response = process.exchange(id, "tools/call", arguments);
        id += 1;
        assert!(tool_failed(&response), "{response}");
        let text = failure_text(&response);
        assert!(text.contains("整批已拒绝"), "{text}");
        assert!(text.contains(expected), "-> {text}");
    }
    let still = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"flip-batch","output":"pixel"}}),
    );
    assert_eq!(response_png(&still), batch_png);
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
/// `current_dir`).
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
        assert_eq!(line, format!("pixeldraw {}", env!("CARGO_PKG_VERSION")));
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

/// #50: `inspect_canvas` over the wire: the summary text reports the canvas
/// size, the locked palette mode, the remembered background label, the
/// remaining undo/redo steps, the used-color count, the total bead count and
/// the `code: count` list in locked-palette order; a region adds the
/// row/column-numbered canonical bead-code matrix with `-` for empty cells; a
/// partial region and a region over 1024 cells are tool errors naming the
/// rule; `grid_preview: true` returns a valid labeled-grid PNG; and every call
/// — successful or rejected — leaves the canvas, the background and the
/// undo/redo history byte-for-byte unchanged.
#[test]
fn stdio_inspect_canvas_reports_the_summary_the_matrix_and_a_grid_preview() {
    let output = tempfile::tempdir().expect("output directory");
    let mut process = handshake(output.path());
    let listed = process.request(2, "tools/list", json!({}));
    let description = tool(&listed, "inspect_canvas")["description"]
        .as_str()
        .expect("inspect_canvas description")
        .to_string();
    assert!(description.contains("只读"), "{description}");
    assert!(description.contains("grid_preview"), "{description}");
    assert!(description.contains("1024"), "{description}");

    process.request(
        3,
        "tools/call",
        json!({"name":"create_canvas","arguments":{"width":40,"height":32,"palette":"24","background":"empty"}}),
    );
    let mut id = 4u64;
    for pixels in ["0 0 纯黑 1 0 纯黑 2 0 中国红", "5 4 碧绿", "0 4 明黄"] {
        let response = process.request(
            id,
            "tools/call",
            json!({"name":"draw_pixels","arguments":{"pixels":pixels}}),
        );
        id += 1;
        assert_ne!(response["isError"], true, "{response}");
    }
    let undone = process.request(
        id,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":1}}),
    );
    id += 1;
    assert_ne!(undone["isError"], true, "{undone}");

    // A byte-exact snapshot of the exported canvas: the read-only calls below
    // must leave the picture — and the history the summary reports — untouched.
    let before = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"before-inspect","output":"pixel"}}),
    );
    id += 1;
    let before_png = tool_png(&before);

    let summary = "画布 40x32，色表 24（已锁定），背景色 空格，可撤回 2 步、可重做 1 步，已用颜色 3 种、豆子共 4 颗。\n颜色计数（按色表顺序）：H7: 2、F5: 1、B5: 1";
    let inspected = process.request(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{}}),
    );
    id += 1;
    assert_ne!(inspected["isError"], true, "{inspected}");
    assert_eq!(inspected["content"][0]["text"].as_str().unwrap(), summary);
    assert_eq!(
        inspected["content"].as_array().unwrap().len(),
        1,
        "no preview without grid_preview: {inspected}"
    );

    // Reversed endpoints normalize to the same numbered matrix.
    let region = process.request(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{"x0":2,"y0":2,"x1":0,"y1":0}}),
    );
    id += 1;
    assert_ne!(region["isError"], true, "{region}");
    assert_eq!(
        region["content"][0]["text"].as_str().unwrap(),
        concat!(
            "画布 40x32，色表 24（已锁定），背景色 空格，可撤回 2 步、可重做 1 步，已用颜色 3 种、豆子共 4 颗。\n",
            "颜色计数（按色表顺序）：H7: 2、F5: 1、B5: 1\n",
            "区域 (0,0)-(2,2) 逐格色号（0 基坐标、含端点、空格为 -）：\n",
            "     0   1   2\n",
            "0   H7  H7  F5\n",
            "1    -   -   -\n",
            "2    -   -   -"
        )
    );

    // A partial region is a tool error; an over-cap region names the 1024-cell
    // cap and asks for a smaller range; exactly 1024 cells stays legal.
    let response = process.exchange(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{"x0":1}}),
    );
    id += 1;
    assert!(tool_failed(&response), "{response}");
    assert!(
        failure_text(&response).contains("必须 4 个全给或全省略"),
        "{response}"
    );
    let response = process.exchange(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{"x0":0,"y0":0,"x1":32,"y1":31}}),
    );
    id += 1;
    assert!(tool_failed(&response), "{response}");
    let text = failure_text(&response);
    assert!(text.contains("1024"), "{text}");
    assert!(text.contains("缩小范围"), "{text}");
    let capped = process.request(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{"x0":0,"y0":0,"x1":31,"y1":31}}),
    );
    id += 1;
    assert_ne!(capped["isError"], true, "{capped}");

    // `grid_preview: true` attaches a valid PNG: the labeled 1px grid of the
    // requested region (two 16px cells plus three 1px lines, 28/20 label
    // margins) and of the whole canvas.
    let preview = process.request(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{"x0":0,"y0":0,"x1":1,"y1":1,"grid_preview":true}}),
    );
    id += 1;
    let png = tool_png(&preview);
    let image =
        image::load_from_memory_with_format(&png, image::ImageFormat::Png).expect("valid PNG");
    assert_eq!((image.width(), image.height()), (63, 55));
    let whole = process.request(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{"grid_preview":true}}),
    );
    id += 1;
    let image = image::load_from_memory_with_format(&tool_png(&whole), image::ImageFormat::Png)
        .expect("valid PNG");
    assert_eq!((image.width(), image.height()), (709, 565));

    // Pure read-only: the same summary, the same exported bytes and exactly
    // the same two undo steps (and one redo step) as before the inspections.
    let after = process.request(
        id,
        "tools/call",
        json!({"name":"inspect_canvas","arguments":{}}),
    );
    id += 1;
    assert_eq!(after["content"][0]["text"].as_str().unwrap(), summary);
    let saved = process.request(
        id,
        "tools/call",
        json!({"name":"save_image","arguments":{"filename":"after-inspect","output":"pixel"}}),
    );
    id += 1;
    assert_eq!(tool_png(&saved), before_png);
    let undone = process.request(
        id,
        "tools/call",
        json!({"name":"undo","arguments":{"steps":3}}),
    );
    id += 1;
    assert_ne!(undone["isError"], true, "{undone}");
    assert!(
        undone["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("已撤回 2 步"),
        "{undone}"
    );
    let empty = process.exchange(id, "tools/call", json!({"name":"undo","arguments":{}}));
    assert!(tool_failed(&empty), "{empty}");
}
