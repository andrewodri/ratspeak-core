//! The network in brief, for Ratspeak's status and switches: each way of
//! connecting with its connections, Bluetooth Peer, pause, the last announce
//! and reach. `network_status` sends it when it changes, at most once a second;
//! a change in reach alone at most every [`REACH_EVERY`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ratspeak_common::session::Session;
use tokio::time::Instant;

use ratspeak_api::interfaces::{BlePeerState, InterfaceDetach, InterfaceStats, RadioBattery};
use ratspeak_api::network::{
    BluetoothPeerStatus, LocalNetworkStatus, NetworkStatus, NetworkWay, WayItem, WayKind, WayState,
};
use serde_json::Value;

use crate::State;
use crate::commands::shared::{
    active_rns_config_dir, ble_peer_paused, ble_peer_request, interface_lifecycle_payload, unix_now,
};
use crate::error::AppResult;
use crate::helpers::active_identity_id;
use crate::state::AppState;
use ratspeak_api::events;

const BLE_PEER_NAME: &str = "Bluetooth Peer";

/// Reach moves with every path a busy hub learns or drops, so alone it is read
/// and sent at most this often.
const REACH_EVERY: Duration = Duration::from_secs(10);

#[ratspeak_host_macros::command(contract = ratspeak_api::network::GetNetworkStatus)]
pub async fn api_network_status(state: State<'_, Arc<AppState>>) -> AppResult<NetworkStatus> {
    Ok(network_status(&state).await)
}

/// What a running interface reports, by name.
struct Live {
    online: bool,
    connect_error: Option<String>,
    battery: Option<RadioBattery>,
    peers: Option<u64>,
    rnode_state: Option<(String, Option<String>)>,
}

pub(crate) async fn network_status(state: &AppState) -> NetworkStatus {
    let mut status = status_but_reach(state).await;
    status.reach_count = reach_count(state);
    status
}

/// [`network_status`] with `reach_count` left at 0.
async fn status_but_reach(state: &AppState) -> NetworkStatus {
    if state.profile().is_offline() {
        return NetworkStatus {
            core: Some(ratspeak_api::network::CoreState::Off),
            ..NetworkStatus::default()
        };
    }
    ways_and_servers(state).await.0
}

/// Peers with a path now; a scan of every route.
fn reach_count(state: &AppState) -> u64 {
    if state.profile().is_offline() {
        return 0;
    }
    state
        .lxmf
        .lock()
        .ok()
        .and_then(|lxmf| lxmf.as_ref().map(|mgr| mgr.reachable_peer_count()))
        .unwrap_or(0)
}

/// [`network_status`] and the servers this device hosts, as the network app's Host card lists
/// them; for the device page, which shows every connection the Network tab does.
pub(crate) async fn connections(state: &AppState) -> (NetworkStatus, Vec<WayItem>) {
    let (mut status, servers) = ways_and_servers(state).await;
    status.reach_count = reach_count(state);
    (status, servers)
}

async fn ways_and_servers(state: &AppState) -> (NetworkStatus, Vec<WayItem>) {
    let ifaces = ratspeak_runtime::rns_config::get_all_interfaces(&active_rns_config_dir(state));
    let lifecycle = interface_lifecycle_payload(state, &ifaces);
    let Polled {
        connected,
        running,
        live,
        detached,
        at: stats_at,
    } = live_interfaces(state);
    let interface_types = interface_types(state, &ifaces);
    let unavailable = state
        .local_network_unavailable
        .lock()
        .map(|names| names.clone())
        .unwrap_or_default();

    let lan = crate::commands::interfaces::local_network_has_lan(state);
    let app = state;
    let item = |entry: &Value, iface_type: &str| -> Option<WayItem> {
        let name = entry["name"].as_str()?.to_owned();
        let enabled = ratspeak_runtime::rns_config::interface_entry_enabled(entry);
        let row = live.get(&name);
        // One this host holds stays saved as it is, and never runs here.
        let held = app.profile().holds(iface_type).is_some();
        let state = if !enabled || held {
            if !held && lifecycle.off.contains(&name) {
                WayState::Off
            } else {
                WayState::Paused
            }
        } else if row.is_some_and(|row| row.online) {
            WayState::Up
        } else {
            WayState::Pending
        };
        // Stats from before a start ended cannot say how it went.
        let settled = stats_at.is_some_and(|at| app.interface_start_settled(&name, at));
        let trouble_code = (state == WayState::Pending && settled)
            .then(|| {
                trouble(
                    iface_type,
                    &name,
                    row,
                    detached.get(&name),
                    running,
                    &unavailable,
                    lan,
                )
            })
            .flatten();
        Some(WayItem {
            id: name.clone(),
            iface_type: iface_type.to_owned(),
            public_server_id: matches!(iface_type, "tcp_client" | "backbone_client")
                .then(|| ratspeak_runtime::public_tcp_server_id_from_entry(entry))
                .flatten()
                .map(str::to_owned),
            name,
            state,
            trouble_code,
            trouble: None,
            battery: row.and_then(|row| row.battery.clone()),
            peers: (iface_type == "auto")
                .then(|| row.and_then(|row| row.peers))
                .flatten(),
        })
    };
    let group = |groups: &[&str]| -> Vec<WayItem> {
        groups
            .iter()
            .flat_map(|group| {
                ifaces[*group]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| item(entry, group))
            })
            .collect()
    };

    let ble = bluetooth_peer(state, &lifecycle).await;
    let local = LocalNetworkStatus {
        available: state
            .profile()
            .allows(ratspeak_runtime::profile::Feature::LocalNetwork),
    };
    let mut ways = Vec::new();
    let tcp = group(&["tcp_client", "backbone_client"]);
    if !tcp.is_empty() {
        ways.push(NetworkWay {
            kind: WayKind::Tcp,
            items: tcp,
        });
    }
    if ble.available || ble.on || ble.paused {
        let ble_name = ble_peer_name(&ifaces);
        let items = (ble.on || ble.paused)
            .then(|| WayItem {
                id: ble_name.clone(),
                iface_type: "ble_peer".to_owned(),
                name: ble_name,
                public_server_id: None,
                state: if ble.paused {
                    WayState::Paused
                } else if ble.peer_count > 0 {
                    WayState::Up
                } else {
                    WayState::Pending
                },
                trouble_code: match ble.state {
                    BlePeerState::BluetoothOff => Some("bluetooth_off".to_owned()),
                    BlePeerState::PermissionNeeded => Some("permission".to_owned()),
                    _ => None,
                },
                trouble: None,
                battery: None,
                peers: Some(ble.peer_count as u64),
            })
            .into_iter()
            .collect();
        ways.push(NetworkWay {
            kind: WayKind::Ble,
            items,
        });
    }
    let auto = group(&["auto"]);
    if !auto.is_empty() || local.available {
        ways.push(NetworkWay {
            kind: WayKind::Local,
            items: auto,
        });
    }
    let lora = group(&["rnode", "benshi"]);
    if !lora.is_empty() {
        ways.push(NetworkWay {
            kind: WayKind::Lora,
            items: lora,
        });
    }
    let servers = group(&["tcp_server", "backbone_server"]);

    let announced_ms = state
        .last_lxmf_delivery_announce_at_ms
        .load(std::sync::atomic::Ordering::Relaxed);
    let status = NetworkStatus {
        connected,
        reach_count: 0,
        last_announce_at: (announced_ms > 0).then(|| announced_ms as f64 / 1000.0),
        paused_all: lifecycle.paused_all,
        paused_count: lifecycle.paused_count,
        ways,
        ble,
        local,
        interface_types,
        core: None,
    };
    (status, servers)
}

/// What the switch runs as: the configured `BLEPeerInterface` section, else
/// the interface Core spawns itself.
fn ble_peer_name(ifaces: &Value) -> String {
    ifaces["ble_peer"]
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| ratspeak_runtime::rns_config::interface_entry_enabled(entry))
                .or(entries.first())
        })
        .and_then(|entry| entry["name"].as_str())
        .unwrap_or(BLE_PEER_NAME)
        .to_owned()
}

/// Every running interface's type by name; a spawned one takes its listener's.
fn interface_types(state: &AppState, ifaces: &Value) -> BTreeMap<String, String> {
    let configured: BTreeMap<&str, &str> = ratspeak_runtime::interface_lifecycle::CONFIG_GROUPS
        .iter()
        .flat_map(|group| {
            ifaces[*group]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |entry| Some((entry["name"].as_str()?, *group)))
        })
        .collect();
    let Ok(stats) = state.last_stats.read() else {
        return BTreeMap::new();
    };
    let Some(stats) = stats.as_ref() else {
        return BTreeMap::new();
    };
    let mut types = BTreeMap::new();
    for row in &stats.interface_stats.interfaces {
        let owner = row.parent.as_deref().unwrap_or(&row.name);
        let kind = configured.get(owner).copied().or_else(|| {
            (row.parent.is_none()
                && ratspeak_runtime::is_ble_peer_interface(owner, row.kind.as_deref()))
            .then_some("ble_peer")
        });
        if let Some(kind) = kind {
            types.insert(row.name.clone(), kind.to_owned());
        }
    }
    types
}

/// What the last stats poll saw.
#[derive(Default)]
struct Polled {
    /// Some connection is up.
    connected: bool,
    /// The network runs.
    running: bool,
    /// Each running interface by name.
    live: BTreeMap<String, Live>,
    /// The saved connections Reticulum detached.
    detached: BTreeMap<String, InterfaceDetach>,
    /// When it polled (Unix seconds); `None` before the first poll.
    at: Option<f64>,
}

fn live_interfaces(state: &AppState) -> Polled {
    let running = state.rns.read().is_ok_and(|rns| rns.is_some());
    let none = || Polled {
        running,
        ..Polled::default()
    };
    let Ok(stats) = state.last_stats.read() else {
        return none();
    };
    let Some(stats) = stats.as_ref() else {
        return none();
    };
    let live = stats
        .interface_stats
        .interfaces
        .iter()
        .filter(|row| row.parent.is_none())
        .map(|row: &InterfaceStats| {
            (
                row.name.clone(),
                Live {
                    online: row.online,
                    connect_error: (row.connect_failures > 0)
                        .then(|| row.last_connect_error.clone())
                        .flatten(),
                    battery: row.battery.clone(),
                    peers: row.peers,
                    rnode_state: row
                        .rnode_state
                        .as_ref()
                        .map(|rnode| (rnode.state.clone(), rnode.reason.clone())),
                },
            )
        })
        .collect();
    Polled {
        connected: stats.connected,
        running,
        live,
        detached: stats.interface_stats.detached.clone(),
        at: Some(stats.timestamp),
    }
}

/// Why a connection that is on is not up, when that is known.
fn trouble(
    iface_type: &str,
    name: &str,
    row: Option<&Live>,
    detached: Option<&InterfaceDetach>,
    running: bool,
    unavailable: &std::collections::BTreeSet<String>,
    lan: bool,
) -> Option<String> {
    if let Some(detached) = detached {
        return Some(detached.cause.clone());
    }
    if iface_type == "auto" && unavailable.contains(name) {
        return Some("multicast".to_owned());
    }
    let Some(row) = row else {
        if iface_type == "auto" && !lan {
            return Some("wifi".to_owned());
        }
        // The network runs but never started it.
        return running.then(|| "start".to_owned());
    };
    if let Some((rnode, reason)) = row.rnode_state.as_ref() {
        return match (rnode.as_str(), reason.as_deref()) {
            (_, Some("port_not_found")) => Some("usb".to_owned()),
            ("failed", _) => Some("start".to_owned()),
            _ => None,
        };
    }
    row.connect_error.clone()
}

async fn bluetooth_peer(
    state: &AppState,
    lifecycle: &ratspeak_api::interfaces::InterfaceLifecycleSnapshot,
) -> BluetoothPeerStatus {
    let request = ble_peer_request(state).await;
    let paused = ble_peer_paused(state, &request) || lifecycle.ble_peer_paused;
    let on = request.unexpired(unix_now()) && !paused;
    let probe = crate::commands::interfaces::ble_platform_probe().await;
    let peer_count = state
        .ble_peer_count
        .load(std::sync::atomic::Ordering::Relaxed);
    let peer_state = crate::commands::ble::derived_ble_peer_state(
        on,
        probe.permission_required,
        probe.available,
        state
            .ble_peer_radio
            .load(std::sync::atomic::Ordering::Relaxed),
        peer_count,
    );
    let identities: Vec<String> = state
        .ble_peers
        .lock()
        .map(|peers| peers.values().cloned().collect())
        .unwrap_or_default();
    let identity_id = active_identity_id(state);
    let pool = state.db.clone();
    let peers = tokio::task::spawn_blocking(move || {
        identities
            .iter()
            .filter_map(|identity| {
                let identity: [u8; 16] = hex::decode(identity).ok()?.try_into().ok()?;
                let destination = hex::encode(
                    rns_identity::destination::Destination::hash_from_name_and_identity(
                        ratspeak_common::LXMF_DELIVERY_APP_NAME,
                        Some(&identity),
                    ),
                );
                ratspeak_runtime::contact_name_from_db(&pool, &destination, &identity_id)
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    BluetoothPeerStatus {
        available: probe.available,
        on,
        paused,
        state: peer_state,
        permission: probe.permission_required.then(|| "needed".to_owned()),
        expires_at: request.expires_at,
        duration: request.duration,
        peer_count,
        peers,
        // Only while the switch is on: a stopped session leaves none.
        unnamed: if on {
            state
                .ble_peer_unnamed
                .load(std::sync::atomic::Ordering::Relaxed)
        } else {
            0
        },
    }
}

/// Sends `network_status` when it changes, at most once a second, and again
/// in each new identity session. Reach alone is read and sent at most every
/// [`REACH_EVERY`]; a change held back goes out when that ends.
pub(crate) fn spawn_network_status_publisher(state: &Arc<AppState>) {
    let weak = Arc::downgrade(state);
    let wake = Arc::clone(&state.network_status_wake);
    tokio::spawn(async move {
        let mut last: Option<(Session, NetworkStatus)> = None;
        let mut reach_read_at: Option<Instant> = None;
        let mut reach_due: Option<Instant> = None;
        loop {
            match reach_due {
                Some(due) => tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep_until(due) => {}
                },
                None => wake.notified().await,
            }
            let Some(state) = weak.upgrade() else {
                return;
            };
            let session = state.current_session();
            let mut status = status_but_reach(&state).await;
            if let Some((_, sent)) = &last {
                status.reach_count = sent.reach_count;
            }
            let unchanged = last
                .as_ref()
                .is_some_and(|sent| sent.0 == session && sent.1 == status);
            let now = Instant::now();
            match reach_read_at.map(|at| at + REACH_EVERY) {
                Some(window_end) if unchanged && now < window_end => {
                    reach_due.get_or_insert(window_end);
                }
                _ => {
                    status.reach_count = reach_count(&state);
                    reach_read_at = Some(now);
                    reach_due = None;
                    let sent = (session, status);
                    if last.as_ref() != Some(&sent) {
                        state.emit::<events::NetworkStatus>(&sent.1);
                        last = Some(sent);
                    }
                }
            }
            drop(state);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

#[cfg(test)]
mod publisher_tests {
    use super::*;
    use ratspeak_api::network::StatsSnapshot;
    use rns_transport::messages::PathTableRpcEntry;
    use tokio::sync::mpsc;

    struct Sent(mpsc::UnboundedSender<(Instant, NetworkStatus)>);

    impl ratspeak_common::Emitter for Sent {
        fn try_emit(&self, event: &str, payload: Value) -> Result<(), ratspeak_common::EmitError> {
            if event == <events::NetworkStatus as ratspeak_api::Event>::NAME {
                let status = serde_json::from_value(payload).unwrap();
                let _ = self.0.send((Instant::now(), status));
            }
            Ok(())
        }
    }

    struct Network {
        state: Arc<AppState>,
        sent: mpsc::UnboundedReceiver<(Instant, NetworkStatus)>,
        routes: Vec<PathTableRpcEntry>,
        _dir: tempfile::TempDir,
    }

    impl Network {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let pool = r2d2::Pool::builder()
                .max_size(2)
                .build(r2d2_sqlite::SqliteConnectionManager::memory())
                .unwrap();
            ratspeak_runtime::db::init_schema(&pool).unwrap();
            let (tx, sent) = mpsc::unbounded_channel();
            let state = Arc::new(AppState::new(
                crate::config::DashboardConfig::new(dir.path().to_path_buf()),
                pool,
                Arc::new(Sent(tx)),
            ));
            let lxmf = dir.path().join("lxmf");
            ratspeak_runtime::lxmf::initialize_storage_namespace(&lxmf).unwrap();
            *state.lxmf.lock().unwrap() = Some(
                ratspeak_runtime::lxmf::LxmfManager::load_or_create(&lxmf, None, None).unwrap(),
            );
            spawn_network_status_publisher(&state);
            Self {
                state,
                sent,
                routes: Vec::new(),
                _dir: dir,
            }
        }

        /// One more peer heard announcing delivery, with a path.
        fn reach_one_more(&mut self) {
            let peer = rns_identity::identity::Identity::new();
            let delivery = rns_identity::destination::Destination::hash_from_name_and_identity(
                ratspeak_common::LXMF_DELIVERY_APP_NAME,
                Some(&peer.hash),
            );
            let mut route = PathTableRpcEntry::default();
            route.hash = delivery;
            route.hops = 2;
            self.routes.push(route);
            let mut lxmf = self.state.lxmf.lock().unwrap();
            let mgr = lxmf.as_mut().unwrap();
            mgr.update_remote_identity(&hex::encode(delivery), &peer.get_public_key());
            mgr.replace_route_hops_from_path_table(&self.routes);
        }

        /// A stats poll, which wakes the publisher.
        fn poll(&self, connected: bool) {
            self.state.set_last_stats(StatsSnapshot {
                connected,
                ..StatsSnapshot::default()
            });
        }

        async fn next(&mut self) -> (Instant, NetworkStatus) {
            tokio::time::timeout(Duration::from_secs(60), self.sent.recv())
                .await
                .expect("a network_status within a minute")
                .unwrap()
        }
    }

    // Real time: the publisher reads storage on a blocking thread, and a paused clock jumps ahead while it waits.
    #[tokio::test]
    async fn any_change_but_reach_goes_out_at_once() {
        let mut net = Network::new();
        net.poll(false);
        let (_, first) = net.next().await;
        assert_eq!((first.connected, first.reach_count), (false, 0));

        net.reach_one_more();
        let changed = Instant::now();
        net.poll(true);
        let (at, status) = net.next().await;
        // Only the once-a-second pacing, never the reach window.
        assert!(
            at - changed < REACH_EVERY / 2,
            "sent {:?} later",
            at - changed
        );
        assert_eq!((status.connected, status.reach_count), (true, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn reach_alone_waits_out_its_window_and_keeps_the_last_count() {
        let mut net = Network::new();
        net.poll(false);
        let (start, _) = net.next().await;

        tokio::time::advance(Duration::from_secs(2)).await;
        net.reach_one_more();
        net.poll(false);
        tokio::time::advance(Duration::from_secs(3)).await;
        net.reach_one_more();
        net.poll(false);
        // Nothing wakes the publisher again: the window's end sends the last count.
        let (at, status) = net.next().await;
        assert!(at - start >= REACH_EVERY, "sent at {:?}", at - start);
        assert_eq!(status.reach_count, 2);

        net.reach_one_more();
        net.poll(false);
        let (next_at, status) = net.next().await;
        assert!(next_at - at >= REACH_EVERY, "sent {:?} later", next_at - at);
        assert_eq!(status.reach_count, 3);

        // An unchanged count sends nothing: the next status is the change.
        tokio::time::advance(Duration::from_secs(15)).await;
        net.poll(false);
        tokio::time::advance(Duration::from_secs(15)).await;
        net.poll(true);
        let (_, status) = net.next().await;
        assert_eq!((status.connected, status.reach_count), (true, 3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_peer_is_named_after_its_configured_section() {
        let entry = |name: &str, enabled| serde_json::json!({ "name": name, "enabled": enabled });
        assert_eq!(ble_peer_name(&serde_json::json!({})), "Bluetooth Peer");
        assert_eq!(
            ble_peer_name(
                &serde_json::json!({ "ble_peer": [entry("Spare", false), entry("Pi Mesh", true)] })
            ),
            "Pi Mesh"
        );
        assert_eq!(
            ble_peer_name(&serde_json::json!({ "ble_peer": [entry("Spare", false)] })),
            "Spare"
        );
    }

    #[test]
    fn local_network_without_a_lan_waits_for_wi_fi() {
        let none = std::collections::BTreeSet::new();
        let trouble = |iface_type, lan| trouble(iface_type, "LAN", None, None, true, &none, lan);
        assert_eq!(trouble("auto", false).as_deref(), Some("wifi"));
        assert_eq!(trouble("auto", true).as_deref(), Some("start"));
        assert_eq!(trouble("tcp_client", false).as_deref(), Some("start"));
        let multicast = std::collections::BTreeSet::from(["LAN".to_owned()]);
        assert_eq!(
            super::trouble("auto", "LAN", None, None, true, &multicast, false).as_deref(),
            Some("multicast")
        );
    }
}
