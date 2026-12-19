//! Per-aspect announce handlers (`lxmf.delivery`, `lxmf.propagation`).
//! Cross-cutting announce work (history, crypto cache, contact-name refresh)
//! still runs in the poll loop.
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use ratspeak_api::network::{NodeState, PropagationNode};
use rns_identity::destination::Destination;
use rns_runtime::lifecycle::ShutdownSignal;
use rns_runtime::reticulum::{AnnounceSubscription, ReticulumHandle};
use rns_transport::messages::{AnnounceHandlerEvent, PathTableRpcEntry};

use crate::db;
use crate::state::AppState;
use ratspeak_common::{LXMF_DELIVERY_APP_NAME, LXMF_PROPAGATION_APP_NAME};

const HANDLER_CHANNEL_CAP: usize = 64;
const REGISTER_ATTEMPTS: u32 = 3;
const REGISTER_RETRY_DELAY: Duration = Duration::from_millis(500);
const LXST_TELEPHONY_ASPECT: &str = "lxst.telephony";

/// Register the lxmf.delivery handler and spawn the per-event processor.
pub async fn spawn_lxmf_delivery_handler(
    state: Arc<AppState>,
    rns_handle: &ReticulumHandle,
    shutdown: ShutdownSignal,
) {
    let Some(mut subscription) = subscribe_with_retry(rns_handle, LXMF_DELIVERY_APP_NAME).await
    else {
        return;
    };

    ratspeak_common::session::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.wait() => break,
                ev = subscription.recv() => match ev {
                    Some(event) => {
                        process_delivery_announce(&state, event).await;
                    }
                    None => break,
                },
            }
        }
        close_subscription(&mut subscription, LXMF_DELIVERY_APP_NAME).await;
    });
}

/// Register the lxmf.propagation handler and spawn the per-event processor.
pub async fn spawn_lxmf_propagation_handler(
    state: Arc<AppState>,
    rns_handle: &ReticulumHandle,
    shutdown: ShutdownSignal,
) {
    let Some(mut subscription) = subscribe_with_retry(rns_handle, LXMF_PROPAGATION_APP_NAME).await
    else {
        return;
    };

    ratspeak_common::session::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.wait() => break,
                ev = subscription.recv() => match ev {
                    Some(event) => {
                        process_propagation_announce(&state, event).await;
                    }
                    None => break,
                },
            }
        }
        close_subscription(&mut subscription, LXMF_PROPAGATION_APP_NAME).await;
    });
}

/// Register the lxst.telephony handler and map announces onto their associated
/// LXMF peer rows. This keeps the visible peers list service-aware without
/// inserting standalone NomadNet or propagation-node destinations.
pub async fn spawn_lxst_telephony_handler(
    state: Arc<AppState>,
    rns_handle: &ReticulumHandle,
    shutdown: ShutdownSignal,
) {
    let Some(mut subscription) = subscribe_with_retry(rns_handle, LXST_TELEPHONY_ASPECT).await
    else {
        return;
    };

    ratspeak_common::session::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.wait() => break,
                ev = subscription.recv() => match ev {
                    Some(event) => {
                        process_lxst_telephony_announce(&state, event).await;
                    }
                    None => break,
                },
            }
        }
        close_subscription(&mut subscription, LXST_TELEPHONY_ASPECT).await;
    });
}

/// Install one exact owned announce subscription, retrying transient startup
/// failures without ever taking aspect-wide deregistration authority.
async fn subscribe_with_retry(
    rns_handle: &ReticulumHandle,
    aspect: &'static str,
) -> Option<AnnounceSubscription> {
    for attempt in 0..REGISTER_ATTEMPTS {
        match rns_handle
            .subscribe_announces_with_capacity(Some(aspect.to_string()), true, HANDLER_CHANNEL_CAP)
            .await
        {
            Ok(subscription) => {
                tracing::debug!(aspect, "announce subscription registered");
                return Some(subscription);
            }
            Err(_) => {
                tracing::warn!(
                    aspect,
                    attempt = attempt + 1,
                    reason = "registration_failed",
                    "announce subscription registration failed; retrying"
                );
                tokio::time::sleep(REGISTER_RETRY_DELAY).await;
            }
        }
    }
    tracing::error!(
        aspect,
        "announce subscription registration: giving up after retries — aspect-driven updates disabled for this session"
    );
    None
}

async fn close_subscription(subscription: &mut AnnounceSubscription, aspect: &'static str) {
    let dropped_events = subscription.dropped_events();
    if dropped_events > 0 {
        tracing::warn!(
            aspect,
            dropped_events,
            "announce subscription omitted events under backpressure"
        );
    }
    if subscription.close().await.is_err() {
        tracing::warn!(
            aspect,
            reason = "close_failed",
            "failed to close announce subscription"
        );
    }
}

/// `lxmf.delivery` per-event processing: activity tracking + peer batch emit.
async fn process_delivery_announce(state: &Arc<AppState>, event: AnnounceHandlerEvent) {
    // Pending-blackhole sweep: the announce already carries an identity hash
    // recovered from the validated payload, so we can escalate any queued
    // network-block requests for this dest immediately. No-op when nothing is
    // queued for this dest hash.
    if let Some(id_hash) = event.identity_hash {
        crate::blackhole::escalate_pending_if_present(state, event.destination_hash, id_hash).await;
    }

    let hash_hex = hex::encode(event.destination_hash);
    let display_name = event
        .app_data
        .as_ref()
        .map(|d| crate::extract_display_name(d))
        .filter(|s| !s.is_empty());
    let status = event
        .app_data
        .as_deref()
        .and_then(crate::lxmf::ratspeak_status_from_app_data);

    let lxmf_compression_support = event
        .app_data
        .as_deref()
        .and_then(crate::lxmf::lxmf_compression_support_db_value_from_app_data)
        .map(str::to_string);

    // Reticulum remembered the announced ratchet before this event; ask it
    // first, so a send that sees the identity also sees the ratchet.
    let ratchet_answers = crate::recall_ratchets(state, vec![event.destination_hash]).await;

    // The announce payload is already validated by Reticulum. Mutate all
    // related in-memory state in one short manager critical section, then
    // persist its immutable delta through the serialized writer.
    let (identity_changed, router_changed) = state
        .lxmf
        .lock()
        .ok()
        .and_then(|mut lxmf| {
            lxmf.as_mut().map(|mgr| {
                mgr.note_ratchet_answers(&ratchet_answers);
                let identity_changed = event
                    .public_key
                    .as_ref()
                    .is_some_and(|public_key| mgr.update_remote_identity(&hash_hex, public_key));
                let router_changed = event.app_data.as_deref().is_some_and(|bytes| {
                    mgr.update_lxmf_announce_app_data(
                        event.destination_hash,
                        rns_identity::name_hash::name_hash(LXMF_DELIVERY_APP_NAME),
                        Some(bytes),
                    )
                });
                (identity_changed, router_changed)
            })
        })
        .unwrap_or((false, false));
    if identity_changed || router_changed {
        crate::lxmf_persistence::schedule_announce_persistence(state, router_changed);
    }

    let iface = refresh_lxmf_route_cache_and_lookup_iface(state, event.destination_hash).await;
    record_direct_signal(state, &event, &hash_hex, iface.as_deref()).await;

    // Heard is enough to try a waiting message again; a route may follow the attempt.
    state.wake_waiting(crate::lxmf::WakeEvent::Heard(event.destination_hash));
    let triggered = match state.lxmf.lock() {
        Ok(mut lxmf) => lxmf
            .as_mut()
            .filter(|mgr| mgr.has_live_direct_route(event.destination_hash, now_f64()))
            .map_or(0, |mgr| {
                mgr.router
                    .trigger_outbound_for_delivery_announce(event.destination_hash)
            }),
        Err(_) => 0,
    };
    if triggered > 0 {
        state.lxmf_notify.notify_one();
    }

    let mut services = vec![db::PEER_SERVICE_LXMF_DELIVERY.to_string()];
    if let Some(bytes) = event.app_data.as_deref() {
        services.extend(
            crate::lxmf::ratspeak_capability_services_from_app_data(bytes)
                .into_iter()
                .map(str::to_string),
        );
    }
    let update = db::IdentityActivityUpdate {
        dest_hash: hash_hex.clone(),
        timestamp: now_f64(),
        display_name,
        status,
        last_interface: iface,
        identity_hash: event.identity_hash.map(hex::encode),
        services,
        clear_ratspeak_services: true,
        lxmf_compression_support,
        announce_emitted: Some(event.emitted),
    };
    let owner = crate::helpers::session_identity_id(state);
    if should_touch_peer_activity(&event) {
        db::spawn_db(state.db.clone(), move |p| {
            db::touch_identity_activity_updates(&p, &owner, &[update]);
        })
        .await
        .expect("db task panicked");
    } else {
        // Name and status travel in path responses too: hubs answer from
        // their cache while they rate-limit rebroadcasts of the announce.
        let applied = db::spawn_db(state.db.clone(), move |p| {
            db::apply_path_response_app_data(&p, &owner, &update)
        })
        .await
        .unwrap_or(false);
        tracing::debug!(
            dest = %crate::short_id(&hash_hex),
            applied,
            "lxmf.delivery path response refreshed route data without touching peer last_seen"
        );
    }

    let pool = state.db.clone();
    let hashes = vec![hash_hex];
    let identity_id = crate::helpers::active_identity_id(state);
    let resolved = db::spawn_db(pool, move |p| {
        db::get_peers_by_hashes(&p, &hashes, &identity_id)
    })
    .await
    .unwrap_or_default();
    crate::emit_peers_batch(state, &resolved);
}

/// `lxst.telephony` announces carry an identity-level voice destination. The
/// Peers UI is LXMF-address centric, so mirror NomadNet's classification
/// approach and derive the associated `lxmf.delivery` hash from the announced
/// identity.
async fn process_lxst_telephony_announce(state: &Arc<AppState>, event: AnnounceHandlerEvent) {
    let identity_hash = event.identity_hash.or_else(|| {
        event
            .public_key
            .map(|public_key| rns_crypto::sha::truncated_hash(&public_key))
    });
    let Some(identity_hash) = identity_hash else {
        tracing::debug!(
            dest = %crate::short_id(&hex::encode(event.destination_hash)),
            "lxst.telephony announce dropped: no identity hash"
        );
        return;
    };

    let lxmf_dest =
        Destination::hash_from_name_and_identity(LXMF_DELIVERY_APP_NAME, Some(&identity_hash));
    let lxmf_dest_hex = hex::encode(lxmf_dest);
    let identity_hash_hex = hex::encode(identity_hash);
    let iface = refresh_lxmf_route_cache_and_lookup_iface(state, event.destination_hash).await;
    if should_touch_peer_activity(&event) {
        let activity = vec![(lxmf_dest_hex.clone(), now_f64(), None, iface)];

        let pool = state.db.clone();
        let identity_hash_for_db = identity_hash_hex.clone();
        let owner = crate::helpers::session_identity_id(state);
        db::spawn_db(pool, move |p| {
            db::touch_identity_activity_for_service(
                &p,
                &owner,
                &activity,
                Some(&identity_hash_for_db),
                db::PEER_SERVICE_LXST_TELEPHONY,
            );
        })
        .await
        .expect("db task panicked");
    } else {
        tracing::debug!(
            dest = %crate::short_id(&hex::encode(event.destination_hash)),
            lxmf_dest = %crate::short_id(&lxmf_dest_hex),
            "lxst.telephony path response refreshed route data without touching peer last_seen"
        );
    }

    let pool = state.db.clone();
    let hashes = vec![lxmf_dest_hex];
    let identity_id = crate::helpers::active_identity_id(state);
    let resolved = db::spawn_db(pool, move |p| {
        db::get_peers_by_hashes(&p, &hashes, &identity_id)
    })
    .await
    .unwrap_or_default();
    crate::emit_peers_batch(state, &resolved);
}

/// `lxmf.propagation` per-event processing. Drop on parse failure
/// (matches Python `LXMF.py`); preserve static badge + region when
/// upgrading an existing static-bundle entry.
async fn process_propagation_announce(state: &Arc<AppState>, event: AnnounceHandlerEvent) {
    use std::sync::atomic::Ordering;

    let hash_hex = hex::encode(event.destination_hash);
    let timestamp = now_f64();

    let pn = match event.app_data.as_ref() {
        None => {
            state.pn_parse_failures.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                dest = %crate::short_id(&hash_hex),
                reason = "no_app_data",
                "lxmf.propagation announce dropped: no app_data"
            );
            return;
        }
        Some(bytes) => match lxmf_core::handlers::parse_pn_announce_data(bytes) {
            Some(p) => p,
            None => {
                state.pn_parse_failures.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    dest = %crate::short_id(&hash_hex),
                    reason = "parse_failed",
                    app_data_len = bytes.len(),
                    "lxmf.propagation announce dropped: app_data did not parse as PN format"
                );
                return;
            }
        },
    };

    let (identity_changed, router_changed) = state
        .lxmf
        .lock()
        .ok()
        .and_then(|mut lxmf| {
            lxmf.as_mut().map(|mgr| {
                let identity_changed = event
                    .public_key
                    .as_ref()
                    .is_some_and(|public_key| mgr.update_remote_identity(&hash_hex, public_key));
                let router_changed = mgr.update_lxmf_announce_app_data(
                    event.destination_hash,
                    rns_identity::name_hash::name_hash(LXMF_PROPAGATION_APP_NAME),
                    event.app_data.as_deref(),
                );
                // A hosted inbox peers as `received_announce` does while propagation is on.
                if mgr.router.config.propagation_enabled
                    && let (Some(peering), Some(app_data)) =
                        (mgr.peering.as_mut(), event.app_data.as_deref())
                {
                    peering.on_propagation_announce(
                        &mut mgr.router,
                        lxmf_core::propagation_peering::PropagationAnnounce {
                            destination_hash: event.destination_hash,
                            public_key: event.public_key.as_ref(),
                            app_data,
                            hops: event.hops,
                            is_path_response: event.is_path_response,
                        },
                    );
                }
                (identity_changed, router_changed)
            })
        })
        .unwrap_or((false, false));
    // Link requests to the node recall the link cost this announce carries.
    refresh_lxmf_route_cache_and_lookup_iface(state, event.destination_hash).await;
    if identity_changed || router_changed {
        crate::lxmf_persistence::schedule_announce_persistence(state, router_changed);
    }

    let inserted = if let (Some(app_data), Ok(mut registry)) = (
        event.app_data.as_deref(),
        state.discovered_propagation_nodes.lock(),
    ) {
        crate::propagation::insert_heard_node(
            &mut registry,
            event.destination_hash,
            &pn,
            app_data,
            Some(event.hops),
            timestamp,
        );
        true
    } else {
        false
    };

    if inserted {
        if let Some(app_data) = event.app_data.clone() {
            let heard = db::HeardPropagationNode {
                dest_hash: hash_hex.clone(),
                app_data,
                hops: Some(event.hops),
                last_seen: timestamp,
            };
            let owner = crate::helpers::session_identity_id(state);
            let _ = db::spawn_db(state.db.clone(), move |p| {
                db::save_propagation_node(&p, &owner, &heard)
            })
            .await;
        }
        crate::propagation::mark_relay_path_success(state, event.destination_hash);
        state.trim_propagation_nodes();
        crate::propagation::maybe_reselect_on_announce(state).await;
        // The engine takes it as the Offline Inbox being reachable when this is the node in use.
        state.wake_waiting(crate::lxmf::WakeEvent::Heard(event.destination_hash));
        let triggered = match (event.app_data.as_deref(), state.lxmf.lock()) {
            (Some(app_data), Ok(mut lxmf)) => lxmf.as_mut().map_or(0, |mgr| {
                mgr.router.trigger_outbound_for_propagation_node_announce(
                    event.destination_hash,
                    app_data,
                )
            }),
            _ => 0,
        };
        if triggered > 0 {
            state.lxmf_notify.notify_one();
        }
    }
}

async fn refresh_lxmf_route_cache_and_lookup_iface(
    state: &Arc<AppState>,
    dest: [u8; 16],
) -> Option<String> {
    let tx = {
        let rns = state.rns.read().ok()?;
        rns.as_ref().map(|mgr| mgr.handle.transport_tx.clone())?
    };
    // Most announces on a busy network refresh a route already known; the
    // stats poll folds its new times, so only a new or moved route reads the
    // whole table here.
    if let Some(iface) = unmoved_route_interface(state, &tx, dest).await {
        return (!iface.is_empty()).then_some(iface);
    }
    let entries = crate::transport_observation::local_path_table(&tx).await?;
    refresh_lxmf_route_cache_from_path_table(state, &entries);
    entries.iter().find(|e| e.hash == dest).and_then(|e| {
        if e.interface.is_empty() {
            None
        } else {
            Some(e.interface.clone())
        }
    })
}

/// The interface of the live route to `dest` known here, when Reticulum's
/// still leaves through the same interface in as many hops.
async fn unmoved_route_interface(
    state: &AppState,
    tx: &tokio::sync::mpsc::Sender<rns_transport::messages::TransportMessage>,
    dest: [u8; 16],
) -> Option<String> {
    let (interface_id, hops, interface) = {
        let lxmf = state.lxmf.lock().ok()?;
        let entry = lxmf.as_ref()?.route_entry(&dest)?;
        (entry.expires > now_f64())
            .then(|| (entry.interface_id, entry.hops, entry.interface.clone()))?
    };
    let (now_interface, now_hops) = tokio::join!(
        crate::transport_observation::path_interface_id(tx, dest),
        crate::transport_observation::path_hops(tx, dest),
    );
    (now_interface == Some(interface_id) && now_hops == Some(hops)).then_some(interface)
}

/// A peer heard straight from its own radio packet keeps that packet's RSSI
/// and SNR; any other arrival (relayed, or a link without readings) clears it.
async fn record_direct_signal(
    state: &Arc<AppState>,
    event: &AnnounceHandlerEvent,
    hash_hex: &str,
    iface: Option<&str>,
) {
    let reading = if event.hops <= 1 {
        let tx = state
            .rns
            .read()
            .ok()
            .and_then(|rns| rns.as_ref().map(|mgr| mgr.handle.transport_tx.clone()));
        match tx {
            Some(tx) => {
                crate::transport_observation::packet_signal(&tx, event.announce_packet_hash).await
            }
            None => None,
        }
    } else {
        None
    };
    state.record_peer_signal(
        hash_hex,
        reading.map(|(rssi, snr)| crate::state::PeerSignal {
            rssi,
            snr,
            at: now_f64(),
            interface: iface.unwrap_or_default().to_string(),
        }),
    );
}

fn refresh_lxmf_route_cache_from_path_table(state: &Arc<AppState>, entries: &[PathTableRpcEntry]) {
    crate::publish_route_fold(state, entries);
}

fn now_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn should_touch_peer_activity(event: &AnnounceHandlerEvent) -> bool {
    !event.is_path_response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_subscription_aspects_are_complete_and_distinct() {
        let aspects = [
            LXMF_DELIVERY_APP_NAME,
            LXMF_PROPAGATION_APP_NAME,
            LXST_TELEPHONY_ASPECT,
        ];
        assert_eq!(aspects.len(), 3);
        assert_ne!(aspects[0], aspects[1]);
        assert_ne!(aspects[0], aspects[2]);
        assert_ne!(aspects[1], aspects[2]);
    }

    fn event_with_path_response(is_path_response: bool) -> AnnounceHandlerEvent {
        AnnounceHandlerEvent {
            destination_hash: [0x11; 16],
            identity_hash: Some([0x22; 16]),
            announce_packet_hash: [0x33; 32],
            is_path_response,
            hops: 10,
            app_data: None,
            public_key: None,
            ratchet: None,
            name_hash: [0x44; 10],
            emitted: 1_000,
        }
    }

    #[test]
    fn path_responses_do_not_touch_peer_activity() {
        assert!(!should_touch_peer_activity(&event_with_path_response(true)));
        assert!(should_touch_peer_activity(&event_with_path_response(false)));
    }

    #[tokio::test]
    async fn propagation_announces_refresh_a_node_and_keep_its_history() {
        use ratspeak_api::network::{RelayPathStatus, RelayTransaction};

        let temp = tempfile::TempDir::new().unwrap();
        crate::lxmf::initialize_storage_namespace(temp.path()).unwrap();
        let pool = r2d2::Pool::builder()
            .max_size(2)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        db::init_schema(&pool).unwrap();
        let state = Arc::new(AppState::new(
            crate::config::DashboardConfig::new(temp.path().to_path_buf()),
            pool,
            Arc::new(ratspeak_common::NoopEmitter),
        ));
        let hash = [0x5a; 16];
        let hash_hex = hex::encode(hash);
        state.discovered_propagation_nodes.lock().unwrap().insert(
            hash_hex.clone(),
            PropagationNode {
                hash: hash_hex.clone(),
                display_name: "Field relay".into(),
                transaction_status: RelayTransaction::SyncOk,
                last_sync_success: Some(10.0),
                last_deposit_success: Some(9.0),
                ..PropagationNode::default()
            },
        );
        let app_data = lxmf_core::handlers::get_propagation_node_app_data(
            &lxmf_core::handlers::PropagationNodeAnnounceData {
                legacy: false,
                timebase: 0,
                node_state: true,
                transfer_limit: lxmf_core::handlers::PnLimit::Float(256.75),
                sync_limit: 1024u64.into(),
                stamp_cost: 16.25,
                stamp_flex: 3.0,
                peering_cost: 18.0,
                version: Some("1.3.2".into()),
                impl_name: Some("lxmd".into()),
                metadata: Default::default(),
            },
        );

        process_propagation_announce(
            &state,
            AnnounceHandlerEvent {
                destination_hash: hash,
                hops: 2,
                app_data: Some(app_data),
                ..event_with_path_response(false)
            },
        )
        .await;

        let node = state.discovered_propagation_nodes.lock().unwrap()[&hash_hex].clone();
        assert_eq!(
            (node.hops, node.stamp_cost, node.transfer_limit_kb),
            (Some(2), Some(17), Some(256))
        );
        assert_eq!(
            (
                node.advertised_stamp_cost,
                node.advertised_transfer_limit_kb
            ),
            (Some(16.25), Some(256.75))
        );
        assert_eq!(node.node_state, NodeState::Enabled);
        assert!(node.last_seen > 0.0);
        assert_eq!(node.path_status, RelayPathStatus::Reachable);
        assert_eq!(node.transaction_status, RelayTransaction::SyncOk);
        assert_eq!(
            (node.last_sync_success, node.last_deposit_success),
            (Some(10.0), Some(9.0))
        );
        assert_eq!(node.display_name, "Field relay");
    }

    #[tokio::test]
    async fn a_newer_path_response_names_a_peer_without_hearing_it() {
        let pool = r2d2::Pool::builder()
            .max_size(1)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        db::init_schema(&pool).unwrap();
        let state = state_on(&pool);
        let me = "ab".repeat(16);
        db::try_save_identity(&pool, &me, &"cd".repeat(16), "Me", "Me").unwrap();
        db::set_active_identity(&pool, &me).unwrap();
        let peer = [0x5c; 16];
        let peer_hex = hex::encode(peer);
        let app_data = |name: &str, status: &str| {
            crate::lxmf::get_ratspeak_announce_app_data(Some(name), None, Some(status), true)
        };
        let announce = |path_response, emitted, name: &str, status: &str| AnnounceHandlerEvent {
            destination_hash: peer,
            app_data: Some(app_data(name, status)),
            emitted,
            ..event_with_path_response(path_response)
        };
        let stored = |pool: &db::DbPool| {
            pool.get()
                .unwrap()
                .query_row(
                    "SELECT display_name, status, last_seen, announce_count
                     FROM identity_activity WHERE identity_id = ?1 AND dest_hash = ?2",
                    [&me, &peer_hex],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, f64>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .unwrap()
        };

        // First contact by path response: named, dated at emission, not heard.
        process_delivery_announce(&state, announce(true, 2_000, "Ruby", "")).await;
        assert_eq!(stored(&pool), ("Ruby".into(), "".into(), 2_000.0, 0));

        process_delivery_announce(&state, announce(false, 3_000, "Ruby", "at work")).await;
        let (_, _, heard_at, count) = stored(&pool);
        assert!(heard_at > 3_000.0);
        assert_eq!(count, 1);

        // An older cached announce cannot roll the status back.
        process_delivery_announce(&state, announce(true, 2_500, "Ruby", "")).await;
        assert_eq!(stored(&pool).1, "at work");

        // A newer one updates name and status, but not the hearing.
        process_delivery_announce(&state, announce(true, 4_000, "Ruby R", "home")).await;
        assert_eq!(stored(&pool), ("Ruby R".into(), "home".into(), heard_at, 1));
    }

    #[tokio::test]
    async fn a_recipient_or_an_inbox_node_heard_is_a_wake_signal() {
        use crate::lxmf::{WakeEvent, WakeSignals};
        let pool = r2d2::Pool::builder()
            .max_size(1)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        db::init_schema(&pool).unwrap();
        let state = state_on(&pool);
        state
            .lxmf_keep_trying
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let signal = |hash| {
            let mut signals = WakeSignals::default();
            signals.raise(WakeEvent::Heard(hash));
            signals
        };

        // No route is known and no interface changed: being heard is enough.
        let recipient = [0x71; 16];
        process_delivery_announce(
            &state,
            AnnounceHandlerEvent {
                destination_hash: recipient,
                ..event_with_path_response(false)
            },
        )
        .await;
        assert_eq!(state.take_wake_signals(), signal(recipient));

        let node = [0x72; 16];
        process_propagation_announce(
            &state,
            AnnounceHandlerEvent {
                destination_hash: node,
                hops: 2,
                app_data: Some(inbox_app_data("Home inbox")),
                ..event_with_path_response(false)
            },
        )
        .await;
        assert_eq!(state.take_wake_signals(), signal(node));
    }

    // A known live route Reticulum still holds unchanged answers from the cache;
    // anything else falls back to reading the path table.
    #[tokio::test]
    async fn only_an_unmoved_live_route_skips_the_path_table() {
        use rns_transport::messages::{TransportMessage, TransportQuery, TransportQueryResponse};
        use std::sync::atomic::{AtomicI64, Ordering};

        let pool = r2d2::Pool::builder()
            .max_size(1)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        db::init_schema(&pool).unwrap();
        let state = state_on(&pool);
        let dir = tempfile::tempdir().unwrap();
        crate::lxmf::initialize_storage_namespace(dir.path()).unwrap();
        *state.lxmf.lock().unwrap() =
            Some(crate::lxmf::LxmfManager::load_or_create(dir.path(), None, None).unwrap());
        let dest = [0x6b; 16];
        let cache = |expires: f64| {
            let mut route = PathTableRpcEntry::default();
            route.hash = dest;
            route.hops = 2;
            route.expires = expires;
            route.interface_id = 7;
            route.interface = "Hub".into();
            state
                .lxmf
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .replace_route_hops_from_path_table(&[route]);
        };

        // Reticulum's current path: its interface and hops.
        let (via, hops) = (Arc::new(AtomicI64::new(7)), Arc::new(AtomicI64::new(2)));
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let answers = (via.clone(), hops.clone());
        tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                if let TransportMessage::Rpc { query, response_tx } = message {
                    let value = match query {
                        TransportQuery::GetNextHopInterfaceId { .. } => &answers.0,
                        TransportQuery::HopsTo { .. } => &answers.1,
                        _ => continue,
                    };
                    let _ = response_tx.send(TransportQueryResponse::IntResult(
                        value.load(Ordering::SeqCst),
                    ));
                }
            }
        });

        assert_eq!(
            unmoved_route_interface(&state, &tx, dest).await,
            None,
            "no route"
        );
        cache(now_f64() + 3600.0);
        assert_eq!(
            unmoved_route_interface(&state, &tx, dest).await.as_deref(),
            Some("Hub")
        );
        hops.store(1, Ordering::SeqCst);
        assert_eq!(
            unmoved_route_interface(&state, &tx, dest).await,
            None,
            "fewer hops"
        );
        hops.store(2, Ordering::SeqCst);
        via.store(8, Ordering::SeqCst);
        assert_eq!(
            unmoved_route_interface(&state, &tx, dest).await,
            None,
            "another interface"
        );
        via.store(-1, Ordering::SeqCst);
        assert_eq!(
            unmoved_route_interface(&state, &tx, dest).await,
            None,
            "no path now"
        );
        via.store(7, Ordering::SeqCst);
        cache(now_f64() - 1.0);
        assert_eq!(
            unmoved_route_interface(&state, &tx, dest).await,
            None,
            "expired here"
        );
    }

    fn state_on(pool: &db::DbPool) -> Arc<AppState> {
        let tmp = tempfile::tempdir().unwrap().keep();
        crate::lxmf::initialize_storage_namespace(&tmp).unwrap();
        Arc::new(AppState::new(
            ratspeak_common::config::DashboardConfig::new(tmp),
            pool.clone(),
            Arc::new(ratspeak_common::NoopEmitter),
        ))
    }

    fn inbox_app_data(name: &str) -> Vec<u8> {
        use rmpv::Value;
        let announce = Value::Array(vec![
            Value::Boolean(false),
            Value::from(1_700_000_000),
            Value::Boolean(true),
            Value::from(256),
            Value::from(10_240),
            Value::Array(vec![Value::from(16), Value::from(3), Value::from(18)]),
            Value::Map(vec![
                (
                    Value::from(lxmf_core::constants::PN_META_IMPL_NAME),
                    Value::from("lxmd"),
                ),
                (
                    Value::from(lxmf_core::constants::PN_META_VERSION),
                    Value::from("1.3.2"),
                ),
                (
                    Value::from(lxmf_core::constants::PN_META_NAME),
                    Value::Binary(name.as_bytes().to_vec()),
                ),
            ]),
        ]);
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &announce).unwrap();
        bytes
    }

    #[tokio::test]
    async fn an_announce_keeps_what_using_the_node_taught_us() {
        let pool = r2d2::Pool::builder()
            .max_size(1)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        db::init_schema(&pool).unwrap();
        let state = state_on(&pool);
        let node = [0x3c; 16];
        let node_hex = hex::encode(node);
        let announce = |name: &str, hops| AnnounceHandlerEvent {
            destination_hash: node,
            hops,
            app_data: Some(inbox_app_data(name)),
            ..event_with_path_response(false)
        };
        process_propagation_announce(&state, announce("Old name", 3)).await;
        crate::propagation::mark_relay_transaction_success(
            &state,
            node,
            ratspeak_api::network::RelayTransaction::SyncOk,
        );
        crate::propagation::mark_relay_transaction_success(
            &state,
            node,
            ratspeak_api::network::RelayTransaction::DepositOk,
        );
        let before = serde_json::to_value(
            state.discovered_propagation_nodes.lock().unwrap()[&node_hex].clone(),
        )
        .unwrap();
        let before_fingerprint = crate::propagation::card_fingerprint(&state, true);

        process_propagation_announce(&state, announce("New name", 1)).await;
        let after = serde_json::to_value(
            state.discovered_propagation_nodes.lock().unwrap()[&node_hex].clone(),
        )
        .unwrap();
        assert_eq!(after["display_name"], "New name");
        assert_eq!(after["hops"], 1);
        for kept in ["last_sync_success", "last_deposit_success"] {
            assert!(
                after[kept].as_f64().is_some(),
                "{kept} survives an announce"
            );
            assert_eq!(after[kept], before[kept], "{kept}");
        }
        assert!(
            after["last_success"].as_f64() >= before["last_success"].as_f64(),
            "an announce shows the node is reachable"
        );

        *state.auto_active_node.write().unwrap() = Some(node);
        let status = serde_json::to_value(crate::propagation::get_status_payload(&state)).unwrap();
        assert_eq!(
            status["active_node"]["last_sync_success"], after["last_sync_success"],
            "the card reads the selected node's history from the status"
        );
        assert!(status.get("network_available").is_some());
        assert_ne!(
            crate::propagation::card_fingerprint(&state, true),
            before_fingerprint,
            "a newly heard node changes what the card shows"
        );
    }

    #[tokio::test]
    async fn a_heard_inbox_node_is_listed_again_after_a_restart() {
        let pool = r2d2::Pool::builder()
            .max_size(1)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap();
        db::init_schema(&pool).unwrap();
        let node = [0x5a; 16];
        let node_hex = hex::encode(node);
        db::save_identity(&pool, "owner", "local", "Tester", "Tester");
        db::set_active_identity(&pool, "owner").unwrap();
        let before = state_on(&pool);
        process_propagation_announce(
            &before,
            AnnounceHandlerEvent {
                destination_hash: node,
                hops: 2,
                app_data: Some(inbox_app_data("Home inbox")),
                ..event_with_path_response(false)
            },
        )
        .await;
        let heard = serde_json::to_value(
            before.discovered_propagation_nodes.lock().unwrap()[&node_hex].clone(),
        )
        .unwrap();

        let stale = [0x6b; 16];
        let window = crate::state::PROPAGATION_NODE_TTL_SECS as f64;
        let bundled = crate::static_nodes::load()
            .first()
            .map(|node| node.hash)
            .expect("the app ships bundled inbox nodes");
        for (hash, last_seen) in [(stale, now_f64() - window - 60.0), (bundled, now_f64())] {
            db::save_propagation_node(
                &pool,
                &crate::helpers::active_identity_id(&before),
                &db::HeardPropagationNode {
                    dest_hash: hex::encode(hash),
                    app_data: inbox_app_data("Elsewhere"),
                    hops: Some(1),
                    last_seen,
                },
            );
        }

        let after = state_on(&pool);
        crate::propagation::seed_static_nodes(&after);
        crate::propagation::restore_heard_nodes(&after).await;
        let registry = after.discovered_propagation_nodes.lock().unwrap();
        let restored = serde_json::to_value(&registry[&node_hex]).unwrap();
        for field in [
            "display_name",
            "hops",
            "last_seen",
            "stamp_cost",
            "transfer_limit_kb",
        ] {
            assert_eq!(restored[field], heard[field], "{field}");
        }
        assert_eq!(restored["display_name"], "Home inbox");
        assert!(
            !registry.contains_key(&hex::encode(stale)),
            "a node silent past the discovery window stays gone"
        );
        assert_ne!(
            registry[&hex::encode(bundled)].display_name,
            "Elsewhere",
            "bundled nodes keep their own entry"
        );
        drop(registry);
        assert_eq!(
            db::load_propagation_nodes(&pool, &crate::helpers::active_identity_id(&after), 0.0, 10)
                .unwrap()
                .iter()
                .map(|node| node.dest_hash.as_str())
                .filter(|hash| *hash == hex::encode(stale))
                .count(),
            0,
            "the stale row is deleted"
        );
    }
}
