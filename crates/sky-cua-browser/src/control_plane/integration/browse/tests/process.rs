//! The real CLI boundary: these tests spawn `fixture.py` or a shell script.
use super::super::mcp::{Cli, Client, InstalledCli};
use super::fake::{FakeBrowse, merge};
use super::*;
use sky_cua_platform::test_support::write_executable;
use std::time::Instant;

struct Program {
    root: PathBuf,
    binary: String,
}

impl Drop for Program {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

impl Program {
    fn new(source: &str) -> Self {
        let root = std::env::temp_dir().join(format!("browse-process-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let binary = root.join("browse");
        write_executable(&binary, source);
        Self {
            binary: binary.to_str().unwrap().into(),
            root,
        }
    }

    fn fixture(state: &Value) -> Self {
        let program = Self::new(include_str!("../fixture.py"));
        fs::write(program.root.join("state"), state.to_string()).unwrap();
        program
    }

    fn lines(&self, file: &str) -> Vec<String> {
        fs::read_to_string(self.root.join(file))
            .unwrap_or_default()
            .lines()
            .map(Into::into)
            .collect()
    }

    fn adapter(&self, runtime: &Arc<BrowserControlRuntime>) -> Adapter {
        let config = self.root.join("sky.toml");
        write_config(
            &config,
            &self.binary,
            "browse_id = 'test'\nbrowse_name = 'Fixture'\n",
        );
        Adapter::configured(runtime, Env::empty().with(MACHINE_CONFIG_PATH_ENV, config))
    }
}

/// Everything a caller can observe from one connection.
async fn transcript(cli: &dyn Cli, binary: &str, calls: &[(&str, Value)]) -> Vec<Value> {
    let mut client = Client::connect(cli, binary).await.unwrap();
    let mut tools: Vec<_> = client.tools.iter().cloned().collect();
    tools.sort();
    let mut seen = vec![json!({
        "version":client.version,"tools":tools,
        "count":client.supports("locator.count"),"click":client.supports("click.selector"),
    })];
    for (tool, args) in calls {
        let reply = match client.call(tool, args.clone(), true).await {
            Ok(value) => value,
            Err(error) => json!({"error":error.to_string(),"ambiguous":client.sent_mutation}),
        };
        seen.push(json!([tool, reply]));
    }
    seen
}

#[tokio::test]
async fn fake_matches_the_subprocess_fixture() {
    let agent = json!({"browser":"test","tab":1,"id":"sky-a","lent":false,"targetId":"A"});
    let lent = json!({"browser":"test","tab":3,"lent":true,"targetId":"USER"});
    let base = json!({"tabs":[agent, lent],"relay":"initial","selector":"css=button",
        "trace_inputs":true,"body":"- textbox \"Message\" [ref=e17]"});
    let list = ("tabs", json!({"action":"list"}));
    let open = (
        "tabs",
        json!({"action":"new","browser":"test","id":"sky-b","url":"about:blank"}),
    );
    let close = ("tabs", json!({"action":"close","tab":"sky-a"}));
    let locator_click = ("click", json!({"tab":"sky-a","selector":"css=button"}));
    let count = (
        "execute",
        json!({"tab":"sky-a","code":"return await page.locator(\"css=button\").count()"}),
    );
    let status = ("status", json!({}));

    let cases = [
        (
            json!({}),
            vec![
                status.clone(),
                list.clone(),
                open.clone(),
                ("snapshot", json!({"tab":"sky-a"})),
                ("click", json!({"tab":"sky-a","ref":"e1"})),
                ("snapshot", json!({"tab":"sky-a"})),
                ("type", json!({"tab":"sky-a","ref":"e17","text":" Q "})),
                ("press", json!({"tab":"sky-a","key":"Enter"})),
                ("screenshot", json!({"tab":"sky-a"})),
                (
                    "navigate",
                    json!({"tab":"sky-a","url":"https://example.invalid/"}),
                ),
                ("handoff", json!({"tab":"sky-a","message":"Continue"})),
                count.clone(),
                locator_click.clone(),
                close.clone(),
                ("tabs", json!({"action":"close","tab":3})),
                status.clone(),
            ],
        ),
        (
            json!({"matches":0,"site_denied":true,"timeout":true,"profile":"Other",
                "links":[{"id":"team","default":true},{"default":false}],"compatible":false}),
            vec![
                status.clone(),
                locator_click.clone(),
                (
                    "navigate",
                    json!({"tab":"sky-a","url":"https://example.invalid/"}),
                ),
                ("handoff", json!({"tab":"sky-a","message":"Continue"})),
                count.clone(),
            ],
        ),
        (
            json!({"matches":2,"count_reply":"tab: 2\n\n1","disabled":"press"}),
            vec![locator_click.clone(), count.clone()],
        ),
        (json!({"missing":"code"}), vec![]),
        (json!({"missing":"selector"}), vec![]),
        (json!({"disconnect":true}), vec![locator_click.clone()]),
        (
            json!({"disconnect":true}),
            vec![("click", json!({"tab":"sky-a","x":1,"y":1}))],
        ),
        (json!({"lose_status":true}), vec![status.clone()]),
        (
            json!({"lose_status_after_new":true}),
            vec![open.clone(), status.clone()],
        ),
        (json!({"lose_new":true}), vec![open]),
        (json!({"lose_close":true}), vec![close]),
        (
            json!({"lose_list":true,"restart":true,"replacement":{"busy":true}}),
            vec![list],
        ),
    ];
    for (faults, calls) in cases {
        let mut state = base.clone();
        merge(&mut state, &faults);
        let program = Program::fixture(&state);
        let fake = FakeBrowse::new(state);

        let expected = transcript(&InstalledCli, &program.binary, &calls).await;
        assert_eq!(transcript(&fake, "", &calls).await, expected, "{faults}");
        assert_eq!(fake.calls(), program.lines("calls"), "{faults}");
        let inputs: Vec<Value> = program
            .lines("inputs")
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(fake.inputs(), inputs, "{faults}");
        let saved: Value = serde_json::from_str(&program.lines("state").concat()).unwrap();
        assert_eq!(fake.state(), saved, "{faults}");
    }

    for state in [
        json!({}),
        json!({"pair":"c9ae4a76-49e1-4e8e-a5e6-d6013b8a10b1","spaced":true,"legacy":true}),
        json!({"invalid":"missing"}),
        json!({"invalid":"duplicate"}),
        json!({"invalid":"truncated"}),
        json!({"invalid":"alias"}),
        json!({"invalid":"pending"}),
    ] {
        let program = Program::fixture(&state);
        let expected = InstalledCli.pairings(&program.binary).await.unwrap();
        let listed = FakeBrowse::new(state.clone()).pairings("").await.unwrap();
        assert_eq!(
            String::from_utf8(listed).unwrap(),
            String::from_utf8(expected).unwrap(),
            "{state}"
        );
    }
}

#[tokio::test]
async fn installed_cli_runs_an_operation_and_reports_a_lost_process() {
    let program = Program::fixture(&json!({"tabs":[],"relay":"initial"}));
    let runtime = BrowserControlRuntime::new_with_recovery_path(program.root.join("recovery.json"));
    let adapter = program.adapter(&runtime);
    let mut session = adapter.connect_for(OperationClass::Mutation).await.unwrap();
    assert_eq!(session.info()["id"], "browse:test");
    assert!(session.tabs().await.unwrap().is_empty());
    // The first mutation pins the profile that `pair --list` reported.
    let pin = profile::binding_path(Some("test"), &adapter.env).unwrap();
    assert!(pin.exists());

    let state = json!({"tabs":[],"relay":"initial","lose_status":true});
    fs::write(program.root.join("state"), state.to_string()).unwrap();
    let error = adapter.connect().await.err().unwrap();
    assert!(error.to_string().contains("disconnected"), "{error}");
}

#[tokio::test]
async fn installed_cli_reports_start_protocol_and_exit_failures() {
    let missing = Client::connect(&InstalledCli, "/nonexistent/browse").await;
    assert!(
        missing
            .err()
            .unwrap()
            .to_string()
            .contains("Cannot start Browse")
    );
    let program =
        Program::new("#!/bin/sh\n[ \"$1\" = mcp ] && read -r _ && echo not-json\nexit 3\n");
    let malformed = Client::connect(&InstalledCli, &program.binary).await;
    assert!(
        malformed
            .err()
            .unwrap()
            .to_string()
            .contains("Malformed Browse response")
    );
    let failed = InstalledCli.pairings(&program.binary).await.unwrap_err();
    assert!(
        failed.to_string().contains("Cannot verify profile"),
        "{failed}"
    );
}

#[tokio::test]
async fn connect_timeout_stops_a_silent_process() {
    let program = Program::new("#!/bin/sh\necho $$ > \"$0.pid\"\nexec sleep 60\n");
    let runtime = BrowserControlRuntime::new_with_recovery_path(program.root.join("recovery.json"));
    let adapter = program.adapter(&runtime);
    let connect = adapter.connect();
    tokio::pin!(connect);
    let pid_file = program.root.join("browse.pid");
    let started = Instant::now();
    let pid: i32 = loop {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::select! {
            biased;
            _ = &mut connect => panic!("a silent process cannot connect"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
        if let Ok(pid) = fs::read_to_string(&pid_file)
            && let Ok(pid) = pid.trim().parse()
        {
            break pid;
        }
    };
    // Only the timeout is left to wait for. Skip it instead of sleeping.
    tokio::time::pause();
    let error = connect.await.err().unwrap();
    tokio::time::resume();
    assert!(error.to_string().contains("timed out"), "{error}");

    // SAFETY: signal 0 only checks for existence.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(started.elapsed() < Duration::from_secs(5), "peer survived");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
