use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(10);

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
        let (response, _) = self.exchange_with_roots(id, method, params, &[]);
        response
    }

    /// Send one JSON-RPC request and answer any server-initiated `roots/list`
    /// requests with `root_uris`, returning the matching response and how many
    /// times the server queried `roots/list`.
    fn exchange_with_roots(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        root_uris: &[String],
    ) -> (Value, usize) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + TIMEOUT;
        let mut roots_queries = 0usize;
        loop {
            let line = self
                .stdout
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("JSON-RPC response timed out or stdout closed")
                .expect("read stdout");
            let message: Value = serde_json::from_str(&line).expect("stdout must be JSON-RPC");
            assert_eq!(message["jsonrpc"], "2.0", "{message}");
            if message.get("id").is_none() && message["method"].is_string() {
                continue;
            }
            if message["method"] == "roots/list" {
                roots_queries += 1;
                let roots: Vec<Value> = root_uris.iter().map(|uri| json!({"uri": uri})).collect();
                self.send(json!({
                    "jsonrpc": "2.0",
                    "id": message["id"],
                    "result": { "roots": roots }
                }));
                continue;
            }
            assert_eq!(message["id"], id, "{message}");
            return (message, roots_queries);
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        let response = self.exchange(id, method, params);
        assert!(response.get("error").is_none(), "{response}");
        response.get("result").expect("JSON-RPC result").clone()
    }

    fn request_with_roots(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        root_uris: &[String],
    ) -> (Value, usize) {
        let (response, roots_queries) = self.exchange_with_roots(id, method, params, root_uris);
        assert!(response.get("error").is_none(), "{response}");
        (
            response.get("result").expect("JSON-RPC result").clone(),
            roots_queries,
        )
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn tool_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .expect("tool content")
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_pngs(result: &Value) -> Vec<Vec<u8>> {
    result["content"]
        .as_array()
        .expect("tool content")
        .iter()
        .filter(|block| block["type"] == "image")
        .map(|block| {
            assert_eq!(block["mimeType"], "image/png");
            STANDARD
                .decode(block["data"].as_str().expect("base64 image"))
                .expect("valid base64")
        })
        .collect()
}

fn response_png(result: &Value) -> Vec<u8> {
    assert_ne!(result["isError"], true, "{}", tool_text(result));
    let images = tool_pngs(result);
    assert_eq!(images.len(), 1, "{result}");
    assert!(images[0].starts_with(b"\x89PNG\r\n\x1a\n"));
    images.into_iter().next().unwrap()
}

fn start(output: &Path) -> Process {
    let cwd = tempfile::tempdir().expect("working directory");
    let mut process = Process::spawn(
        cwd.path(),
        &[std::ffi::OsStr::new("--output-dir"), output.as_os_str()],
    );
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "pixeldraw-e2e", "version": "1.0.0"}
        }),
    );
    assert_eq!(initialized["serverInfo"]["name"], "pixeldraw");
    let instructions = initialized["instructions"].as_str().unwrap_or_default();
    assert!(instructions.contains("6 个工具") && instructions.contains("18 种操作"));
    for tool in [
        "create_canvas",
        "draw_batch",
        "undo",
        "save_image",
        "match_colors",
        "list_colors",
    ] {
        assert!(
            instructions.contains(tool),
            "{tool} missing from instructions"
        );
    }
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    process
}

fn call(process: &mut Process, id: u64, name: &str, arguments: Value) -> Value {
    process.request(
        id,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    )
}

fn is_error(result: &Value) -> bool {
    result["isError"] == true
}

fn cli(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pixeldraw"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run pixeldraw CLI")
}

#[test]
fn cli_help_version_unknown_argument_and_output_dir() {
    let cwd = tempfile::tempdir().expect("working directory");

    let help = cli(cwd.path(), &["--help"]);
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(
        text.contains("PixelDraw") && text.contains("--output-dir"),
        "{text}"
    );
    assert!(text.contains("verify-log"), "{text}");

    let version = cli(cwd.path(), &["--version"]);
    assert!(version.status.success());
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(text.starts_with("pixeldraw "), "{text}");

    let unknown = cli(cwd.path(), &["--unknown-test-option"]);
    assert!(!unknown.status.success());

    let bare = cli(cwd.path(), &["--output-dir"]);
    assert!(!bare.status.success());

    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let result = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "pixel"}),
    );
    assert!(!response_png(&result).is_empty());
    let saved = call(
        &mut process,
        3,
        "save_image",
        json!({"dir": ".", "filename": "cli.png", "output": "pixel", "return_preview": "none"}),
    );
    assert!(!is_error(&saved), "{}", tool_text(&saved));
    assert!(output.path().join("cli.png").exists());
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 1);
}

#[test]
fn stdio_repo_docs_name_every_published_tool() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tools = [
        "match_colors",
        "list_colors",
        "create_canvas",
        "draw_batch",
        "undo",
        "save_image",
    ];
    for name in ["README.md", "README.zh-CN.md"] {
        let text = std::fs::read_to_string(root.join(name)).expect(name);
        for tool in tools {
            assert!(text.contains(tool), "{name} is missing {tool}");
        }
        assert!(text.contains("verify-log"), "{name} is missing verify-log");
    }
}

#[test]
fn tools_list_publishes_the_six_tool_surface_and_strict_schemas() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let listed = process.request(2, "tools/list", json!({}));
    let tools = listed["tools"].as_array().expect("tools array");
    let mut names: Vec<&str> = tools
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
    for tool in tools {
        let annotations = &tool["annotations"];
        assert!(
            annotations.is_object(),
            "{} has no annotations",
            tool["name"]
        );
        assert!(annotations["readOnlyHint"].is_boolean(), "{}", tool["name"]);
        assert!(
            annotations["destructiveHint"].is_boolean(),
            "{}",
            tool["name"]
        );
        assert!(
            annotations["idempotentHint"].is_boolean(),
            "{}",
            tool["name"]
        );
        assert!(
            annotations["openWorldHint"].is_boolean(),
            "{}",
            tool["name"]
        );
        assert!(!tool["description"].as_str().unwrap_or_default().is_empty());
    }
    let by_name = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing"))
            .clone()
    };
    let create = by_name("create_canvas");
    let schema = &create["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["width"]["maximum"], 128);
    assert_eq!(schema["properties"]["palette"]["enum"], json!(["221"]));
    let draw = by_name("draw_batch");
    let ops = &draw["inputSchema"]["properties"]["ops"];
    assert_eq!(ops["minItems"], 1);
    assert_eq!(ops["maxItems"], 1024);
    let save = by_name("save_image");
    assert_eq!(save["inputSchema"]["required"], json!(["dir"]), "{save}");
    assert_eq!(
        save["inputSchema"]["properties"]["dir"]["type"], "string",
        "{}",
        save["inputSchema"]["properties"]["dir"]
    );
    assert_eq!(
        save["inputSchema"]["properties"]["dir"]["minLength"], 1,
        "{}",
        save["inputSchema"]["properties"]["dir"]
    );
    assert!(
        save["inputSchema"]["properties"]["dir"]["description"]
            .as_str()
            .is_some_and(|desc| desc.contains("重复")),
        "{}",
        save["inputSchema"]["properties"]["dir"]
    );
    assert!(
        save["inputSchema"]["properties"]["output"]["$ref"] == "#/$defs/ExportOutput"
            || save["inputSchema"]["properties"]["output"]["enum"]
                .as_array()
                .is_some_and(|values| values.iter().any(|value| value == "bfp")),
        "{}",
        save["inputSchema"]["properties"]["output"]
    );
    assert_eq!(
        save["inputSchema"]["properties"]["show_brand"]["type"],
        "boolean"
    );
    assert_eq!(
        save["inputSchema"]["properties"]["show_brand"]["default"],
        true
    );
    assert!(
        save["inputSchema"]["properties"]["show_brand"]["description"]
            .as_str()
            .is_some_and(|desc| desc.contains("不要取消")),
        "{}",
        save["inputSchema"]["properties"]["show_brand"]
    );
    let match_colors = by_name("match_colors");
    assert_eq!(
        match_colors["inputSchema"]["properties"]["colors"]["maxItems"],
        64
    );
}

#[test]
fn unknown_fields_and_retired_diamond_parameters_are_rejected() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let create_extra = call(
        &mut process,
        3,
        "create_canvas",
        json!({"width": 4, "height": 4, "unexpected": 1}),
    );
    assert!(is_error(&create_extra), "{}", tool_text(&create_extra));
    let message = tool_text(&create_extra).to_lowercase();
    assert!(
        message.contains("unknown field") || message.contains("未知"),
        "{message}"
    );

    for op in [
        json!({"type": "diamond", "x": 0, "y": 0, "width": 2, "height": 2, "color": "正红", "fill": true, "cx": 1}),
        json!({"type": "circle", "cx": 0, "cy": 0, "radius": 2, "color": "正红", "fill": true}),
        json!({"type": "pixels", "pixels": "0 0 正红", "extra": true}),
    ] {
        let result = call(
            &mut process,
            4,
            "draw_batch",
            json!({"ops": [op], "preview": "none"}),
        );
        assert!(is_error(&result), "{result}");
    }

    for bad_save in [
        json!({"filename": "missing-dir.png", "output": "pixel", "return_preview": "none"}),
        json!({"dir": null, "filename": "null-dir.png", "output": "pixel", "return_preview": "none"}),
    ] {
        let result = call(&mut process, 5, "save_image", bad_save);
        assert!(is_error(&result), "{result}");
    }
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
}

#[test]
fn list_colors_and_match_colors_cover_the_locked_pack() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let colors = call(&mut process, 2, "list_colors", json!({}));
    let text = tool_text(&colors);
    assert!(
        text.starts_with("色卡包 mard-221（pack_id=1），共 221 色。"),
        "{text}"
    );
    assert!(text.contains("雪白 H2 #FEFFFF"));

    let series = call(&mut process, 3, "list_colors", json!({"series": " h "}));
    let text = tool_text(&series);
    assert!(text.contains("色系 H") && text.contains("雪白 H2"));
    assert!(!text.contains("正红 F2"));

    for bad in [
        json!({"series": "Z"}),
        json!({"palette": "24"}),
        json!({"palette": "144"}),
    ] {
        let result = call(&mut process, 4, "list_colors", bad);
        assert!(is_error(&result), "{result}");
    }

    let matched = call(
        &mut process,
        5,
        "match_colors",
        json!({"colors": ["#FF0000"], "top_k": 2}),
    );
    let text = tool_text(&matched);
    assert!(text.contains("大红 F4"), "{text}");
    let invalid = call(
        &mut process,
        6,
        "match_colors",
        json!({"colors": ["#fff", "red"]}),
    );
    assert!(is_error(&invalid));
    let text = tool_text(&invalid);
    assert!(
        text.contains("共 2 个非法色值") && text.contains("第 1 项"),
        "{text}"
    );
    let empty = call(&mut process, 7, "match_colors", json!({"colors": []}));
    assert!(is_error(&empty));
    let too_high = call(
        &mut process,
        8,
        "match_colors",
        json!({"colors": ["#000000"], "top_k": 11}),
    );
    assert!(is_error(&too_high));

    let created = call(
        &mut process,
        9,
        "create_canvas",
        json!({"width": 2, "height": 2, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));
    let locked = call(
        &mut process,
        10,
        "match_colors",
        json!({"colors": ["#FEFFFF"]}),
    );
    assert!(tool_text(&locked).contains("当前图纸已锁定色卡包"));
}

#[test]
fn create_canvas_previews_defaults_and_atomic_ops() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());

    let plain = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 8, "height": 8}),
    );
    assert!(tool_text(&plain).contains("已创建 8x8 像素图纸"));
    assert!(
        tool_pngs(&plain).is_empty(),
        "no ops and no preview is text-only"
    );

    let with_ops = call(
        &mut process,
        3,
        "create_canvas",
        json!({
            "width": 8,
            "height": 8,
            "ops": [
                {"type": "pixels", "pixels": "0 0 正红"},
                {"type": "grid", "x": 2, "y": 2, "rows": ["aa"], "legend": {"a": "纯黑"}}
            ],
            "context": {"model": "e2e", "note": "context stays in the header"}
        }),
    );
    let text = tool_text(&with_ops);
    assert!(text.contains("画布 8x8"), "{text}");
    assert!(text.contains("可撤回 0 步"), "{text}");
    assert_eq!(
        tool_pngs(&with_ops).len(),
        1,
        "ops default to a pixel preview"
    );

    let grid = call(
        &mut process,
        4,
        "create_canvas",
        json!({"width": 2, "height": 2, "ops": [{"type": "pixels", "pixels": "0 0 正红"}], "preview": "grid"}),
    );
    let grid_png = response_png(&grid);
    let image = image::load_from_memory(&grid_png).unwrap().to_rgb8();
    assert!(
        image.width() > 16 && image.height() > 16,
        "the grid preview has label margins"
    );

    let before = call(
        &mut process,
        5,
        "draw_batch",
        json!({"ops": [{"type": "pixels", "pixels": "1 1 正红"}], "preview": "none"}),
    );
    assert!(!is_error(&before), "{}", tool_text(&before));
    let failed = call(
        &mut process,
        6,
        "create_canvas",
        json!({
            "width": 3,
            "height": 3,
            "ops": [
                {"type": "pixels", "pixels": "0 0 正红"},
                {"type": "circle", "x": 0, "y": 0, "diameter": 0, "color": "纯黑", "fill": true}
            ],
            "preview": "none"
        }),
    );
    let message = tool_text(&failed);
    assert!(is_error(&failed));
    assert!(message.contains("第 2 步（circle）"), "{message}");
    // The failed replacement left the old 8x8 canvas untouched.
    let saved = call(
        &mut process,
        7,
        "save_image",
        json!({"dir": ".", "filename": "kept.png", "output": "pixel", "return_preview": "none"}),
    );
    assert!(tool_text(&saved).contains("2x2"), "{}", tool_text(&saved));
}

#[test]
fn draw_batch_runs_all_eighteen_ops_and_undoes_them_as_one_step() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 16, "height": 16, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let ops = json!([
        {"type": "pixels", "pixels": "0 0 正红"},
        {"type": "line", "x0": 0, "y0": 1, "x1": 4, "y1": 1, "color": "纯黑"},
        {"type": "rect", "x0": 1, "y0": 2, "x1": 3, "y1": 4, "color": "明黄", "fill": true},
        {"type": "triangle", "x0": 5, "y0": 0, "x1": 8, "y1": 0, "x2": 6, "y2": 3, "color": "纯黑", "fill": false},
        {"type": "circle", "x": 9, "y": 0, "diameter": 4, "color": "正红", "fill": true},
        {"type": "ellipse", "x": 0, "y": 5, "width": 4, "height": 2, "color": "纯黑", "fill": true},
        {"type": "diamond", "x": 5, "y": 5, "width": 4, "height": 3, "color": "正红", "fill": false},
        {"type": "curve", "points": [[0, 8], [4, 6], [8, 9]], "color": "纯黑"},
        {"type": "grid", "x": 9, "y": 5, "rows": ["aa"], "legend": {"a": "正红"}},
        {"type": "sprite", "name": "t", "x": 12, "y": 10},
        {"type": "polygon", "points": [[11, 0], [15, 0], [13, 4]], "color": "正红", "fill": true},
        {"type": "rounded_rect", "x0": 0, "y0": 11, "x1": 4, "y1": 15, "radius": 1, "color": "纯黑", "fill": true},
        {"type": "flood_fill", "x": 15, "y": 0, "color": "明黄"},
        {"type": "replace_color", "from": "明黄", "to": "纯黑"},
        {"type": "copy_region", "x0": 0, "y0": 0, "x1": 0, "y1": 0, "dx": 1, "dy": 0},
        {"type": "mirror", "axis": "horizontal", "x0": 0, "y0": 0, "x1": 7, "y1": 15},
        {"type": "outline", "color": "正红", "background": "H2"},
        {"type": "symmetry", "axis": "x", "ops": [{"type": "pixels", "pixels": "0 15 纯黑"}]}
    ]);
    let drawn = call(
        &mut process,
        3,
        "draw_batch",
        json!({
            "ops": ops,
            "sprites": {"t": {"legend": {"a": "正红"}, "rows": ["aa"]}},
            "preview": "pixel"
        }),
    );
    let text = tool_text(&drawn);
    assert!(!is_error(&drawn), "{text}");
    assert!(text.contains("批量已执行 19 步"), "{text}");
    assert!(text.contains("颜色计数（按色表顺序）"), "{text}");
    assert_eq!(tool_pngs(&drawn).len(), 1);

    let undone = call(&mut process, 4, "undo", json!({}));
    let text = tool_text(&undone);
    assert!(text.contains("已撤回 1 步，剩余可撤回 0 步"), "{text}");
    let empty = call(&mut process, 5, "undo", json!({}));
    assert!(is_error(&empty));
    let zero = call(&mut process, 6, "undo", json!({"steps": 0}));
    assert!(is_error(&zero));
}

#[test]
fn sprites_are_request_scoped_and_symmetry_composes() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 5, "height": 5, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let sprite = json!({"type": "sprite", "name": "t", "x": 0, "y": 0});
    let placed = call(
        &mut process,
        3,
        "draw_batch",
        json!({"ops": [sprite.clone()], "sprites": {"t": {"legend": {"a": "正红"}, "rows": ["aa"]}}, "preview": "none"}),
    );
    assert!(!is_error(&placed), "{}", tool_text(&placed));
    let missing = call(
        &mut process,
        4,
        "draw_batch",
        json!({"ops": [sprite], "preview": "none"}),
    );
    assert!(is_error(&missing));
    assert!(tool_text(&missing).contains("未定义的模板名"));

    let symmetry = call(
        &mut process,
        5,
        "draw_batch",
        json!({
            "ops": [{"type": "symmetry", "axis": "both", "ops": [
                {"type": "pixels", "pixels": "0 0 纯黑"},
                {"type": "pixels", "pixels": "1 0 正红"}
            ]}],
            "preview": "pixel"
        }),
    );
    let text = tool_text(&symmetry);
    assert!(!is_error(&symmetry), "{text}");
    assert!(text.contains("批量已执行 3 步"), "{text}");

    let bad_child = call(
        &mut process,
        6,
        "draw_batch",
        json!({"ops": [{"type": "symmetry", "axis": "x", "ops": [{"type": "pixels", "pixels": "0 0 彩虹"}]}], "preview": "none"}),
    );
    assert!(is_error(&bad_child));
    assert!(tool_text(&bad_child).contains("子操作第 1 步（pixels）"));

    let deep = call(
        &mut process,
        7,
        "draw_batch",
        json!({"ops": [{"type": "symmetry", "axis": "x", "ops": [
            {"type": "symmetry", "axis": "y", "ops": [
                {"type": "symmetry", "axis": "both", "ops": [{"type": "pixels", "pixels": "0 0 纯黑"}]}
            ]}
        ]}], "preview": "none"}),
    );
    assert!(is_error(&deep));
    assert!(tool_text(&deep).contains("嵌套过深"));
}

#[test]
fn draw_batch_prevalidation_aggregates_and_leaves_the_canvas_alone() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 8, "height": 8, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let failed = call(
        &mut process,
        3,
        "draw_batch",
        json!({
            "ops": [
                {"type": "pixels", "pixels": "0 0 彩虹"},
                {"type": "circle", "x": 0, "y": 0, "diameter": 0, "color": "纯黑", "fill": true},
                {"type": "grid", "x": 0, "y": 0, "rows": ["Z"]}
            ],
            "preview": "none"
        }),
    );
    let message = tool_text(&failed);
    assert!(is_error(&failed));
    assert!(message.contains("批量预校验未通过"), "{message}");
    assert!(message.contains("- 第 1 步（pixels）"), "{message}");
    assert!(message.contains("- 第 2 步（circle）"), "{message}");
    assert!(message.contains("- 第 3 步（grid）"), "{message}");

    let empty = call(
        &mut process,
        4,
        "draw_batch",
        json!({"ops": [], "preview": "none"}),
    );
    assert!(is_error(&empty));
    assert!(tool_text(&empty).contains("ops 不能为空"));

    let drawn = call(
        &mut process,
        5,
        "draw_batch",
        json!({"ops": [{"type": "pixels", "pixels": "0 0 正红"}], "preview": "none"}),
    );
    assert!(
        tool_text(&drawn).contains("共绘制 1 个格"),
        "{}",
        tool_text(&drawn)
    );
}

#[test]
fn clipped_steps_warn_without_failing_and_zero_work_stays_quiet() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let clipped = call(
        &mut process,
        3,
        "draw_batch",
        json!({"ops": [{"type": "circle", "x": 100, "y": 100, "diameter": 4, "color": "正红", "fill": true}], "preview": "none"}),
    );
    let text = tool_text(&clipped);
    assert!(!is_error(&clipped), "{text}");
    assert!(text.contains("非阻塞警告"), "{text}");
    assert!(
        text.contains("第 1 步（circle）参数合法，但裁剪后没有格子落入画布"),
        "{text}"
    );

    let quiet = call(
        &mut process,
        4,
        "draw_batch",
        json!({"ops": [{"type": "grid", "x": 0, "y": 0, "rows": [".."]}], "preview": "none"}),
    );
    assert!(!is_error(&quiet));
    assert!(!tool_text(&quiet).contains("非阻塞警告"));

    let pixels = call(
        &mut process,
        5,
        "draw_batch",
        json!({"ops": [{"type": "pixels", "pixels": "100 100 正红"}], "preview": "none"}),
    );
    assert!(!is_error(&pixels));
    assert!(tool_text(&pixels).contains("第 1 步（pixels）参数合法，但裁剪后没有格子"));
}

#[test]
fn save_image_writes_all_five_outputs_with_independent_previews() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let pixel = call(
        &mut process,
        3,
        "save_image",
        json!({"dir": ".", "filename": "pixel", "output": "pixel", "return_preview": "all"}),
    );
    assert!(tool_text(&pixel).contains("output=pixel"));
    let pixel_pngs = tool_pngs(&pixel);
    assert_eq!(pixel_pngs.len(), 1);
    let disk_pixel = std::fs::read(output.path().join("pixel.png")).expect("pixel.png");
    assert_eq!(
        image::load_from_memory(&disk_pixel)
            .expect("decode disk pixel.png")
            .to_rgba8()
            .dimensions(),
        (128, 128)
    );
    assert_eq!(
        image::load_from_memory(&pixel_pngs[0])
            .expect("decode returned pixel.png")
            .to_rgba8()
            .dimensions(),
        (128, 128)
    );

    // Default `return_preview` ("pixel") returns the same dynamically upscaled
    // PNG (`8..=32x`, long side <= 1024px) as disk `output=pixel`.
    let pixel_default = call(
        &mut process,
        9,
        "save_image",
        json!({"dir": ".", "filename": "pixel-default", "output": "pixel"}),
    );
    let pixel_default_disk =
        std::fs::read(output.path().join("pixel-default.png")).expect("pixel-default.png");
    assert_eq!(
        image::load_from_memory(&pixel_default_disk)
            .expect("decode disk pixel-default.png")
            .to_rgba8()
            .dimensions(),
        (128, 128)
    );
    let pixel_default_preview = response_png(&pixel_default);
    assert_eq!(pixel_default_preview, pixel_default_disk);
    assert_eq!(
        image::load_from_memory(&pixel_default_preview)
            .expect("decode upscaled preview")
            .to_rgba8()
            .dimensions(),
        (128, 128)
    );

    let pattern = call(
        &mut process,
        4,
        "save_image",
        json!({"dir": ".", "filename": "chart", "output": "pattern", "return_preview": "all"}),
    );
    assert_eq!(tool_pngs(&pattern).len(), 1);
    let branded_chart = image::load_from_memory(
        &std::fs::read(output.path().join("chart.png")).expect("chart.png"),
    )
    .expect("decode chart.png")
    .to_rgb8();
    assert!(
        branded_chart.pixels().any(|p| p.0 == [0xFF, 0x24, 0x42]),
        "default pattern sheet retains the top-right brand badge"
    );

    let pattern_plain = call(
        &mut process,
        10,
        "save_image",
        json!({
            "dir": ".",
            "filename": "chart-plain",
            "output": "pattern",
            "return_preview": "none",
            "show_brand": false
        }),
    );
    assert!(!is_error(&pattern_plain), "{}", tool_text(&pattern_plain));
    let plain_chart = image::load_from_memory(
        &std::fs::read(output.path().join("chart-plain.png")).expect("chart-plain.png"),
    )
    .expect("decode chart-plain.png")
    .to_rgb8();
    assert!(
        plain_chart.pixels().all(|p| p.0 != [0xFF, 0x24, 0x42]),
        "show_brand=false omits the top-right brand badge"
    );

    let both = call(
        &mut process,
        5,
        "save_image",
        json!({"dir": ".", "filename": "pair.PNG", "output": "both", "return_preview": "all"}),
    );
    assert_eq!(tool_pngs(&both).len(), 2);
    assert!(output.path().join("pair.PNG").exists());
    assert!(output.path().join("pair-pattern.png").exists());

    let all = call(
        &mut process,
        6,
        "save_image",
        json!({"dir": ".", "filename": "all", "output": "all", "return_preview": "all"}),
    );
    assert_eq!(tool_pngs(&all).len(), 2);
    for name in [
        "all.bfp",
        "all.bflog.jsonl.zst",
        "all.manifest.json",
        "all.png",
        "all-pattern.png",
    ] {
        assert!(output.path().join(name).exists(), "{name}");
    }

    let none = call(
        &mut process,
        7,
        "save_image",
        json!({"dir": ".", "filename": "text", "output": "pixel", "return_preview": "none"}),
    );
    assert!(tool_pngs(&none).is_empty());

    // The `.bfp` default: trio files, one preview, three hashes in the text.
    let trio = call(
        &mut process,
        8,
        "save_image",
        json!({"dir": ".", "filename": "trio", "return_preview": "pixel"}),
    );
    let text = tool_text(&trio);
    assert!(text.contains("output=bfp"), "{text}");
    assert!(
        text.contains("canvas_sha256=")
            && text.contains("bfp_sha256=")
            && text.contains("log_sha256="),
        "{text}"
    );
    let trio_png = response_png(&trio);
    assert_eq!(
        image::load_from_memory(&trio_png)
            .expect("decode trio preview")
            .to_rgba8()
            .dimensions(),
        (128, 128)
    );
    assert!(output.path().join("trio.bfp").exists());
    assert!(output.path().join("trio.bflog.jsonl.zst").exists());
    assert!(output.path().join("trio.manifest.json").exists());
}

#[test]
fn save_image_enforces_names_collisions_and_extension_matching() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    for bad in ["", "../escape.png", "NUL.png", ".hidden.png", "-a.png"] {
        let result = call(
            &mut process,
            3,
            "save_image",
            json!({"dir": ".", "filename": bad, "output": "pixel", "return_preview": "none"}),
        );
        assert!(is_error(&result), "{bad:?}");
    }
    let mismatch = call(
        &mut process,
        4,
        "save_image",
        json!({"dir": ".", "filename": "cat.bfp", "output": "both", "return_preview": "none"}),
    );
    assert!(is_error(&mismatch));
    let message = tool_text(&mismatch);
    assert_eq!(
        message.matches(".png").count(),
        1,
        "deduped extensions: {message}"
    );

    std::fs::write(output.path().join("blocked-pattern.png"), b"keep").unwrap();
    let blocked = call(
        &mut process,
        5,
        "save_image",
        json!({"dir": ".", "filename": "blocked", "output": "both", "return_preview": "none"}),
    );
    assert!(is_error(&blocked));
    assert!(!output.path().join("blocked.png").exists());
    assert_eq!(
        std::fs::read(output.path().join("blocked-pattern.png")).unwrap(),
        b"keep"
    );

    let before = std::fs::read_dir(output.path()).unwrap().count();
    let auto = call(
        &mut process,
        6,
        "save_image",
        json!({"dir": ".", "output": "pixel", "return_preview": "none"}),
    );
    assert!(!is_error(&auto), "{}", tool_text(&auto));
    assert_eq!(
        std::fs::read_dir(output.path()).unwrap().count(),
        before + 1
    );
}

#[test]
fn space_and_h2_beads_are_counted_separately() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());

    let blank = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 2, "height": 2, "background": "empty", "preview": "none"}),
    );
    assert!(!is_error(&blank), "{}", tool_text(&blank));
    let saved = call(
        &mut process,
        3,
        "save_image",
        json!({"dir": ".", "filename": "blank", "output": "pixel", "return_preview": "none"}),
    );
    assert!(
        tool_text(&saved).contains("已用颜色 0 种、豆子共 0 颗"),
        "{}",
        tool_text(&saved)
    );

    let conflict = call(
        &mut process,
        4,
        "create_canvas",
        json!({"width": 2, "height": 2, "background": "empty", "background_color": "正红"}),
    );
    assert!(is_error(&conflict));
    assert!(tool_text(&conflict).contains("互斥"));

    let white = call(
        &mut process,
        5,
        "create_canvas",
        json!({"width": 2, "height": 2, "background_color": "H2", "preview": "none"}),
    );
    assert!(!is_error(&white), "{}", tool_text(&white));
    let saved = call(
        &mut process,
        6,
        "save_image",
        json!({"dir": ".", "filename": "white", "output": "pixel", "return_preview": "none"}),
    );
    assert!(
        tool_text(&saved).contains("已用颜色 1 种、豆子共 4 颗"),
        "{}",
        tool_text(&saved)
    );

    let uncreated = output.path().join("unused");
    let _ = uncreated;
    let mut fresh = start(&uncreated);
    let missing = call(
        &mut fresh,
        2,
        "save_image",
        json!({"dir": ".", "output": "pixel"}),
    );
    assert!(is_error(&missing));
    assert!(tool_text(&missing).contains("尚未创建图纸"));
}

#[test]
fn verify_log_cli_replays_plain_and_zstd_and_fails_on_tampering() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({
            "width": 3,
            "height": 3,
            "ops": [{"type": "pixels", "pixels": "0 0 正红"}],
            "preview": "none"
        }),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));
    let drawn = call(
        &mut process,
        3,
        "draw_batch",
        json!({"ops": [{"type": "pixels", "pixels": "1 1 纯黑"}], "preview": "none"}),
    );
    assert!(!is_error(&drawn), "{}", tool_text(&drawn));
    let undone = call(&mut process, 4, "undo", json!({}));
    assert!(!is_error(&undone), "{}", tool_text(&undone));
    let saved = call(
        &mut process,
        5,
        "save_image",
        json!({"dir": ".", "filename": "session", "output": "bfp", "return_preview": "none"}),
    );
    assert!(!is_error(&saved), "{}", tool_text(&saved));
    drop(process);

    let zst = output.path().join("session.bflog.jsonl.zst");
    let bfp = output.path().join("session.bfp");
    let plain = output.path().join("session.bflog.jsonl");
    let decoded = zstd::decode_all(std::fs::read(&zst).unwrap().as_slice()).unwrap();
    std::fs::write(&plain, &decoded).unwrap();

    let cwd = tempfile::tempdir().expect("cwd");
    let verified = cli(
        cwd.path(),
        &[
            "verify-log",
            zst.to_str().unwrap(),
            "--bfp",
            bfp.to_str().unwrap(),
        ],
    );
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    let text = String::from_utf8(verified.stdout).unwrap();
    assert!(text.contains("校验通过"), "{text}");
    assert!(text.contains(".bfp 交叉核对一致"), "{text}");

    let plain_run = cli(cwd.path(), &["verify-log", plain.to_str().unwrap()]);
    assert!(
        plain_run.status.success(),
        "{}",
        String::from_utf8_lossy(&plain_run.stderr)
    );

    let mut tampered = String::from_utf8(decoded).unwrap();
    // The log normalizes colors to canonical codes, so tamper that spelling.
    tampered = tampered.replacen("\"pixels\":\"0 0 F2\"", "\"pixels\":\"0 0 F3\"", 1);
    let tampered_path = output.path().join("tampered.bflog.jsonl");
    std::fs::write(&tampered_path, tampered.as_bytes()).unwrap();
    let rejected = cli(cwd.path(), &["verify-log", tampered_path.to_str().unwrap()]);
    assert!(!rejected.status.success());
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        stderr.contains("正文哈希") || stderr.contains("seq="),
        "{stderr}"
    );

    let missing = cwd.path().join("nope.bflog.jsonl");
    let run = cli(cwd.path(), &["verify-log", missing.to_str().unwrap()]);
    assert!(!run.status.success());
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("无法读取日志文件") && stderr.contains("nope.bflog.jsonl"),
        "{stderr}"
    );
}

#[test]
fn undo_caps_the_history_at_sixteen_steps() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));
    for index in 0..20 {
        let x = index % 4;
        let y = index / 4;
        let result = call(
            &mut process,
            3 + index as u64,
            "draw_batch",
            json!({"ops": [{"type": "pixels", "pixels": format!("{x} {y} 正红")}], "preview": "none"}),
        );
        assert!(!is_error(&result), "{}", tool_text(&result));
    }
    let undone = call(&mut process, 100, "undo", json!({"steps": 20}));
    let text = tool_text(&undone);
    assert!(!is_error(&undone), "{text}");
    assert!(text.contains("已撤回 16 步，剩余可撤回 0 步"), "{text}");
    let empty = call(&mut process, 101, "undo", json!({}));
    assert!(is_error(&empty));
    assert!(tool_text(&empty).contains("没有可撤回"));
}

#[test]
fn draw_batch_rejects_more_than_1024_steps_in_one_call() {
    let output = tempfile::tempdir().expect("output");
    let mut process = start(output.path());
    let created = call(
        &mut process,
        2,
        "create_canvas",
        json!({"width": 16, "height": 16, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));
    let ops: Vec<Value> = (0..1025)
        .map(|index| json!({"type": "pixels", "pixels": format!("{} {} 正红", index % 16, (index / 16) % 16)}))
        .collect();
    let rejected = call(
        &mut process,
        3,
        "draw_batch",
        json!({"ops": ops, "preview": "none"}),
    );
    assert!(is_error(&rejected));
    assert!(
        tool_text(&rejected).contains("1024"),
        "{}",
        tool_text(&rejected)
    );
}

fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_str().expect("UTF-8 tempdir path");
    let normalized = raw.replace('\\', "/");
    let mut encoded = String::new();
    for byte in normalized.bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if keep {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn start_custom(cwd: &Path, args: &[&std::ffi::OsStr], advertise_roots: bool) -> Process {
    let mut process = Process::spawn(cwd, args);
    let capabilities = if advertise_roots {
        json!({"roots": {"listChanged": true}})
    } else {
        json!({})
    };
    let initialized = process.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": capabilities,
            "clientInfo": {"name": "pixeldraw-roots-e2e", "version": "1.0.0"}
        }),
    );
    assert_eq!(initialized["serverInfo"]["name"], "pixeldraw");
    process.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    process
}

#[test]
fn save_image_dir_uses_mcp_roots_explicit_output_dir_and_fallback() {
    let outside = tempfile::tempdir().expect("outside");

    // 1. No `--output-dir` + client advertises `roots`: relative `dir` resolves
    //    against `<root>`, absolute `dir` skips `roots/list`, and updated roots
    //    take effect live on the next save.
    let cwd = tempfile::tempdir().expect("cwd");
    let ws1 = tempfile::tempdir().expect("ws1");
    let ws2 = tempfile::tempdir().expect("ws2");
    let ws1_uri = path_to_file_uri(ws1.path());
    let ws2_uri = path_to_file_uri(ws2.path());

    let mut proc_roots = start_custom(cwd.path(), &[], true);
    let created = call(
        &mut proc_roots,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    );
    assert!(!is_error(&created), "{}", tool_text(&created));

    let (saved_default, queries) = proc_roots.request_with_roots(
        3,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {"dir": "output", "filename": "from-root.png", "output": "pixel", "return_preview": "none"}
        }),
        &["https://ignored.example/root".into(), ws1_uri.clone()],
    );
    assert!(!is_error(&saved_default), "{}", tool_text(&saved_default));
    assert_eq!(queries, 1, "relative save queries roots/list once");
    assert!(ws1.path().join("output").join("from-root.png").exists());
    assert!(!cwd.path().join("output").exists());

    let (saved_rel, queries) = proc_roots.request_with_roots(
        4,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {"dir": "art/cats", "filename": "rel.png", "output": "pixel", "return_preview": "none"}
        }),
        std::slice::from_ref(&ws1_uri),
    );
    assert!(!is_error(&saved_rel), "{}", tool_text(&saved_rel));
    assert_eq!(queries, 1);
    assert!(ws1.path().join("art").join("cats").join("rel.png").exists());

    let (saved_abs, queries) = proc_roots.request_with_roots(
        5,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {
                "dir": outside.path().to_str().unwrap(),
                "filename": "abs.png",
                "output": "pixel",
                "return_preview": "none"
            }
        }),
        std::slice::from_ref(&ws1_uri),
    );
    assert!(!is_error(&saved_abs), "{}", tool_text(&saved_abs));
    assert_eq!(queries, 0, "absolute dir does not need to query roots/list");
    assert!(outside.path().join("abs.png").exists());

    // Live workspace switch: next call sees ws2 without restarting the server.
    let (saved_ws2, queries) = proc_roots.request_with_roots(
        6,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {"dir": "fresh", "filename": "live.png", "output": "pixel", "return_preview": "none"}
        }),
        &[ws2_uri],
    );
    assert!(!is_error(&saved_ws2), "{}", tool_text(&saved_ws2));
    assert_eq!(queries, 1);
    assert!(ws2.path().join("fresh").join("live.png").exists());

    // Empty roots list falls back gracefully to `<cwd>/output`.
    let (saved_empty_roots, queries) = proc_roots.request_with_roots(
        7,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {"dir": ".", "filename": "fallback-empty.png", "output": "pixel", "return_preview": "none"}
        }),
        &[],
    );
    assert!(
        !is_error(&saved_empty_roots),
        "{}",
        tool_text(&saved_empty_roots)
    );
    assert_eq!(queries, 1);
    assert!(
        cwd.path()
            .join("output")
            .join("fallback-empty.png")
            .exists()
    );

    // 2. No `--output-dir` + client does NOT advertise `roots`: relative dir falls back to `./output`.
    let cwd2 = tempfile::tempdir().expect("cwd2");
    let mut proc_no_roots = start_custom(cwd2.path(), &[], false);
    assert!(!is_error(&call(
        &mut proc_no_roots,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    )));
    let saved_fb = call(
        &mut proc_no_roots,
        3,
        "save_image",
        json!({"dir": ".", "filename": "plain.png", "output": "pixel", "return_preview": "none"}),
    );
    assert!(!is_error(&saved_fb), "{}", tool_text(&saved_fb));
    assert!(cwd2.path().join("output").join("plain.png").exists());

    let saved_fb_rel = call(
        &mut proc_no_roots,
        4,
        "save_image",
        json!({"dir": "sub", "filename": "nested.png", "output": "pixel", "return_preview": "none"}),
    );
    assert!(!is_error(&saved_fb_rel), "{}", tool_text(&saved_fb_rel));
    assert!(
        cwd2.path()
            .join("output")
            .join("sub")
            .join("nested.png")
            .exists()
    );

    let saved_fb_abs = call(
        &mut proc_no_roots,
        5,
        "save_image",
        json!({
            "dir": outside.path().to_str().unwrap(),
            "filename": "from-no-roots.png",
            "output": "pixel",
            "return_preview": "none"
        }),
    );
    assert!(!is_error(&saved_fb_abs), "{}", tool_text(&saved_fb_abs));
    assert!(outside.path().join("from-no-roots.png").exists());

    // 3. Explicit `--output-dir` always takes precedence over `roots` and never queries `roots/list`.
    let cwd3 = tempfile::tempdir().expect("cwd3");
    let explicit = tempfile::tempdir().expect("explicit");
    let mut proc_explicit = start_custom(
        cwd3.path(),
        &[
            std::ffi::OsStr::new("--output-dir"),
            explicit.path().as_os_str(),
        ],
        true,
    );
    assert!(!is_error(&call(
        &mut proc_explicit,
        2,
        "create_canvas",
        json!({"width": 4, "height": 4, "preview": "none"}),
    )));
    let (saved_exp, queries) = proc_explicit.request_with_roots(
        3,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {"dir": "batch1", "filename": "exp.png", "output": "pixel", "return_preview": "none"}
        }),
        std::slice::from_ref(&ws1_uri),
    );
    assert!(!is_error(&saved_exp), "{}", tool_text(&saved_exp));
    assert_eq!(queries, 0, "explicit --output-dir never queries roots/list");
    assert!(explicit.path().join("batch1").join("exp.png").exists());

    let (saved_exp_abs, queries) = proc_explicit.request_with_roots(
        4,
        "tools/call",
        json!({
            "name": "save_image",
            "arguments": {
                "dir": outside.path().to_str().unwrap(),
                "filename": "exp-abs.png",
                "output": "pixel",
                "return_preview": "none"
            }
        }),
        &[ws1_uri],
    );
    assert!(!is_error(&saved_exp_abs), "{}", tool_text(&saved_exp_abs));
    assert_eq!(queries, 0);
    assert!(outside.path().join("exp-abs.png").exists());
}
