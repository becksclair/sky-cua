//! One local, operator-initiated proof. Browse only reports lent or agent
//! tabs, so ordinary discovery cannot infer a Chromium profile directory.
use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::{sleep, timeout},
};

impl BrowserControlRuntime {
    pub async fn setup_browse() -> Result<()> {
        let env = Env::process();
        let config = load_machine_config_with_env(&env)
            .map_err(|_| anyhow::anyhow!("Invalid Browse machine configuration"))?
            .browser_control;
        ensure!(
            config.browse_id.is_none() && config.browse_name.is_none(),
            "Remove both browse_id and browse_name before setting up Brave Default"
        );
        let path = profile::binding_path(None, &env)?;
        ensure!(
            !path.try_exists()?,
            "Brave Default is already bound. Verify the pairing and move the old Sky binding aside before setting up a replacement"
        );
        let binary = profile::binary(&config)?;
        let pin = tokio::select! {
            result = timeout(Duration::from_secs(90), prove_default(binary)) =>
                result.context("Browse setup timed out. Check pairing in Brave Default and retry setup-browse")??,
            _ = tokio::signal::ctrl_c() => bail!("Browse setup cancelled. Close the setup tab"),
        };
        pin.save(&path)?;
        println!("Brave Default verified. Close the setup tab and restart Sky.");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn macos_brave(registered: Option<(String, PathBuf)>, stable: Option<PathBuf>) -> Result<PathBuf> {
    // Let macOS choose the Brave channel, but pass the profile explicitly.
    // Opening the URL directly could reuse the last active work profile.
    if let Some((id, executable)) = registered
        && matches!(
            id.as_str(),
            "com.brave.Browser"
                | "com.brave.Browser.beta"
                | "com.brave.Browser.dev"
                | "com.brave.Browser.nightly"
                | "com.brave.Browser.origin"
                | "com.brave.Browser.origin.nightly"
        )
    {
        return Ok(executable);
    }
    stable.context("Brave Browser not found. Use an explicit Browse profile override")
}

fn brave() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let exe = "Brave Browser.app/Contents/MacOS/Brave Browser";
        let stable = std::iter::once(PathBuf::from("/Applications"))
            .chain(std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications")))
            .map(|dir| dir.join(exe))
            .find(|path| path.is_file());
        macos_brave(sky_cua_macos_core::default_http_browser(), stable)
    }
    #[cfg(not(target_os = "macos"))]
    Ok("brave-browser".into())
}

fn launch_brave(executable: PathBuf, url: &str) -> Result<tokio::process::Child> {
    tokio::process::Command::new(executable)
        .args(["--profile-directory=Default", url])
        // Ctrl-C cancels setup without signalling a cold-started browser.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Cannot launch Brave Default. Check Brave or set browse_id and browse_name")
}

async fn prove_default(binary: &str) -> Result<profile::Pin> {
    let mut client = Client::connect(&InstalledCli, binary).await?;
    let initial = client.call("status", json!({}), false).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let path = format!("/{}", Uuid::new_v4().simple());
    let url = format!("http://{}{}", listener.local_addr()?, path);
    let title = format!("Sky setup {}", Uuid::new_v4().simple());
    let executable = brave()?;
    #[cfg(target_os = "macos")]
    if let Some(name) = executable.file_name() {
        println!("Opening {} with profile Default.", name.to_string_lossy());
    }
    launch_brave(executable, &url)?;
    println!(
        "Confirm Brave Default and lend only the new Sky setup tab using the Browse toolbar button. Press Ctrl-C to cancel."
    );
    serve_once(listener, &path, &title).await?;
    loop {
        sleep(Duration::from_millis(400)).await;
        let status = client.call("status", json!({}), false).await?;
        if let Some((id, target)) = loan(&initial, &status, &url, &title)? {
            let (_, pin) = profile::identify(&InstalledCli, binary, &status, id, None).await?;
            let confirmed = client.call("status", json!({}), false).await?;
            ensure!(
                loan(&initial, &confirmed, &url, &title)? == Some((id, target)),
                "Browse setup tab changed. Close it and retry setup-browse"
            );
            ensure!(
                profile::identify(&InstalledCli, binary, &confirmed, id, None)
                    .await?
                    .1
                    == pin,
                "Browse pairing changed. Check the pairing and retry setup-browse"
            );
            return Ok(pin);
        }
    }
}

// A copy of the URL cannot fetch a second document with the random title.
async fn serve_once(listener: TcpListener, path: &str, title: &str) -> Result<()> {
    let (stream, _) = listener.accept().await?;
    let mut stream = BufReader::new(stream.take(8192));
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    ensure!(
        line == format!("GET {path} HTTP/1.1\r\n"),
        "Unexpected setup request. Retry setup-browse"
    );
    loop {
        line.clear();
        ensure!(
            stream.read_line(&mut line).await? > 0,
            "Invalid setup request"
        );
        if line == "\r\n" {
            break;
        }
    }
    let body = format!(
        "<!doctype html><title>{title}</title><h1>Verify Brave Default for Sky</h1>
        <p>Only continue if you ran setup-browse and this is your Brave Default profile.
        Click OpenCode Browse in the toolbar to lend this tab. Close it when setup ends.</p>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream
        .into_inner()
        .into_inner()
        .write_all(response.as_bytes())
        .await?;
    Ok(())
}

fn loan<'a>(
    initial: &Value,
    status: &'a Value,
    url: &str,
    title: &str,
) -> Result<Option<(&'a str, &'a str)>> {
    ensure!(
        field(&initial["relay"], "instanceId")? == field(&status["relay"], "instanceId")?,
        "Browse relay restarted. Close the setup tab and retry setup-browse"
    );
    let tabs = status["tabs"]
        .as_array()
        .context("Missing Browse targets")?;
    let mut matches = tabs
        .iter()
        .filter(|t| t["url"] == url || t["title"] == title);
    let Some(tab) = matches.next() else {
        return Ok(None);
    };
    let target = field(tab, "targetId")?;
    ensure!(
        matches.next().is_none()
            && tab["lent"] == true
            && tab["url"] == url
            && tab["title"] == title
            && !initial["tabs"]
                .as_array()
                .context("Missing initial Browse targets")?
                .iter()
                .any(|t| t["targetId"] == target),
        "Ambiguous or stale setup tab. Close the setup tabs and retry setup-browse"
    );
    Ok(Some((field(tab, "browser")?, target)))
}

#[cfg(target_os = "macos")]
#[test]
fn setup_prefers_the_registered_brave_channel_over_installed_stable() {
    let stable = PathBuf::from("/Applications/Brave Browser");
    let select = |id: &str| {
        let registered = (id.to_owned(), PathBuf::from("/Custom Location").join(id));
        macos_brave(Some(registered), Some(stable.clone())).unwrap()
    };
    for channel in [
        "com.brave.Browser.nightly",
        "com.brave.Browser.beta",
        "com.brave.Browser",
        "com.brave.Browser.dev",
        "com.brave.Browser.origin",
        "com.brave.Browser.origin.nightly",
    ] {
        assert_eq!(
            select(channel),
            PathBuf::from("/Custom Location").join(channel)
        );
    }
    for other in [
        "com.apple.Safari",
        "com.google.Chrome",
        "com.brave.Browser.helper",
    ] {
        assert_eq!(select(other), stable);
    }
    assert_eq!(macos_brave(None, Some(stable.clone())).unwrap(), stable);
    assert!(macos_brave(None, None).is_err());
}

#[test]
fn setup_only_accepts_one_fresh_loan_on_the_same_relay() {
    let before = json!({"relay":{"instanceId":"r"},"tabs":[{"targetId":"existing"}]});
    let tab =
        json!({"browser":"personal","targetId":"new","lent":true,"url":"marker","title":"nonce"});
    let mut status = before.clone();
    status["tabs"] = json!([tab]);
    assert_eq!(
        loan(&before, &status, "marker", "nonce").unwrap(),
        Some(("personal", "new"))
    );
    for change in [
        json!({"targetId":"existing"}),
        json!({"lent":false}),
        json!({"title":"copy"}),
        json!({"url":"other"}),
    ] {
        let mut bad = status.clone();
        bad["tabs"][0]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(loan(&before, &bad, "marker", "nonce").is_err());
    }
    status["tabs"] = json!([tab, tab]);
    assert!(loan(&before, &status, "marker", "nonce").is_err());
    status["tabs"] = json!([tab]);
    status["relay"]["instanceId"] = json!("next");
    assert!(loan(&before, &status, "marker", "nonce").is_err());
}

#[tokio::test]
async fn setup_page_can_only_be_fetched_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_once(listener, "/challenge", "nonce"));
    let mut browser = tokio::net::TcpStream::connect(address).await.unwrap();
    browser
        .write_all(b"GET /challenge HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    browser.read_to_string(&mut response).await.unwrap();
    server.await.unwrap().unwrap();
    assert!(response.contains("<title>nonce</title>"));
    assert!(response.contains("Cache-Control: no-store"));
    sky_cua_platform::test_support::after_close(|| std::net::TcpStream::connect(address).err());
}

#[tokio::test]
async fn cancelling_setup_cannot_interrupt_the_browser() {
    let launcher = std::env::temp_dir().join(format!("launcher-{}", Uuid::new_v4()));
    sky_cua_platform::test_support::write_executable(
        &launcher,
        r#"#!/usr/bin/env python3
import os, sys
assert sys.argv[1:] == ["--profile-directory=Default", "marker"]
assert os.getpgrp() == os.getpid()
"#,
    );
    let result = launch_brave(launcher.clone(), "marker")
        .unwrap()
        .wait()
        .await
        .unwrap();
    std::fs::remove_file(launcher).unwrap();
    assert!(
        result.success(),
        "launcher shares the setup terminal's process group"
    );
}
