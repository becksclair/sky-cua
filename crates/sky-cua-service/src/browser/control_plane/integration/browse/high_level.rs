use super::*;
use crate::browser::model_image::{PreparedBrowserCapture, prepare_browser_capture};
use base64::Engine;

const TARGET: BrowserTargetKind = BrowserTargetKind::UserChrome;

fn public_tab(row: &Value) -> Result<BrowserTab> {
    Ok(BrowserTab {
        tab_id: field(row, "id")?.into(),
        target: TARGET,
        title: row["title"].as_str().map(String::from),
        url: row["url"].as_str().map(String::from),
        active: false,
    })
}

async fn capture(
    session: &mut Session,
    tab: &Tab,
    include: bool,
) -> Result<PreparedBrowserCapture> {
    let image = session.screenshot(tab, &Value::Null).await?;
    let encoded = field(&image, "data")?.to_owned();
    let id = tab.id.clone();
    tokio::task::spawn_blocking(move || {
        let bytes = base64::engine::general_purpose::STANDARD.decode(&encoded)?;
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()?
            .into_dimensions()?;
        ensure!(
            width > 0 && height > 0 && width <= 8000 && height <= 8000,
            "Invalid Browse viewport"
        );
        Ok(prepare_browser_capture(
            &id,
            &encoded,
            width.into(),
            height.into(),
            include,
        ))
    })
    .await?
}

impl Adapter {
    async fn read(
        &self,
        session: &mut Session,
        group: &GroupId,
        params: &Value,
    ) -> Result<BrowserResponse> {
        let id = field(params, "tab_id")?;
        let tab = self
            .inventory(session)
            .await?
            .into_iter()
            .find(|t| t.id == id && !t.blocked)
            .context("Browse tab missing, busy or handed off")?;
        ensure!(
            self.bindings
                .lock()
                .await
                .get(id)
                .is_some_and(|b| b.group == *group && b.target.as_ref() == Some(&tab.target)),
            "Browse ownership or target changed"
        );
        let include = params["include_image_data"].as_bool().unwrap_or(true);
        if params["type"] == "screenshot" {
            let image = capture(session, &tab, include).await?;
            return Ok(BrowserResponse::Screenshot {
                response: BrowserScreenshotResponse {
                    target: TARGET,
                    tab_id: id.into(),
                    mime_type: image.mime_type,
                    data_base64: image.data_base64,
                    screenshot_path: image.screenshot_path,
                    width: Some(image.width),
                    height: Some(image.height),
                    diagnostics: image.diagnostics,
                },
            });
        }
        let observation = session.observe(&tab).await?;
        let semantic = observation.project(params);
        let response = if params["type"] == "snapshot" {
            BrowserResponse::Snapshot {
                response: BrowserSnapshotResponse {
                    target: TARGET,
                    tab_id: id.into(),
                    title: Some(tab.title.clone()),
                    url: Some(tab.url.clone()),
                    snapshot: Some(semantic),
                    diagnostics: vec![],
                },
            }
        } else {
            let image = capture(session, &tab, include).await?;
            ensure!(
                observation.matches(session, &tab).await?,
                "Page changed during capture. Observe again"
            );
            let generation = Uuid::new_v4().as_u64_pair().0;
            let appshot = AppShotEnvelope {
                appshot_id: observation.id.clone(),
                trigger: AppShotTrigger::Observe,
                captured_at: chrono::Utc::now(),
                consistency: AppShotConsistency::Stable,
                image: crate::browser::model_image::capture_content_ref(&image),
                action_snapshot: AppShotActionSnapshot {
                    snapshot_id: observation.id.clone(),
                    session_id: params["session_id"].as_str().map(String::from),
                    subject_generation: Some(generation),
                },
                coverage: AppShotCoverage {
                    pixels_complete: true,
                    semantics_complete: false,
                    secure_regions_redacted: false,
                    projection_truncated: semantic["textTruncated"] == true
                        || semantic["elements"]
                            .as_array()
                            .map(|nodes| nodes.len() as u64)
                            != semantic["elementCount"].as_u64(),
                    total_semantic_nodes: None,
                    projected_semantic_nodes: semantic["elements"]
                        .as_array()
                        .map(|a| a.len() as u64),
                },
                capture: AppShotCapture::Browser {
                    tab_id: id.into(),
                    url: tab.url.clone(),
                    title: Some(tab.title.clone()),
                    viewport: PixelSize {
                        width: image.width,
                        height: image.height,
                    },
                    document_generation: generation,
                    semantic_snapshot: semantic,
                    readiness: AppShotBrowserReadiness::default(),
                    capture_outcome: AppShotBrowserCaptureOutcome {
                        status: AppShotBrowserCaptureStatus::Complete,
                        retryable: false,
                        phase: None,
                        timeout_ms: None,
                    },
                },
                capability_profile_id: "opencode-browse".into(),
                observation: None,
                diagnostics: image.diagnostics,
            };
            BrowserResponse::AppShot {
                response: BrowserAppShotResponse {
                    appshot,
                    image_data_base64: image.data_base64,
                    image_mime_type: image.mime_type,
                },
            }
        };
        self.bindings
            .lock()
            .await
            .get_mut(id)
            .context("Browse tab released")?
            .observation = Some(observation);
        Ok(response)
    }

    async fn fresh_appshot(
        &self,
        group: &GroupId,
        id: &str,
        session_id: &str,
    ) -> Result<Box<AppShotEnvelope>> {
        let mut session = self.connect().await?;
        let params = json!({"type":"observe_app_shot","tab_id":id,"session_id":session_id,"include_image_data":false});
        let BrowserResponse::AppShot { response } = self.read(&mut session, group, &params).await?
        else {
            unreachable!("observation always returns an AppShot")
        };
        Ok(Box::new(response.appshot))
    }

    // A follow-up capture failure cannot undo an acknowledged navigation or open.
    async fn destination(
        &self,
        group: &GroupId,
        id: &str,
        session_id: &str,
    ) -> (Option<Box<AppShotEnvelope>>, Vec<DiagnosticEntry>) {
        match self.fresh_appshot(group, id, session_id).await {
            Ok(shot) => (Some(shot), vec![]),
            Err(error) => (
                None,
                vec![runtime_diagnostic(
                    "BrowseDestinationUnavailable",
                    &error.to_string(),
                )],
            ),
        }
    }

    pub(super) async fn high_level(
        &self,
        session: &mut Session,
        group: &GroupId,
        request: BrowserRequest,
        identity: BrowserSessionIdentity,
    ) -> Result<Value> {
        use BrowserRequest as R;
        let capability = match &request {
            R::ListTabs { .. } => "browser_list_tabs",
            R::Open { .. } => "browser_open",
            R::ClaimTab { .. } => "browser_claim_tab",
            R::Navigate { .. } => "browser_navigate",
            R::Snapshot { .. } => "browser_snapshot",
            R::Screenshot { .. } => "browser_screenshot",
            R::ObserveAppShot { .. } => "browser_appshot",
            R::Click { .. } | R::ClickElement { .. } => "browser_click",
            R::TypeText { .. } | R::TypeTextElement { .. } => "browser_type_text",
            R::PressKey { .. } => "browser_press_key",
            R::Scroll { .. } => "browser_scroll",
            R::MoveMouse { .. } | R::Eval { .. } | R::Status => {
                bail!("Unsupported Browse operation")
            }
        };
        ensure!(
            available(&session.client, &MATRIX["mcp"][capability]),
            "Browse capability unavailable: {capability}"
        );
        let mut params = serde_json::to_value(&request)?;
        params["session_id"] = json!(identity.session_id);
        let response = match request {
            R::ListTabs { target } => {
                let mut tabs = Vec::new();
                for command in ["list_tabs", "browser_user_open_tabs"] {
                    let list = self.run(session, group, &json!({"type":command})).await?;
                    for row in list.as_array().context("Malformed tab list")? {
                        tabs.push(public_tab(row)?);
                    }
                }
                BrowserResponse::ListTabs {
                    response: BrowserListTabsResponse {
                        target,
                        total: tabs.len(),
                        tabs,
                        diagnostics: vec![],
                    },
                }
            }
            R::Open { .. } => {
                params["type"] = json!("create_tab");
                let tab = public_tab(&self.run(session, group, &params).await?)?;
                let (destination_appshot, diagnostics) = self
                    .destination(group, &tab.tab_id, &identity.session_id)
                    .await;
                BrowserResponse::Open {
                    response: BrowserOpenResponse {
                        target: TARGET,
                        tab: Some(tab),
                        destination_appshot,
                        diagnostics,
                    },
                }
            }
            R::ClaimTab { .. } => {
                params["type"] = json!("browser_user_claim_tab");
                let tab = public_tab(&self.run(session, group, &params).await?)?;
                BrowserResponse::ClaimTab {
                    response: BrowserClaimTabResponse {
                        target: TARGET,
                        tab: Some(tab),
                        diagnostics: vec![],
                    },
                }
            }
            R::Navigate { tab_id, url, .. } => {
                params["type"] = json!("navigate_tab_url");
                self.run(session, group, &params).await?;
                let (destination_appshot, diagnostics) =
                    self.destination(group, &tab_id, &identity.session_id).await;
                BrowserResponse::Navigate {
                    response: BrowserNavigateResponse {
                        target: TARGET,
                        tab_id,
                        url,
                        destination_appshot,
                        diagnostics,
                    },
                }
            }
            R::ObserveAppShot {
                capture_timeout_ms, ..
            } => tokio::time::timeout(
                Duration::from_millis(capture_timeout_ms.unwrap_or(15000)),
                self.read(session, group, &params),
            )
            .await
            .context("Browse capture deadline exceeded")??,
            R::Snapshot { .. } | R::Screenshot { .. } => self.read(session, group, &params).await?,
            action => {
                let tab_id = field(&params, "tab_id")?.to_owned();
                let kind = match &action {
                    R::Click { .. } => "cua_click",
                    R::ClickElement { element_ref, .. } => {
                        params["node_id"] = json!(element_ref);
                        "dom_cua_click"
                    }
                    R::TypeText { .. } => "cua_type",
                    R::TypeTextElement { element_ref, .. } => {
                        params["node_id"] = json!(element_ref);
                        "dom_cua_type"
                    }
                    R::PressKey { key, .. } => {
                        params["keys"] = json!([key]);
                        "cua_keypress"
                    }
                    R::Scroll {
                        delta_x, delta_y, ..
                    } => {
                        params["scrollX"] = json!(delta_x);
                        params["scrollY"] = json!(delta_y);
                        "browser_scroll"
                    }
                    _ => unreachable!(),
                };
                params["type"] = json!(kind);
                let rejection = if !params["appshot_id"].is_string() {
                    Some(AppShotRejectionReason::Missing)
                } else {
                    match self.run(session, group, &params).await {
                        Ok(_) => None,
                        Err(error) if error.is::<page::StaleObservation>() => {
                            Some(AppShotRejectionReason::Stale)
                        }
                        Err(error) => return Err(error),
                    }
                };
                if let Some(reason) = rejection {
                    return Ok(serde_json::to_value(BrowserResponse::AppShotRequired {
                        rejection: AppShotRequired {
                            code: "AppShotRequired".into(),
                            reason,
                            message: "Inspect the fresh Browse AppShot before continuing.".into(),
                            fresh_appshot: self
                                .fresh_appshot(group, &tab_id, &identity.session_id)
                                .await?,
                        },
                    })?);
                }
                let response = BrowserActionResponse {
                    target: TARGET,
                    tab_id,
                    action: kind.into(),
                    diagnostics: vec![],
                };
                match action {
                    R::Click { .. } | R::ClickElement { .. } => BrowserResponse::Click { response },
                    R::TypeText { .. } | R::TypeTextElement { .. } => {
                        BrowserResponse::TypeText { response }
                    }
                    R::PressKey { .. } => BrowserResponse::PressKey { response },
                    _ => BrowserResponse::Scroll { response },
                }
            }
        };
        Ok(serde_json::to_value(response)?)
    }
}
