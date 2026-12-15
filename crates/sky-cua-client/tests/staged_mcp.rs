//! Exercise the shipped launcher and client on an isolated socket. Only the
//! service replies are synthetic. No live desktop or host registration needed.
#![cfg(any(target_os = "linux", all(target_os = "macos", target_arch = "aarch64")))]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use base64::Engine as _;
use serde_json::{Value, json};
use sky_cua_capture::{ModelScreenshotFormat, prepare_model_capture_with_format};
use sky_cua_platform::model::CaptureInfo;

struct Host {
    root: PathBuf,
    client: Child,
    stdout: BufReader<ChildStdout>,
    next_id: u32,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.client.kill();
        let _ = self.client.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Host {
    fn launch(images: bool) -> Self {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = Path::new("/tmp").join(format!("mcp-{}", uuid::Uuid::new_v4()));
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", _) => "darwin-arm64",
            ("linux", "aarch64") => "linux-arm64",
            _ => "linux-x64",
        };
        let bin = root.join("bin");
        let runtime = bin.join("runtimes").join(platform);
        fs::create_dir_all(&runtime).unwrap();
        fs::copy(repo.join("bin/sky-cua-client"), bin.join("sky-cua-client")).unwrap();
        symlink(
            env!("CARGO_BIN_EXE_sky-cua-client"),
            runtime.join("sky-cua-client"),
        )
        .unwrap();
        symlink(repo.join("resources"), root.join("resources")).unwrap();
        let service = root.join("service");
        fs::write(&service, include_bytes!("fixtures/desktop_service.py")).unwrap();
        fs::set_permissions(&service, fs::Permissions::from_mode(0o700)).unwrap();

        fs::write(root.join("config.toml"), "").unwrap();
        let mut client = Command::new(bin.join("sky-cua-client"))
            .arg("mcp")
            .current_dir(&root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &root)
            .env("SKY_CUA_CONFIG_PATH", root.join("config.toml"))
            .env(
                "SKY_CUA_CODEX_BROWSER_SOCKET_PATH",
                root.join("browser.sock"),
            )
            .env("SKY_CUA_REPO_ROOT", &root)
            .env("SKY_CUA_SURFACES", "desktop,browser")
            .env("SKY_CUA_SERVICE_PATH", service)
            .env("SKY_CUA_SERVICE_SOCKET_PATH", root.join("service.sock"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(client.stdout.take().unwrap());
        let mut host = Self {
            root,
            client,
            stdout,
            next_id: 1,
        };
        let mut params = json!({
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"fixture","version":"1"},
            "model":"gpt-6.1-terra"
        });
        if !images {
            params["modelCapabilities"] = json!({"supportsImages":false});
        }
        let init = host.request("initialize", params);
        assert_eq!(init["serverInfo"]["name"], "sky-cua");
        writeln!(
            host.client.stdin.as_mut().unwrap(),
            "{}",
            json!({
                "jsonrpc":"2.0","method":"notifications/initialized"
            })
        )
        .unwrap();
        let list = host.request("tools/list", json!({}));
        let tools = list["tools"].as_array().unwrap();
        let capture = tools
            .iter()
            .find(|t| t["name"] == "capture_desktop")
            .unwrap();
        assert_eq!(
            capture["inputSchema"]["properties"]
                .get("screenshot_delivery")
                .is_some(),
            images
        );
        host
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(
            self.client.stdin.as_mut().unwrap(),
            "{}",
            json!({
                "jsonrpc":"2.0", "id":id, "method":method, "params":params
            })
        )
        .unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        assert!(line.ends_with('\n'), "missing JSON line for {id}");
        let mut response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], id);
        assert!(response.get("error").is_none(), "{}", response["error"]);
        response["result"].take()
    }

    fn call(&mut self, tool: &str, args: Value, reply: Value) -> Value {
        fs::write(
            self.root.join(reply["type"].as_str().unwrap()),
            reply.to_string(),
        )
        .unwrap();
        let result = self.request("tools/call", json!({"name":tool, "arguments":args}));
        assert_eq!(result["isError"], false, "{}", result["content"][0]["text"]);
        result
    }

    fn finish(mut self) {
        drop(self.client.stdin.take());
        let mut extra = String::new();
        assert_eq!(self.stdout.read_line(&mut extra).unwrap(), 0, "{extra}");
        assert!(self.client.wait().unwrap().success());
    }
}

fn observation(path: &Path, mime: &str, size: usize, elements: Value) -> Value {
    json!({"type":"appshot_capture", "result":{
        "request_id":"shot","application":{"name":"Fixture"},"ax_status":"available",
        "capture_scope":"window","capture_backend":"screen_capture_kit",
        "image":{"path":path,"mime_type":mime,"size_bytes":size,"dimensions":{"width":96,"height":64}},
        "appshot":{
            "appshot_id":"shot","surface":"desktop","trigger":"observe","consistency":"partial",
            "captured_at":"2026-01-01T00:00:00Z","capability_profile_id":"desktop",
            "app_id":"fixture.app","window_id":"42",
            "bounds":{"space":"desktop_logical","x":100,"y":50,"width":128,"height":85},
            "semantic_projection":{"focused_app":{"app_id":"fixture.app","name":"Éditeur"},
                "accessibility":"available","elements":elements},
            "action_snapshot":{"snapshot_id":"snap"},
            "coverage":{"pixels_complete":true,"semantics_complete":false,
                        "secure_regions_redacted":false,"projection_truncated":false},
            "image":{"content_id":"image","mime_type":mime,"size_bytes":size,
                     "sha256":"00".repeat(32),"source":"host_private_artifact","persistence":"temporary"},
            "diagnostics":[{"code":"AccessibilityTreeTruncated","message":"Partial tree"}]
        }
    }})
}

#[test]
fn text_only_observation_preserves_actionable_json() {
    let mut host = Host::launch(false);
    for (count, repeats) in [(220, 42), (1, 6000)] {
        let mut elements: Vec<_> = (0..count)
            .map(|i| {
                json!({
                    "element_index":i+17, "role":"button", "name":"Réessayer",
                    "state_flags":[],"semantic_actions":["click"],
                    "value":format!("Result {}", "界🦀\n\"".repeat(repeats)),
                    "bounds":{"space":"stream_pixels","x":5,"y":9,"width":40,"height":20}
                })
            })
            .collect();
        if count == 1 {
            elements[0]["role"] = json!("text_field");
            elements[0]["state_flags"] = json!(["ax", "enabled", "focused"]);
            elements[0]["semantic_actions"] = json!(["focus", "set_value"]);
            elements[0]["text"] =
                json!({"character_count":24000, "content":"🦀".repeat(24000), "truncated":false});
        }
        let reply = observation(
            &host.root.join("private.webp"),
            "image/webp",
            123,
            json!(elements),
        );
        let result = host.call("observe", json!({"surface":"desktop"}), reply);
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
        let shot = &result["structuredContent"]["result"];
        assert_eq!(shot["app_id"], "fixture.app");
        assert_eq!(shot["image"]["size_bytes"], 123);
        assert_eq!(shot["image"]["mime_type"], "image/webp");
        assert_eq!(shot["capture_scope"], "window");
        assert_eq!(shot["diagnostics"][0]["code"], "AccessibilityTreeTruncated");
        assert_eq!(
            shot["semantic_projection"]["elements"],
            json!(&elements[..count.min(200)])
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        let (_, body) = text.split_once("(bounded JSON):\n").unwrap();
        let (projection, _) = body.split_once("\n[Semantic projection truncated").unwrap();
        eprintln!(
            "{count} elements: {} semantic bytes, {} total text bytes",
            projection.len(),
            text.len()
        );
        assert!(projection.len() <= 32 * 1024);
        assert_eq!(shot["coverage"]["projected_semantic_nodes"], count.min(200));
        let parsed: Value = serde_json::from_str(projection).unwrap();
        assert_eq!(parsed["focused_app"]["app_id"], "fixture.app");
        let retained = parsed["elements"].as_array().unwrap();
        if count > 1 {
            assert!(text.len() > 32 * 1024);
            assert!(retained.len() < count);
            assert_eq!(retained, &elements[..retained.len()]);
        } else {
            assert_eq!(retained[0]["text"]["truncated"], true);
            assert!(retained[0]["value"].as_str().unwrap().ends_with('…'));
        }
        assert_eq!(
            retained[0]["semantic_actions"],
            elements[0]["semantic_actions"]
        );
        assert_eq!(retained[0]["state_flags"], elements[0]["state_flags"]);
        assert_eq!(parsed["elements"][0]["element_index"], 17);
        assert_eq!(parsed["elements"][0]["bounds"], elements[0]["bounds"]);
        assert_eq!(parsed["elements"][0]["name"], "Réessayer");
        assert!(text.contains("app_id=fixture.app"));
        assert!(text.contains("snapshot_id=snap"));
        assert!(text.contains("pixel_size=96x64 image/webp"));
        assert!(text.contains("AccessibilityTreeTruncated"));
    }
    host.finish();
}

fn screenshot(capture: &CaptureInfo) -> Value {
    json!({"type":"screenshot","snapshot":{
        "snapshot_id":"snap","created_at":"2026-01-01T00:00:00Z",
        "environment":{"session_kind":"macos","capture_backend":capture.backend,
            "input_backend":"none","semantic_backend":"none","portal_capabilities":{}},
        "capabilities":sky_cua_platform::model::test_support::available_capabilities(),"focused_app":{"app_id":"fixture.app","name":"Éditeur"},
        "capture":capture,"diagnostics":[{"code":"Fixture","message":"Diagnostic"}],
        "elements":[{"element_index":17,"role":"button","name":"Réessayer",
            "state_flags":[],"semantic_actions":["click"],
            "bounds":{"space":"stream_pixels","x":5,"y":9,"width":40,"height":20}}]
    }})
}

fn assert_image(result: &Value, mime: &str, expected: &[u8]) {
    let blocks = result["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], mime);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(blocks[1]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(bytes, expected);
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (96, 64));
}

#[test]
fn desktop_image_delivery_matches_the_model_capture() {
    let mut host = Host::launch(true);
    let source = host.root.join("raw.png");
    let rgb = image::RgbImage::from_fn(192, 128, |x, y| image::Rgb([x as u8, y as u8, 93]));
    rgb.save(&source).unwrap();
    for format in [ModelScreenshotFormat::Webp, ModelScreenshotFormat::Jpeg] {
        let model = prepare_model_capture_with_format(
            &host.root,
            "model",
            &source,
            format,
            (96, 96),
            Some(80),
        )
        .unwrap();
        let mime = format!("image/{}", format.as_str());
        let bytes = fs::read(&model.path).unwrap();
        let mut capture: CaptureInfo = serde_json::from_value(json!({
            "backend":"screen_capture_kit","capture_scope":"window",
            "logical_rect":{"space":"desktop_logical","x":100,"y":50,"width":128,"height":85}
        }))
        .unwrap();
        let path = model.path.clone();
        model.apply_to(&mut capture);
        let reference = host.call(
            "capture_desktop",
            json!({"screenshot_delivery":"path"}),
            screenshot(&capture),
        );
        assert_eq!(reference["content"].as_array().unwrap().len(), 1);
        let inline = host.call(
            "capture_desktop",
            json!({"screenshot_delivery":"inline"}),
            screenshot(&capture),
        );
        assert_image(&inline, &mime, &bytes);
        let snapshot = &inline["structuredContent"]["result"];
        assert_eq!(
            snapshot["capture"],
            reference["structuredContent"]["result"]["capture"]
        );
        assert_eq!(snapshot["capture"]["inspection_image_path"], json!(path));
        assert_eq!(snapshot["capture"]["logical_to_pixel_scale"], 0.75);
        assert_eq!(snapshot["capture"]["model_image_format"], format.as_str());
        assert_eq!(snapshot["capture"]["model_image_quality"], 80);
        assert_eq!(snapshot["capture"]["model_image_bytes"], bytes.len());
        assert_eq!(
            snapshot["capture"]["pixel_size"],
            json!({"width":96,"height":64})
        );
        assert_eq!(
            snapshot["capture"]["original_pixel_size"],
            json!({"width":192,"height":128})
        );
        assert_eq!(snapshot["detail"], "compact");
        assert_eq!(snapshot["focused_app"]["app_id"], "fixture.app");
        assert_eq!(snapshot["elements"][0]["element_index"], 17);
        assert_eq!(snapshot["elements"][0]["bounds"]["width"], 40.0);
        assert!(!snapshot.to_string().contains(source.to_str().unwrap()));
        assert_eq!(snapshot["diagnostics"][0]["message"], "Diagnostic");

        let observed = host.call(
            "observe",
            json!({"surface":"desktop"}),
            observation(&path, &mime, bytes.len(), json!([])),
        );
        assert_image(&observed, &mime, &bytes);
        let summary = observed["content"][0]["text"].as_str().unwrap();
        assert!(summary.contains("snapshot_id=snap"));
        assert!(summary.contains("pixel_size=96x64"));
        assert!(!summary.contains("(bounded JSON)"));
        assert!(
            !observed["structuredContent"]
                .to_string()
                .contains(path.to_str().unwrap())
        );
        fs::remove_file(&path).unwrap();

        // A browser capture can carry its own bytes without a persisted path.
        let browser = host.call(
            "capture_screen",
            json!({"surface":"browser","target":"user_chrome","tab_id":"123"}),
            json!({"type":"browser","response":{"type":"screenshot","response":{
                "target":"user_chrome","tab_id":"123","width":96,"height":64,
                "mime_type":mime,"data_base64":base64::engine::general_purpose::STANDARD.encode(&bytes),
                "diagnostics":[]
            }}}),
        );
        assert_image(&browser, &mime, &bytes);
        let browser_capture = &browser["structuredContent"]["result"];
        assert_eq!(browser_capture["width"], 96);
        assert!(browser_capture.get("screenshot_path").is_none());
        assert!(browser_capture.get("data_base64").is_none());

        let fallback = host.call(
            "observe",
            json!({"surface":"desktop"}),
            observation(&path, &mime, bytes.len(), json!([{"name":"Réessayer"}])),
        );
        let text = fallback["content"][0]["text"].as_str().unwrap();
        assert!(!fallback.to_string().contains(path.to_str().unwrap()));
        assert_eq!(
            fallback["structuredContent"]["result"]["diagnostics"][1]["code"],
            "AppShotImageAttachmentFailed"
        );
        assert!(text.contains("Image attachment failed"));
        assert!(text.contains("Réessayer"));

        capture.clear_image_fields();
        let missing = host.call(
            "capture_desktop",
            json!({"screenshot_delivery":"inline"}),
            screenshot(&capture),
        );
        assert_eq!(missing["content"].as_array().unwrap().len(), 1);
        assert!(
            missing["structuredContent"]["result"]["capture"]
                .get("inspection_image_path")
                .is_none()
        );
    }
    host.finish();
}
