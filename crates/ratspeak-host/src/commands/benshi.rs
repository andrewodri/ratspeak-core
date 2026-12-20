//! Benshi radios (Radtel RT-660, VGC VR-N76, BTech UV-PRO): AX.25 over the
//! radio's Bluetooth LE KISS TNC (`BenshiKISSInterface`). Finding and saving
//! radios, starting and removing their interfaces, and each one's link state.
//!
//! Saved radios (nickname, default, radio control) live in the network's
//! storage as `benshi_radios.json`, the same list `rnbenshi-rs pick` keeps;
//! each radio added here also gets a `BenshiKISSInterface` section naming its
//! Bluetooth identifier, so it starts with the network from then on.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::helpers::sanitize_text;
use crate::state::AppState;
use ratspeak_api::interfaces::{
    AddBenshiRadioArgs, BenshiRadioEntry, BenshiRadioSaved, BenshiRadioScan, BenshiRadioStates,
    InterfaceQueued, UpdateBenshiRadioArgs,
};
use ratspeak_runtime::profile::Feature;
use rns_interface::benshi_kiss::radios::{RadioStore, SavedRadio};
use serde_json::Value;

use crate::State;
use crate::commands::shared::{
    active_rns_config_dir, emit_hub_interfaces, emit_op_status_broadcast,
    forget_interface_lifecycle, queued, queued_as, with_rns_config_lock,
};
use crate::error::{AppError, AppResult};

/// How long a picker scan listens for advertising radios.
#[cfg(feature = "ble")]
const SCAN_SECS: u64 = 5;

fn radio_store_path(config_dir: &Path) -> PathBuf {
    RadioStore::path_in(&config_dir.join("storage"))
}

fn load_store(config_dir: &Path) -> AppResult<RadioStore> {
    RadioStore::load(&radio_store_path(config_dir)).map_err(AppError::internal)
}

fn save_store(config_dir: &Path, store: &RadioStore) -> AppResult<()> {
    store
        .save(&radio_store_path(config_dir))
        .map_err(AppError::internal)
}

/// The saved `BenshiKISSInterface` sections.
fn benshi_entries(ifaces: &Value) -> Vec<Value> {
    ifaces["benshi"].as_array().cloned().unwrap_or_default()
}

/// The interface whose `device` is this radio, by identifier or nickname.
fn iface_for_radio(entries: &[Value], store: &RadioStore, id: &str) -> Option<String> {
    entries.iter().find_map(|entry| {
        let device = entry["device"].as_str().unwrap_or_default();
        let resolved = store.resolve_device(device).ok()?;
        resolved
            .eq_ignore_ascii_case(id)
            .then(|| entry["name"].as_str().map(str::to_string))
            .flatten()
    })
}

fn scan_reply(
    store: &RadioStore,
    entries: &[Value],
    rows: Vec<rns_interface::benshi_kiss::radios::PickerEntry>,
    error: Option<String>,
) -> BenshiRadioScan {
    BenshiRadioScan {
        radios: rows
            .into_iter()
            .map(|row| BenshiRadioEntry {
                iface_name: iface_for_radio(entries, store, &row.id),
                id: row.id,
                name: row.name,
                nickname: row.nickname,
                rssi: row.rssi,
                in_range: row.in_range,
                command_service: row.command_service,
                saved: row.saved,
                is_default: row.is_default,
                radio_control: row.radio_control,
            })
            .collect(),
        error,
    }
}

#[ratspeak_host_macros::command(contract = ratspeak_api::interfaces::ScanBenshiRadios)]
pub async fn scan_benshi_radios(
    state: State<'_, Arc<AppState>>,
    radio_control: bool,
) -> AppResult<BenshiRadioScan> {
    state
        .profile()
        .require(Feature::Bluetooth)
        .map_err(AppError::bad_request)?;
    let config_dir = active_rns_config_dir(&state);
    let store = load_store(&config_dir)?;
    let entries = benshi_entries(&crate::rns_config::get_all_interfaces(&config_dir));
    #[cfg(feature = "ble")]
    let (found, error) = match rns_interface::benshi_kiss::link::scan_benshi_radios(
        std::time::Duration::from_secs(SCAN_SECS),
    )
    .await
    {
        Ok(found) => (found, None),
        // The saved radios are still worth listing: a paired radio often
        // connects without being seen.
        Err(error) => (Vec::new(), Some(error)),
    };
    #[cfg(not(feature = "ble"))]
    let (found, error) = (Vec::new(), Some("ble feature not compiled".to_string()));
    let rows = rns_interface::benshi_kiss::radios::picker_entries(&found, &store, radio_control);
    Ok(scan_reply(&store, &entries, rows, error))
}

/// The interface name for a radio: its nickname, else its name.
fn interface_name(args: &AddBenshiRadioArgs, nickname: Option<&str>) -> String {
    let name = nickname
        .or(args.name.as_deref())
        .map(|name| sanitize_text(name, 64))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Benshi radio".to_string());
    // `[`, `]`, `=` and `#` would end the section header or the line.
    name.replace(['[', ']', '=', '#'], " ").trim().to_string()
}

#[ratspeak_host_macros::command(contract = ratspeak_api::interfaces::AddBenshiRadio)]
pub async fn add_benshi_radio(
    state: State<'_, Arc<AppState>>,
    args: AddBenshiRadioArgs,
) -> AppResult<InterfaceQueued> {
    ratspeak_runtime::network_ownership::require_local_interfaces(&state)
        .map_err(AppError::bad_request)?;
    state
        .profile()
        .require(Feature::Bluetooth)
        .map_err(AppError::bad_request)?;
    let state_arc: Arc<AppState> = Arc::clone(&state);
    let id = sanitize_text(&args.id, 128);
    let callsign = args.callsign.trim().to_ascii_uppercase();
    if id.trim().is_empty() {
        return Err(AppError::bad_request("Pick a radio first."));
    }
    if !crate::rns_config::valid_callsign(&callsign) {
        return Err(AppError::bad_request(
            "Enter your callsign: one to six letters and digits.",
        ));
    }
    if args.ssid > 15 {
        return Err(AppError::bad_request("The SSID is a number from 0 to 15."));
    }
    let nickname = args
        .nickname
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    let iface_name = interface_name(&args, nickname.as_deref());
    let config_dir = active_rns_config_dir(&state_arc);

    let previous = with_rns_config_lock(&state_arc, || {
        let ifaces = crate::rns_config::get_all_interfaces(&config_dir);
        let mut store = load_store(&config_dir)?;
        // Another kind of interface already has this name.
        let taken = ifaces
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(group, _)| group.as_str() != "benshi")
            .filter_map(|(_, entries)| entries.as_array())
            .flatten()
            .any(|entry| entry["name"].as_str() == Some(iface_name.as_str()));
        if taken {
            return Err(AppError::bad_request(format!(
                "Another connection is already called \u{201c}{iface_name}\u{201d}. Give the radio another nickname."
            )));
        }
        let mut radio = store
            .get(&id)
            .cloned()
            .unwrap_or_else(|| SavedRadio::new(&id));
        if let Some(name) = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            // Keep a full name read after connecting over the shortened
            // advertised one ("RT-660" over "RT-6").
            let keep = radio
                .name
                .as_deref()
                .is_some_and(|saved| saved.to_lowercase().starts_with(&name.to_lowercase()));
            if !keep {
                radio.name = Some(name.to_string());
            }
        }
        radio.nickname = nickname.clone();
        radio.radio_control = args.radio_control;
        store.upsert(radio).map_err(AppError::bad_request)?;
        if args.make_default || store.default_radio().is_none() {
            store.set_default(Some(&id)).map_err(AppError::internal)?;
        }
        // One interface per radio: an earlier one under another name (the
        // radio was renamed) goes, from the config here and from the running
        // network in `start_live`.
        let previous = iface_for_radio(&benshi_entries(&ifaces), &store, &id)
            .filter(|previous| previous != &iface_name);
        if let Some(previous) = &previous
            && !crate::rns_config::remove_interface(&config_dir, previous)
        {
            return Err(AppError::internal("Config write error"));
        }
        if !crate::rns_config::add_benshi_interface(
            &config_dir,
            crate::rns_config::BenshiInterfaceArgs {
                name: &iface_name,
                device: &id,
                callsign: &callsign,
                ssid: args.ssid,
            },
        ) {
            return Err(AppError::internal("Config write error"));
        }
        save_store(&config_dir, &store)?;
        Ok::<_, AppError>(previous)
    })?;

    if let Some(previous) = &previous {
        forget_interface_lifecycle(&state_arc, [previous]);
    }
    emit_hub_interfaces(
        &state_arc,
        crate::rns_config::get_all_interfaces(&config_dir),
    );
    start_live(&state_arc, &iface_name, previous, &config_dir);
    Ok(queued_as(iface_name))
}

/// Start the saved section `name` in the running network, replacing a
/// running one of that name. Without a running network it starts with the
/// next network start. `previous` is the radio's interface under its old
/// name, stopped first so a renamed radio doesn't keep a second link.
fn start_live(state: &Arc<AppState>, name: &str, previous: Option<String>, config_dir: &Path) {
    let st = Arc::clone(state);
    let name = name.to_string();
    let config_dir = config_dir.to_path_buf();
    let activity_fence = st.activity_request_fence();
    tokio::spawn(async move {
        let _ownership = st.auto_interface_lock.lock().await;
        if !st.is_current_activity_origin_fence(activity_fence)
            || !ratspeak_runtime::network_ownership::local_interfaces_allowed(&st)
        {
            return;
        }
        let Some(handle) = runtime_handle(&st) else {
            emit_op_status_broadcast(
                &st,
                "add_benshi",
                "hub",
                "Saved; the radio connects when the network starts.",
                true,
                None,
            );
            return;
        };
        if let Some(previous) = &previous {
            teardown_by_name(&handle, previous).await;
        }
        teardown_by_name(&handle, &name).await;
        let started = match section_config(&config_dir, &name) {
            Ok(config) => spawn(&handle, &config).await,
            Err(error) => Err(error),
        };
        match started {
            Ok(()) => emit_op_status_broadcast(&st, "add_benshi", "hub", "Connecting", true, None),
            Err(error) => emit_op_status_broadcast(
                &st,
                "add_benshi",
                "hub",
                "Saved, but the radio could not start",
                true,
                Some(&error),
            ),
        }
        emit_hub_interfaces(&st, crate::rns_config::get_all_interfaces(&config_dir));
    });
}

#[cfg(feature = "ble")]
type BenshiSection = rns_runtime::interface_factory::BenshiKISSInterfaceConfig;
#[cfg(not(feature = "ble"))]
type BenshiSection = ();

/// The saved section `name`, read as Reticulum reads it at startup.
fn section_config(config_dir: &Path, name: &str) -> Result<BenshiSection, String> {
    let content = crate::rns_config::read_config(config_dir)
        .ok_or_else(|| "the configuration could not be read".to_string())?;
    let config = rns_runtime::config::Config::parse(&content).map_err(|error| error.to_string())?;
    let section = config
        .subsections("interfaces")
        .into_iter()
        .find_map(|(section_name, section)| (section_name == name).then_some(section))
        .ok_or_else(|| format!("no saved radio called {name}"))?;
    match rns_runtime::interface_factory::synthesize_interface(name, section) {
        #[cfg(feature = "ble")]
        Ok(rns_runtime::interface_factory::InterfaceConfig::BenshiKISS(config)) => Ok(config),
        Ok(_) => Err(format!("{name} is not a Benshi radio")),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(feature = "ble")]
async fn spawn(
    handle: &rns_runtime::reticulum::ReticulumHandle,
    config: &BenshiSection,
) -> Result<(), String> {
    rns_runtime::reticulum::spawn_benshi_kiss_runtime(handle, config)
        .await
        .map(|_| ())
}

#[cfg(not(feature = "ble"))]
async fn spawn(
    _handle: &rns_runtime::reticulum::ReticulumHandle,
    _config: &BenshiSection,
) -> Result<(), String> {
    Err("ble feature not compiled".to_string())
}

fn runtime_handle(state: &AppState) -> Option<rns_runtime::reticulum::ReticulumHandle> {
    state
        .rns
        .read()
        .ok()
        .and_then(|r| r.as_ref().map(|mgr| mgr.handle.clone()))
}

/// Stop the running interface called `name`, if there is one.
async fn teardown_by_name(handle: &rns_runtime::reticulum::ReticulumHandle, name: &str) {
    if let Some(rns_transport::messages::TransportQueryResponse::InterfaceStats(stats)) = handle
        .query_transport(rns_transport::messages::TransportQuery::GetInterfaceStats)
        .await
    {
        for iface in stats.into_iter().filter(|iface| iface.name == name) {
            rns_runtime::reticulum::teardown_interface(handle, iface.id).await;
        }
    }
}

#[ratspeak_host_macros::command(contract = ratspeak_api::interfaces::UpdateBenshiRadio)]
pub async fn update_benshi_radio(
    state: State<'_, Arc<AppState>>,
    args: UpdateBenshiRadioArgs,
) -> AppResult<BenshiRadioSaved> {
    let config_dir = active_rns_config_dir(&state);
    let id = args.id.trim().to_string();
    let saved = with_rns_config_lock(&state, || {
        let mut store = load_store(&config_dir)?;
        let id = store
            .get(&id)
            .map(|radio| radio.id.clone())
            .ok_or_else(|| AppError::not_found("That radio isn't saved."))?;
        if let Some(nickname) = args.nickname.as_deref() {
            store
                .set_nickname(&id, Some(nickname))
                .map_err(AppError::bad_request)?;
        }
        if let Some(make_default) = args.make_default {
            if make_default {
                store.set_default(Some(&id)).map_err(AppError::internal)?;
            } else if store.is_default(&id) {
                store.set_default(None).map_err(AppError::internal)?;
            }
        }
        if let Some(radio_control) = args.radio_control
            && let Some(radio) = store.radios.iter_mut().find(|r| r.id == id)
        {
            radio.radio_control = radio_control;
        }
        save_store(&config_dir, &store)?;
        let radio = store
            .get(&id)
            .cloned()
            .unwrap_or_else(|| SavedRadio::new(&id));
        Ok::<_, AppError>(BenshiRadioSaved {
            is_default: store.is_default(&id),
            id: radio.id,
            nickname: radio.nickname,
            radio_control: radio.radio_control,
        })
    })?;
    Ok(saved)
}

#[ratspeak_host_macros::command(contract = ratspeak_api::interfaces::RemoveBenshiRadio)]
pub async fn remove_benshi_radio(
    state: State<'_, Arc<AppState>>,
    name: String,
    forget: bool,
) -> AppResult<InterfaceQueued> {
    ratspeak_runtime::network_ownership::require_local_interfaces(&state)
        .map_err(AppError::bad_request)?;
    let state_arc: Arc<AppState> = Arc::clone(&state);
    let name = sanitize_text(&name, 64);
    let config_dir = active_rns_config_dir(&state_arc);
    with_rns_config_lock(&state_arc, || {
        let ifaces = crate::rns_config::get_all_interfaces(&config_dir);
        // A radio still running without a saved section (left over from an
        // earlier version) is only stopped, below.
        let Some(entry) = benshi_entries(&ifaces)
            .into_iter()
            .find(|entry| entry["name"].as_str() == Some(name.as_str()))
        else {
            return Ok(());
        };
        if !crate::rns_config::remove_interface(&config_dir, &name) {
            return Err(AppError::internal("Config write error"));
        }
        if forget {
            let mut store = load_store(&config_dir)?;
            let device = entry["device"].as_str().unwrap_or_default();
            if let Ok(id) = store.resolve_device(device) {
                store.forget(&id);
                save_store(&config_dir, &store)?;
            }
        }
        Ok(())
    })?;
    forget_interface_lifecycle(&state_arc, [&name]);
    emit_hub_interfaces(
        &state_arc,
        crate::rns_config::get_all_interfaces(&config_dir),
    );
    let st = Arc::clone(&state_arc);
    tokio::spawn(async move {
        let _ownership = st.auto_interface_lock.lock().await;
        if let Some(handle) = runtime_handle(&st) {
            teardown_by_name(&handle, &name).await;
        }
        emit_op_status_broadcast(&st, "remove_benshi", "hub", "Radio removed.", true, None);
        emit_hub_interfaces(&st, crate::rns_config::get_all_interfaces(&config_dir));
    });
    Ok(queued())
}

#[ratspeak_host_macros::command(contract = ratspeak_api::interfaces::GetBenshiRadioStates)]
pub async fn api_benshi_radio_states() -> AppResult<BenshiRadioStates> {
    #[cfg(feature = "ble")]
    let radios = rns_interface::benshi_kiss::link::link_states()
        .into_iter()
        .map(|(name, link)| radio_state(name, &link))
        .collect();
    #[cfg(not(feature = "ble"))]
    let radios = Vec::new();
    Ok(BenshiRadioStates { radios })
}

#[cfg(feature = "ble")]
fn radio_state(
    name: String,
    link: &rns_interface::benshi_kiss::BenshiLinkState,
) -> ratspeak_api::interfaces::BenshiRadioState {
    use rns_interface::benshi_kiss::{BenshiFault, BenshiLinkState};
    let mut out = ratspeak_api::interfaces::BenshiRadioState {
        name,
        state: String::new(),
        status: false,
        fault: None,
        detail: None,
        retry_in_secs: None,
    };
    match link {
        BenshiLinkState::Searching => out.state = "searching".into(),
        BenshiLinkState::Connecting => out.state = "connecting".into(),
        BenshiLinkState::Online { status } => {
            out.state = "online".into();
            out.status = *status;
            if !status {
                out.detail = Some(
                    "Connected without radio status, so busy-channel and transmit checks are off."
                        .into(),
                );
            }
        }
        BenshiLinkState::TransmitStuck => {
            out.state = "transmit_stuck".into();
            out.detail = Some(
                "The radio still receives but has stopped transmitting. Turn it off and on at the radio."
                    .into(),
            );
        }
        BenshiLinkState::Offline { fault, retry_in } => {
            out.state = "offline".into();
            out.retry_in_secs = Some(retry_in.as_secs());
            let kind = match fault {
                BenshiFault::Bluetooth(_) => "bluetooth",
                BenshiFault::NotFound => "not_found",
                BenshiFault::ConnectFailed(_) => "connect_failed",
                BenshiFault::NoKissService => "no_kiss_service",
                BenshiFault::Disconnected => "disconnected",
                BenshiFault::WriteFailed(_) => "write_failed",
                BenshiFault::TxNotConfirmed => "tx_not_confirmed",
                BenshiFault::TransmitStuck => "transmit_stuck",
                _ => "other",
            };
            out.fault = Some(kind.into());
            out.detail = Some(capitalised(&fault.to_string()));
        }
        BenshiLinkState::Stopped => out.state = "stopped".into(),
    }
    out
}

#[cfg(feature = "ble")]
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    out.extend(chars);
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, device: &str) -> Value {
        serde_json::json!({ "name": name, "type": "BenshiKISSInterface", "device": device })
    }

    #[test]
    fn a_radio_is_matched_to_its_interface_by_identifier_nickname_or_default() {
        let mut store = RadioStore::default();
        let mut radio = SavedRadio::new("AAAA-1111");
        radio.nickname = Some("Base".into());
        store.upsert(radio).unwrap();
        store.upsert(SavedRadio::new("BBBB-2222")).unwrap();
        store.set_default(Some("BBBB-2222")).unwrap();

        let by_id = [entry("Radio", "aaaa-1111")];
        assert_eq!(
            iface_for_radio(&by_id, &store, "AAAA-1111").as_deref(),
            Some("Radio")
        );
        let by_nickname = [entry("Radio", "Base")];
        assert_eq!(
            iface_for_radio(&by_nickname, &store, "AAAA-1111").as_deref(),
            Some("Radio")
        );
        let by_default = [entry("Radio", "default")];
        assert_eq!(
            iface_for_radio(&by_default, &store, "BBBB-2222").as_deref(),
            Some("Radio")
        );
        assert_eq!(iface_for_radio(&by_default, &store, "AAAA-1111"), None);
    }

    #[test]
    fn interface_names_come_from_the_nickname_then_the_radio_name() {
        let args = |name: Option<&str>| AddBenshiRadioArgs {
            id: "AAAA".into(),
            name: name.map(str::to_string),
            nickname: None,
            callsign: "VE3ABC".into(),
            ssid: 0,
            make_default: false,
            radio_control: false,
        };
        assert_eq!(
            interface_name(&args(Some("RT-660")), Some("Base [2]")),
            "Base  2"
        );
        assert_eq!(interface_name(&args(Some("RT-660")), None), "RT-660");
        assert_eq!(interface_name(&args(None), None), "Benshi radio");
    }

    #[cfg(feature = "ble")]
    #[test]
    fn link_states_read_as_a_person_would_say_them() {
        use rns_interface::benshi_kiss::{BenshiFault, BenshiLinkState};
        let stuck = radio_state("Base".into(), &BenshiLinkState::TransmitStuck);
        assert_eq!(stuck.state, "transmit_stuck");
        assert!(stuck.detail.unwrap().contains("off and on"));
        let offline = radio_state(
            "Base".into(),
            &BenshiLinkState::Offline {
                fault: BenshiFault::NotFound,
                retry_in: std::time::Duration::from_secs(8),
            },
        );
        assert_eq!(offline.fault.as_deref(), Some("not_found"));
        assert_eq!(offline.retry_in_secs, Some(8));
        assert!(offline.detail.unwrap().starts_with("Radio not found"));
    }
}
