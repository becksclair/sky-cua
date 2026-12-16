use super::{BrowserInstanceId, Principal, TabKey};
use std::time::Duration;
#[tokio::test]
async fn production_runtime_constructor_shape_recovers_only_suspended_hints() {
    use std::{
        collections::BTreeSet,
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::integration::BrowserControlRuntime;
    use super::{BrowserInstanceId, GroupAdmission, GroupId, LeaseState, Principal, TabKey};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir()
        .join(format!("sky-cua-runtime-recovery-{nonce}"))
        .join(super::persistence::RECOVERY_JOURNAL_FILE);
    let owner = Principal::new("owner", 1000);
    let browser = BrowserInstanceId::from("browser-a");
    let group_id = GroupId::from("group-a");
    let tab = TabKey::new(browser.clone(), "tab-a");

    let first = BrowserControlRuntime::new_with_recovery_path(path.clone());
    first
        .control
        .create_group(group_id.clone(), browser.clone(), owner.clone(), 0)
        .await;
    let active = first
        .control
        .add_member(group_id.clone(), owner.clone(), tab.clone())
        .await
        .unwrap();
    first.control.flush_persistence();

    let restarted = BrowserControlRuntime::new_with_recovery_path(path.clone());
    let recovered = restarted.control.group(group_id.clone()).await.unwrap();
    assert_eq!(recovered.admission, GroupAdmission::Suspended);
    assert_eq!(recovered.lease.state, LeaseState::Suspended);
    assert_eq!(recovered.lease.fence, active.lease.fence + 1);
    assert_eq!(recovered.members, BTreeSet::from([tab.clone()]));
    assert!(
        restarted
            .control
            .snapshot()
            .await
            .recent_operations
            .is_empty()
    );
    restarted.initialize_ownership_indexes().await;
    assert_eq!(
        restarted.shared.tab_owners.lock().await.get(&tab),
        Some(&group_id)
    );
    restarted.control.flush_persistence();
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn mcp_disconnect_orders_cleanup_after_started_requests_and_rejects_late_requests() {
    use sky_cua_platform::model::{
        BrowserCallerKind, BrowserCallerProvenance, BrowserLogicalIdentity,
        BrowserOperationIdentity, BrowserProvenanceSource, BrowserRequest, BrowserRequestContext,
    };

    use super::integration::BrowserControlRuntime;
    use super::{GroupAdmission, GroupId, LeaseState, Principal};

    let runtime = BrowserControlRuntime::new();
    let connection_id = "mcp-disconnect-race";
    let principal = Principal::new("mcp-session:disconnect-race", 1000);
    let group_id = GroupId::from("mcp-disconnect-group");
    let browser = BrowserInstanceId::from("mcp-disconnect-browser");

    assert!(
        runtime
            .begin_mcp_request(connection_id, principal.clone())
            .await
    );
    runtime
        .control
        .create_group(group_id.clone(), browser, principal.clone(), 1)
        .await;
    runtime.mcp_client_disconnected(connection_id).await;
    let before_completion = runtime.control.group(group_id.clone()).await.unwrap();
    assert_eq!(before_completion.admission, GroupAdmission::Open);
    assert_eq!(before_completion.lease.state, LeaseState::Active);
    assert!(
        !runtime
            .begin_mcp_request(connection_id, principal.clone())
            .await
    );
    let rejected = runtime
        .high_level(
            BrowserRequest::ListTabs { target: None },
            BrowserRequestContext {
                provenance: BrowserCallerProvenance {
                    caller: BrowserCallerKind::DirectMcp,
                    source: BrowserProvenanceSource::InstallerDeclaration,
                    connection_id: connection_id.to_owned(),
                    declared_caller: None,
                    client_info: None,
                },
                logical_identity: BrowserLogicalIdentity {
                    session_id: "disconnect-race".to_owned(),
                    thread_id: None,
                    turn_id: Some("late-turn".to_owned()),
                },
                operation_identity: BrowserOperationIdentity {
                    operation_id: "late-operation".to_owned(),
                    request_id_fingerprint: "late-fingerprint".to_owned(),
                },
            },
        )
        .await
        .unwrap_err();
    assert_eq!(rejected.code, "BrowserClientDisconnected");

    runtime.end_mcp_request(connection_id).await;
    let after_completion = runtime.control.group(group_id).await.unwrap();
    assert!(matches!(
        after_completion.lease.state,
        LeaseState::OrphanedGrace { .. }
    ));
    assert!(
        !runtime
            .shared
            .connection_principals
            .lock()
            .await
            .contains_key(connection_id)
    );
}
#[tokio::test]
async fn one_connection_keeps_logical_session_groups_and_tab_ownership_isolated() {
    use super::integration::BrowserControlRuntime;

    let runtime = BrowserControlRuntime::new();
    let principal = Principal::new("codex:shared-connection", 1000);
    let browser = BrowserInstanceId("browser-logical".to_owned());
    let first = runtime
        .default_group(&principal, "session:first:thread:a", &browser)
        .await;
    let second = runtime
        .default_group(&principal, "session:second:thread:b", &browser)
        .await;
    assert_ne!(first.group_id, second.group_id);

    let tab = TabKey::new(browser, "91");
    runtime
        .control
        .add_member(first.group_id.clone(), principal.clone(), tab.clone())
        .await
        .unwrap();
    runtime
        .shared
        .tab_owners
        .lock()
        .await
        .insert(tab.clone(), first.group_id);
    let error = runtime
        .group_for_tab(&principal, &tab, Some(&second.group_id))
        .await
        .unwrap_err();
    assert_eq!(error.code, "BrowserOwnershipRejected");
}

#[tokio::test]
async fn released_owner_cleanup_waits_for_actual_release() {
    use super::integration::BrowserControlRuntime;
    use super::{GroupAdmission, GroupId, LeaseState};

    let runtime = BrowserControlRuntime::new();
    let principal = Principal::new("cleanup-principal", unsafe { libc::geteuid() });
    let group_id = GroupId::from("cleanup-group");
    let tab = TabKey::new("cleanup-browser", "cleanup-tab");
    runtime
        .control
        .create_group(
            group_id.clone(),
            tab.browser_instance_id.clone(),
            principal.clone(),
            0,
        )
        .await;
    let active = runtime
        .control
        .add_member(group_id.clone(), principal.clone(), tab.clone())
        .await
        .unwrap();
    runtime
        .shared
        .tab_owners
        .lock()
        .await
        .insert(tab.clone(), group_id.clone());

    for admission in [
        GroupAdmission::SettlementPending,
        GroupAdmission::ExpiryPending,
    ] {
        let mut pending = active.clone();
        pending.admission = admission;
        pending.lease.state = LeaseState::ExpiryPending;
        runtime
            .remove_released_group_ownership(&group_id, &pending)
            .await;
        assert_eq!(
            runtime.shared.tab_owners.lock().await.get(&tab),
            Some(&group_id)
        );
    }

    let released = runtime
        .control
        .end_group(group_id.clone(), principal)
        .await
        .unwrap();
    assert_eq!(released.admission, GroupAdmission::Released);
    runtime
        .remove_released_group_ownership(&group_id, &released)
        .await;
    assert!(!runtime.shared.tab_owners.lock().await.contains_key(&tab));
}

#[tokio::test]
async fn ownership_reconciliation_keeps_pending_and_drops_released_groups() {
    use super::integration::{BrowserControlRuntime, authoritative_tab_owners};
    use super::{GroupAdmission, GroupId, LeaseState};

    let runtime = BrowserControlRuntime::new();
    let principal = Principal::new("reconcile-principal", unsafe { libc::geteuid() });
    let pending_id = GroupId::from("reconcile-pending");
    let released_id = GroupId::from("reconcile-released");
    let pending_tab = TabKey::new("reconcile-browser", "pending");
    let released_tab = TabKey::new("reconcile-browser", "released");
    for (group_id, tab) in [
        (pending_id.clone(), pending_tab.clone()),
        (released_id.clone(), released_tab.clone()),
    ] {
        runtime
            .control
            .create_group(
                group_id.clone(),
                tab.browser_instance_id.clone(),
                principal.clone(),
                0,
            )
            .await;
        runtime
            .control
            .add_member(group_id, principal.clone(), tab)
            .await
            .unwrap();
    }
    runtime.control.disconnect(principal.clone(), 0).await;
    runtime
        .control
        .tick(super::lease::DISCONNECT_GRACE_MS)
        .await;
    let released_idle = runtime.control.group(pending_id.clone()).await.unwrap();
    assert!(matches!(released_idle.lease.state, LeaseState::Released));
    let released_lifecycle = runtime
        .control
        .end_group(released_id.clone(), principal)
        .await
        .unwrap();
    let mut settlement_pending = released_idle.clone();
    settlement_pending.group_id = GroupId::from("still-settlement-pending");
    settlement_pending.admission = GroupAdmission::SettlementPending;
    settlement_pending.lease.state = LeaseState::ExpiryPending;
    settlement_pending.members = [pending_tab.clone()].into_iter().collect();
    let mut expiry_pending = settlement_pending.clone();
    expiry_pending.group_id = GroupId::from("still-expiry-pending");
    expiry_pending.admission = GroupAdmission::ExpiryPending;
    expiry_pending.members = [released_tab.clone()].into_iter().collect();
    let owners = authoritative_tab_owners(vec![
        released_idle,
        released_lifecycle,
        settlement_pending.clone(),
        expiry_pending.clone(),
    ]);
    assert_eq!(owners.get(&pending_tab), Some(&settlement_pending.group_id));
    assert_eq!(owners.get(&released_tab), Some(&expiry_pending.group_id));

    let reservation_principal = Principal::new("reservation-principal", unsafe { libc::geteuid() });
    let reservation_group = GroupId::from("active-reservation");
    let reservation_tab = TabKey::new("reconcile-browser", "reserved-before-membership");
    runtime
        .control
        .create_group(
            reservation_group.clone(),
            reservation_tab.browser_instance_id.clone(),
            reservation_principal,
            1,
        )
        .await;
    runtime
        .shared
        .tab_owners
        .lock()
        .await
        .insert(reservation_tab.clone(), reservation_group.clone());

    runtime.reconcile_tab_owners().await;
    assert!(
        !runtime
            .shared
            .tab_owners
            .lock()
            .await
            .contains_key(&pending_tab)
    );
    assert!(
        !runtime
            .shared
            .tab_owners
            .lock()
            .await
            .contains_key(&released_tab)
    );
    assert_eq!(
        runtime.shared.tab_owners.lock().await.get(&reservation_tab),
        Some(&reservation_group)
    );
}

#[tokio::test(start_paused = true)]
async fn production_runtime_periodically_expires_leases_and_reconciles_owners() {
    use super::GroupId;
    use super::integration::BrowserControlRuntime;

    let runtime = BrowserControlRuntime::new();
    let principal = Principal::new("periodic-principal", unsafe { libc::geteuid() });
    let group_id = GroupId::from("periodic-group");
    let tab = TabKey::new("periodic-browser", "periodic-tab");
    runtime
        .control
        .create_group(
            group_id.clone(),
            tab.browser_instance_id.clone(),
            principal.clone(),
            0,
        )
        .await;
    runtime
        .control
        .add_member(group_id.clone(), principal, tab.clone())
        .await
        .unwrap();
    runtime.reconcile_tab_owners().await;
    assert!(runtime.shared.tab_owners.lock().await.contains_key(&tab));

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if runtime.control.group(group_id.clone()).await.is_err()
                && !runtime.shared.tab_owners.lock().await.contains_key(&tab)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("periodic lease tick released the idle group and reconciled ownership");
}

#[tokio::test]
async fn released_group_pruning_removes_scheduler_and_logical_group_indexes() {
    use super::GroupError;
    use super::integration::BrowserControlRuntime;

    let runtime = BrowserControlRuntime::new();
    let principal = Principal::new("pruned-default-owner", unsafe { libc::geteuid() });
    let browser = BrowserInstanceId::from("pruned-default-browser");
    let group = runtime
        .default_group(&principal, "session:pruned", &browser)
        .await;
    runtime
        .control
        .end_group(group.group_id.clone(), principal)
        .await
        .unwrap();

    runtime.prune_released_groups().await;

    assert_eq!(
        runtime.control.group(group.group_id.clone()).await,
        Err(GroupError::UnknownGroup)
    );
    assert!(!runtime.has_logical_group_index(&group.group_id).await);
}

#[tokio::test]
async fn closed_codex_connection_cleanup_reorphanes_a_late_group_renewal() {
    use super::LeaseState;
    use super::integration::BrowserControlRuntime;
    use crate::codex_browser_compat::{CodexBrowserBackend, CodexConnectionContext};

    let runtime = BrowserControlRuntime::new();
    let connection_id = "closed-renewal-race";
    let peer_uid = unsafe { libc::geteuid() };
    let connection = CodexConnectionContext {
        connection_id: connection_id.to_owned(),
        ingress: "test",
        peer_uid,
        codex_app_build_flavor: None,
        daemon_generation: runtime.daemon_generation(),
    };
    let (outbound, _outbound_rx) = crate::codex_browser_compat::CodexOutbound::channel();
    runtime
        .connection_opened(connection, outbound)
        .await
        .unwrap();
    let principal = Principal::new(format!("codex:{connection_id}"), peer_uid);
    runtime
        .register_principal_connection(connection_id, principal.clone())
        .await;
    let browser = BrowserInstanceId::from("closed-renewal-browser");
    let group = runtime
        .default_group(&principal, "session:closed-renewal", &browser)
        .await;

    runtime.connection_closed(connection_id).await;
    let orphaned = runtime.control.group(group.group_id.clone()).await.unwrap();
    assert!(matches!(
        orphaned.lease.state,
        LeaseState::OrphanedGrace { .. }
    ));

    let renewed_after_close = runtime
        .default_group(&principal, "session:closed-renewal", &browser)
        .await;
    assert_eq!(renewed_after_close.lease.state, LeaseState::Active);
    runtime
        .abort_closed_codex_request(connection_id, &principal)
        .await;

    let reorphaned = runtime.control.group(group.group_id).await.unwrap();
    assert!(matches!(
        reorphaned.lease.state,
        LeaseState::OrphanedGrace { .. }
    ));
}

#[tokio::test]
async fn normalized_session_principal_survives_reconnect_and_is_reference_counted() {
    use sky_cua_platform::model::{
        BrowserCallerKind, BrowserCallerProvenance, BrowserLogicalIdentity,
        BrowserOperationIdentity, BrowserProvenanceSource, BrowserRequestContext,
    };

    use super::LeaseState;
    use super::integration::{BrowserControlRuntime, principal_from_mcp};

    let context = |connection_id: &str, session_id: &str| BrowserRequestContext {
        provenance: BrowserCallerProvenance {
            caller: BrowserCallerKind::OpenCode,
            source: BrowserProvenanceSource::InstallerDeclaration,
            connection_id: connection_id.to_owned(),
            declared_caller: Some("opencode".to_owned()),
            client_info: None,
        },
        logical_identity: BrowserLogicalIdentity {
            session_id: session_id.to_owned(),
            thread_id: Some("thread-a".to_owned()),
            turn_id: None,
        },
        operation_identity: BrowserOperationIdentity {
            operation_id: format!("operation-{connection_id}"),
            request_id_fingerprint: format!("fingerprint-{connection_id}"),
        },
    };
    let first = context("connection-a", "session-a");
    let second = context("connection-b", "session-a");
    let different = context("connection-c", "session-b");
    let principal = principal_from_mcp(&first);
    assert_eq!(principal, principal_from_mcp(&second));
    assert_ne!(principal, principal_from_mcp(&different));

    let runtime = BrowserControlRuntime::new();
    runtime
        .register_principal_connection("connection-a", principal.clone())
        .await;
    runtime
        .register_principal_connection("connection-b", principal.clone())
        .await;
    let browser = BrowserInstanceId::from("reference-browser");
    let logical = "session:session-a:thread:thread-a";
    let group = runtime.default_group(&principal, logical, &browser).await;
    runtime.release_connection_principals("connection-a").await;
    assert_eq!(
        runtime
            .control
            .group(group.group_id.clone())
            .await
            .unwrap()
            .lease
            .state,
        LeaseState::Active
    );
    runtime.release_connection_principals("connection-b").await;
    assert!(matches!(
        runtime
            .control
            .group(group.group_id.clone())
            .await
            .unwrap()
            .lease
            .state,
        LeaseState::OrphanedGrace { .. }
    ));
    runtime
        .register_principal_connection("connection-c", principal.clone())
        .await;
    let resumed = runtime.default_group(&principal, logical, &browser).await;
    assert_eq!(resumed.lease.state, LeaseState::Active);
    assert_eq!(resumed.group_id, group.group_id);
}

#[tokio::test]
async fn caller_lanes_with_the_same_session_own_distinct_groups_on_one_browser() {
    use sky_cua_platform::model::{
        BrowserCallerKind, BrowserCallerProvenance, BrowserLogicalIdentity,
        BrowserOperationIdentity, BrowserProvenanceSource, BrowserRequestContext,
    };

    use super::integration::{BrowserControlRuntime, principal_from_mcp};

    let runtime = BrowserControlRuntime::new();
    let browser = BrowserInstanceId::from("shared-browser");
    let logical = "session:shared-session:thread:shared-thread";
    let callers = [
        BrowserCallerKind::CodexDesktop,
        BrowserCallerKind::Pi,
        BrowserCallerKind::OpenCode,
        BrowserCallerKind::DirectMcp,
    ];
    let mut principals = Vec::new();
    let mut groups = Vec::new();
    for (index, caller) in callers.into_iter().enumerate() {
        let connection_id = format!("connection-{index}");
        let context = BrowserRequestContext {
            provenance: BrowserCallerProvenance {
                caller,
                source: BrowserProvenanceSource::InstallerDeclaration,
                connection_id: connection_id.clone(),
                declared_caller: None,
                client_info: None,
            },
            logical_identity: BrowserLogicalIdentity {
                session_id: "shared-session".to_owned(),
                thread_id: Some("shared-thread".to_owned()),
                turn_id: None,
            },
            operation_identity: BrowserOperationIdentity {
                operation_id: format!("operation-{index}"),
                request_id_fingerprint: format!("fingerprint-{index}"),
            },
        };
        let principal = principal_from_mcp(&context);
        groups.push(
            runtime
                .default_group(&principal, logical, &browser)
                .await
                .group_id,
        );
        principals.push(principal.id);
    }

    principals.sort();
    principals.dedup();
    groups.sort();
    groups.dedup();
    assert_eq!(principals.len(), callers.len());
    assert_eq!(groups.len(), callers.len());
}
