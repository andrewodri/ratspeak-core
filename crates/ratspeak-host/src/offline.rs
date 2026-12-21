//! The offline host: Ratspeak Core's host on `Profile::Offline`, serving a
//! profile's storage while Ratspeak Core is off. It starts no runtime, never
//! migrates, adopts or takes a hand-over, and gives the profile to any full
//! host that asks (`shutdown_host("yield")`). Every command is classified
//! here; one left out is `Network`, refused with `core_off`.

use std::path::Path;

use serde::Serialize;

pub use ratspeak_runtime::profile::OFFLINE_UNAVAILABLE as REFUSAL;

/// Whether the offline host serves a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Reads and writes storage; sends go to the outbox.
    Storage,
    /// Needs the network or a runtime; answers `core_off`.
    Network,
}

/// Every command the offline host serves. Each other registered command is
/// in [`NETWORK`]; a contract fails one in neither.
pub const STORAGE: &[&str] = &[
    "accept_public_channel_consent",
    "add_contact",
    "api_adoption_notice_seen",
    "api_app_settings",
    "api_blocked_contacts",
    "api_call_history",
    "api_channel_history",
    "api_channel_room_index",
    "api_channel_unread",
    "api_channels",
    "api_contact_card",
    "api_contacts",
    "api_conversation",
    "api_diagnostic_bundle",
    "api_diagnostic_log",
    "api_diagnostic_log_tail",
    "api_file_metadata",
    "api_file_read_chunk",
    "api_files",
    "api_get_peers_snapshot",
    "api_handover",
    "api_identity",
    "api_list_identities",
    "api_lxmf_conversations",
    "api_lxmf_limits",
    "api_message_delivery",
    "api_muted_conversations",
    "api_network_status",
    "api_notification_settings",
    "api_saved_channel_hubs",
    "api_saved_channel_rooms",
    "api_search_messages",
    "api_set_foreground",
    "api_setup_status",
    "api_startup_progress",
    "api_trusted_link_hosts",
    "api_version",
    "append_attachment_stage",
    "begin_attachment_stage",
    "block_contact",
    "call_log_mark_seen",
    "cancel_attachment_stage",
    "clear_trusted_link_hosts",
    "create_conversation_thread",
    "delete_conversation",
    "delete_game_session",
    "delete_messages",
    "get_all_game_sessions",
    "get_available_games",
    "get_conversation",
    "get_conversation_threads",
    "get_network_migration_status",
    "hide_conversation",
    "inspect_image_attachment_stage",
    "mark_channel_room_read",
    "mark_game_read",
    "mark_image_attachment_stage_as_file",
    "mark_read",
    "prepare_image_attachment_stage",
    "remove_contact",
    "remove_saved_channel_hub",
    "remove_saved_channel_room",
    "rename_conversation_thread",
    "request_app_route",
    "save_channel_hub",
    "save_channel_room",
    "send_game_action",
    "send_lxmf_message",
    "send_lxmf_reply",
    "send_lxmf_with_staged_attachment",
    "set_appearance",
    "set_channel_room_notification_level",
    "set_conversation_background",
    "set_conversation_muted",
    "set_core_alerts_allowed",
    "set_desktop_notifications",
    "set_diagnostic_log",
    "set_haptics_enabled",
    "set_hide_callers",
    "set_hide_known_spam_peers",
    "set_lxmf_keep_trying",
    "set_lxmf_limit_1mb",
    "set_notification_preview",
    "set_paper_messages_enabled",
    "set_peers_sort",
    "set_text_scale",
    "set_ui_state",
    "set_window_decorations_setting",
    "trust_link_host",
    "unblock_contact",
    "untrust_link_host",
    "voice_memo_decode_stored",
    "voice_memo_inspect_stored",
    "voice_status",
];

/// Commands the offline host refuses, named so a new command is classified
/// on purpose.
pub const NETWORK: &[&str] = &[
    "activity_clear",
    "activity_message_token",
    "activity_replay",
    "activity_resume",
    "activity_reveal",
    "activity_safe_copy",
    "activity_set_profile",
    "activity_start",
    "activity_status",
    "activity_stop",
    "add_backbone_connection",
    "add_backbone_server",
    "add_benshi_radio",
    "add_lora_interface",
    "add_paper_message",
    "add_tcp_connection",
    "add_tcp_server",
    "android_usb_devices",
    "answer_bridge_pairing",
    "api_activate_identity",
    "api_announces",
    "api_benshi_radio_states",
    "api_ble_available",
    "api_ble_peer_available",
    "api_ble_peer_status",
    "api_bridge",
    "api_browser_access",
    "api_channel_hub",
    "api_channel_hub_admin",
    "api_channel_participants",
    "api_clear_announces",
    "api_clear_contacts",
    "api_clear_messages",
    "api_clear_paths",
    "api_connection_history",
    "api_create_identity",
    "api_delete_connection_history",
    "api_delete_identity",
    "api_discovered_interfaces",
    "api_export_identity_backup_base64",
    "api_export_identity_reticulum_base32",
    "api_export_identity_reticulum_base64",
    "api_factory_reset",
    "api_hub_interfaces",
    "api_import_identity_base64",
    "api_interface_lifecycle",
    "api_interface_private_options",
    "api_list_network_interfaces",
    "api_network_blackhole",
    "api_network_identity",
    "api_network_ownership",
    "api_network_settings",
    "api_preview_contact_card",
    "api_preview_identity_import_base64",
    "api_propagation",
    "api_propagation_nodes",
    "api_reset_database",
    "api_restart_impact",
    "api_rnode_presets",
    "api_serial_ports",
    "api_set_display_name",
    "api_setup_complete",
    "api_setup_create",
    "api_setup_restart",
    "api_traffic_history",
    "approve_browser",
    "bridge_page_login",
    "cancel_ble_connect",
    "cancel_ble_rnode_pairing",
    "cancel_bridge_pairing",
    "cancel_lxmf_message",
    "channel_hub_admin_mutate",
    "channel_hub_set_config",
    "channel_hub_start",
    "channel_hub_stop",
    "check_contact_status",
    "clear_system_blackholes",
    "close_bridge_pairing",
    "close_browser_pairing",
    "connect_channel_hub",
    "connect_discovered_interface",
    "create_network_identity",
    "create_paper_message",
    "deny_browser",
    "disable_auto_interface",
    "disable_ble_peer_interface",
    "disconnect_ble_peer",
    "disconnect_ble_rnode",
    "disconnect_channel_hub",
    "discover_channel_hubs",
    "enable_auto_interface",
    "enable_ble_peer_interface",
    "export_network_identity",
    "export_shared_access",
    "get_paper_uri",
    "get_path_index",
    "hw_activate_and_unlock",
    "hw_change_pin",
    "hw_detect",
    "hw_import_existing",
    "hw_provision_hardware_only",
    "hw_provision_recoverable",
    "hw_remove",
    "hw_reset_piv",
    "hw_restore",
    "import_contact_card",
    "import_handover",
    "import_network_identity",
    "import_shared_access",
    "join_channel",
    "join_official_server",
    "keep_joined_interface",
    "migrate_interface_ifac_units",
    "open_bridge_pairing",
    "open_browser_pairing",
    "pair_bridge_device",
    "part_channel",
    "pause_all_interfaces",
    "pause_interface",
    "preview_paper_message",
    "purge_unverified_blackholes",
    "recover_propagation_host",
    "refresh_channel_directory",
    "refresh_propagation_nodes",
    "remove_backbone_connection",
    "remove_backbone_server",
    "remove_benshi_radio",
    "remove_bridge_device",
    "remove_bridge_phone",
    "remove_identity_passcode",
    "remove_lora_interface",
    "remove_network_identity",
    "remove_tcp_connection",
    "remove_tcp_server",
    "rename_bridge_device",
    "rename_browser",
    "request_android_usb_device_permission",
    "request_android_usb_permission",
    "resend_last_game_action",
    "resolve_lxmf_address",
    "restore_seed_identity",
    "resume_all_interfaces",
    "resume_interface",
    "retry_deferred_propagation",
    "retry_lxmf_message",
    "retry_network_migration",
    "reveal_identity_mnemonic",
    "revoke_all_browsers",
    "revoke_browser",
    "rsnode_update_cancel",
    "rsnode_update_start",
    "rsnode_update_state",
    "scan_benshi_radios",
    "scan_ble_devices",
    "send_channel_message",
    "send_lxmf_propagated",
    "send_lxmf_voice_message",
    "send_lxmf_with_attachment",
    "send_reaction",
    "set_activity_identity_protection",
    "set_android_ble_rnode_auto_resume",
    "set_announce_ratspeak_usage",
    "set_auto_announce",
    "set_ble_peer_duration",
    "set_bridge_phone_access",
    "set_bridge_share",
    "set_browser_access",
    "set_channel_hosting_enabled",
    "set_developer_mode",
    "set_hardware_lock_timeout",
    "set_identity_passcode",
    "set_identity_status",
    "set_interface_publishing",
    "set_network_ownership",
    "set_network_settings",
    "set_profile",
    "set_propagation_hosting",
    "set_propagation_hosting_options",
    "set_propagation_mode",
    "set_propagation_node",
    "set_stamp_settings",
    "set_transport_mode",
    "skip_network_migration",
    "submit_ble_rnode_passkey",
    "submit_ble_rnode_pin",
    "switch_identity",
    "sync_propagation",
    "test_shared_instance",
    "trigger_announce",
    "try_waiting_now",
    "unlock_identity",
    "update_backbone_connection",
    "update_backbone_server",
    "update_benshi_radio",
    "update_lora_interface",
    "update_tcp_connection",
    "update_tcp_server",
    "voice_answer",
    "voice_call",
    "voice_hangup",
    "voice_memo_cancel",
    "voice_memo_decode_data",
    "voice_memo_pause",
    "voice_memo_playback_session_stop",
    "voice_memo_playback_start",
    "voice_memo_start",
    "voice_memo_status",
    "voice_memo_stop",
    "voice_microphone_access",
    "voice_reject",
    "voice_restart_speaker",
    "voice_set_microphone_muted",
    "voice_set_talk",
];

pub fn class(name: &str) -> Class {
    if STORAGE.binary_search(&name).is_ok() {
        Class::Storage
    } else {
        Class::Network
    }
}

/// What `ratspeakd --offline --probe` prints: whether an offline host could
/// serve this profile now, read without writing anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Probe {
    pub ok: bool,
    /// `ok`, `agreement`, `no_identity`, `locked`, `busy` or `schema`.
    pub reason: &'static str,
}

/// Whether an offline host could serve `data_root`: Ratspeak Core's agreement
/// accepted (`core_agreed`), an identity there and not protected by a PIN or
/// key, the owner lock free, and the stored schema exactly this build's.
pub fn probe(data_root: &Path, core_agreed: bool) -> Probe {
    let verdict = |reason| Probe {
        ok: reason == "ok",
        reason,
    };
    if !core_agreed {
        return verdict("agreement");
    }
    if !ratspeak_runtime::has_identity_material(&data_root.join(".ratspeak")) {
        return verdict("no_identity");
    }
    if !matches!(ratspeak_ipc::host_running(data_root), Ok(false)) {
        return verdict("busy");
    }
    if !schema_matches(data_root) {
        return verdict("schema");
    }
    match active_protected(data_root) {
        Some(false) => verdict("ok"),
        Some(true) => verdict("locked"),
        None => verdict("no_identity"),
    }
}

/// The stored schema is exactly this build's; never writes.
pub fn schema_matches(data_root: &Path) -> bool {
    matches!(
        crate::db::adoption::stored_schema(data_root),
        Ok(Some(found)) if found == crate::db::adoption::CURRENT_SCHEMA
    )
}

/// Whether the active identity needs a PIN or a key to open; `None` with no
/// active identity. Read-only.
pub fn active_protected(data_root: &Path) -> Option<bool> {
    let conn = crate::db::open_untouched(data_root).ok().flatten()?;
    let hash: String = conn
        .query_row(
            "SELECT hash FROM identities WHERE is_active = 1 LIMIT 1",
            [],
            |row| row.get(0),
        )
        .ok()?;
    if !ratspeak_runtime::helpers::is_protocol_hash_16(&hash) {
        return None;
    }
    Some(identity_protected(data_root, &hash))
}

/// A hardware or passcode identity, as the runtime tells them at startup.
pub(crate) fn identity_protected(data_root: &Path, hash: &str) -> bool {
    let dir = data_root.join(".ratspeak").join("identities").join(hash);
    dir.join("identity.hwid").exists() || dir.join("identity.enc").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_and_disjoint() {
        for list in [STORAGE, NETWORK] {
            for pair in list.windows(2) {
                assert!(pair[0] < pair[1], "{} is out of order", pair[1]);
            }
        }
        for name in STORAGE {
            assert!(NETWORK.binary_search(name).is_err(), "{name} is in both");
        }
    }

    #[test]
    fn every_registered_command_is_classified_on_purpose() {
        let unclassified: Vec<_> = crate::registry::names()
            .into_iter()
            .filter(|name| !STORAGE.contains(name) && !NETWORK.contains(name))
            .collect();
        assert!(
            unclassified.is_empty(),
            "not classified for the offline host: {unclassified:?}"
        );
        for name in STORAGE.iter().chain(NETWORK) {
            assert!(
                crate::registry::handler(name).is_some() || matches!(*name, "api_set_foreground"),
                "{name} is classified but not registered"
            );
        }
        assert_eq!(class("no_such_command"), Class::Network);
        assert_eq!(class("send_lxmf_message"), Class::Storage);
        assert_eq!(class("voice_call"), Class::Network);
    }
}
