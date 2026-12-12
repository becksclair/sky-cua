use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn invalid_policy_responds_without_starting_service_or_echoing_values() {
    let path = std::env::temp_dir().join(format!("sky-policy-{}.toml", uuid::Uuid::new_v4()));
    std::fs::write(&path, "[surfaces]\nbrowser = 'private-test-value'\n").unwrap();

    for setting in [
        "sky-cua.toml",
        "SKY_CUA_SURFACES",
        "SKY_CUA_BROWSER_CONTROL_MODE",
        "SKY_CUA_BROWSER",
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sky-cua-client"));
        command
            .arg("mcp")
            .env("SKY_CUA_CONFIG_PATH", &path)
            .env("SKY_CUA_SERVICE_PATH", path.with_extension("missing"))
            .env("SKY_CUA_SERVICE_SOCKET_PATH", path.with_extension("sock"))
            .env_remove("SKY_CUA_SURFACES")
            .env_remove("SKY_CUA_BROWSER_CONTROL_MODE")
            .env_remove("SKY_CUA_BROWSER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if setting != "sky-cua.toml" {
            command.env(setting, "private-test-value");
        }
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        for (id, method) in [(1, "initialize"), (2, "tools/list"), (3, "initialize")] {
            let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}});
            if id == 1 {
                write!(
                    input,
                    "Content-Length: {}\r\n\r\n{request}",
                    request.to_string().len()
                )
                .unwrap();
            } else {
                writeln!(input, "{request}").unwrap();
            }
        }
        drop(input);

        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let (header, body) = stdout
            .split_once("\r\n\r\n")
            .expect("framed initialization error");
        let length: usize = header
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        let (first, rest) = body.split_at(length);
        let replies: Vec<Value> = std::iter::once(first)
            .chain(rest.lines())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(output.status.success());
        assert_eq!(replies.len(), 3, "expected initialization errors on stdout");
        assert!(!stdout.contains("private-test-value") && !stderr.contains("private-test-value"));
        for (index, reply) in replies.iter().enumerate() {
            assert_eq!(reply["id"], index + 1);
            let error = &reply["error"];
            if index == 1 {
                assert_eq!(error["data"]["code"], "NotInitialized");
            } else {
                assert_eq!(error["data"]["code"], "InvalidPolicy");
                let message = error["message"].as_str().unwrap();
                assert!(message.contains(setting));
                if setting == "SKY_CUA_BROWSER" {
                    assert!(message.contains("Remove"));
                }
            }
        }
        if setting == "sky-cua.toml" {
            std::fs::remove_file(&path).unwrap();
        }
    }
}
