//! Adopting a Ratspeak 1.x profile through the host: only with consent, one
//! owner record while it holds the profile, the reason left behind when it
//! cannot open it, the one-time notice, one identity creation, a PIN identity,
//! and a record a stopped update left.

use std::path::Path;

use ratspeak_host::host::{Host, HostOptions, is_legacy_profile};
use ratspeak_ipc::owner::{self, Phase};
use ratspeak_ipc_client::{CallReply, ClientKind, HostClient};
use serde_json::{Value, json};

/// Ratspeak 1.0.36's profile (schema 46), in WAL mode as 1.0.36 leaves it.
fn production_profile(root: &Path) {
    let dir = root.join(".ratspeak");
    std::fs::create_dir_all(&dir).unwrap();
    let conn = rusqlite::Connection::open(dir.join("ratspeak.db")).unwrap();
    conn.execute_batch(include_str!(
        "../../ratspeak-db/tests/fixtures/production-1.0.36.sql"
    ))
    .unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
}

fn options(root: &Path, adopt: bool) -> HostOptions {
    HostOptions {
        adopt_legacy: adopt,
        ..HostOptions::at(ratspeak_ipc::Endpoint::for_data_root(root))
    }
}

async fn start(root: &Path, adopt: bool) -> Result<Host, ratspeak_host::host::HostError> {
    Host::start_with_options(
        root.to_path_buf(),
        "test",
        ratspeak_host::HostLimits::desktop(),
        options(root, adopt),
    )
    .await
}

async fn json(client: &HostClient, name: &str, payload: Value) -> Value {
    match client.call(name, payload).await.unwrap() {
        CallReply::Json(value) => value,
        CallReply::Binary(_) => panic!("{name} replied with bytes"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_1x_profile_is_adopted_only_with_consent_and_said_once() {
    let root = tempfile::tempdir().unwrap();
    production_profile(root.path());
    let db = root.path().join(".ratspeak/ratspeak.db");
    let bytes = std::fs::read(&db).unwrap();

    // A host nobody asked to adopt leaves 1.x data exactly as it was, and says why.
    let Err(error) = start(root.path(), false).await else {
        panic!("a 1.x profile opened without consent");
    };
    assert!(is_legacy_profile(&error), "{error}");
    assert_eq!(std::fs::read(&db).unwrap(), bytes);
    let failure = owner::read_failure(root.path()).expect("the reason is left behind");
    assert_eq!(
        (failure.reason.as_str(), failure.schema),
        ("legacy_profile", Some(46))
    );
    assert!(
        owner::read_owner(root.path()).is_none(),
        "no owner once it gave up"
    );

    // Ratspeak Core's host adopts it, and holds it under its owner record.
    let host = start(root.path(), true).await.unwrap();
    let record = owner::read_owner(root.path()).expect("the owner record");
    assert_eq!(
        (record.pid, record.phase),
        (std::process::id(), Phase::Serving)
    );
    assert!(
        owner::read_failure(root.path()).is_none(),
        "a start clears the last failure"
    );

    let (network, _events) = HostClient::connect(host.endpoint(), ClientKind::NetworkApp, "test")
        .await
        .unwrap();
    let (messenger, _messages) =
        HostClient::connect(host.endpoint(), ClientKind::Messenger, "test")
            .await
            .unwrap();
    let info = json(&messenger, "host_info", json!({})).await;
    assert_eq!(info["schema"], 100);
    assert_eq!(info["core_version"], ratspeak_common::display_version());
    assert_eq!(info["adoption"]["state"], "done");
    assert_eq!(info["adoption"]["from_schema"], 46);
    assert_eq!(info["adoption"]["notice"], true);
    assert!(info["adoption"]["copy_until"].as_u64().is_some());

    // The messenger marks the notice seen, for every app.
    json(&messenger, "api_adoption_notice_seen", json!({})).await;
    let info = json(&network, "host_info", json!({})).await;
    assert_eq!(info["adoption"]["notice"], false);

    drop((network, messenger));
    host.stop().await;
    assert!(owner::read_owner(root.path()).is_none(), "removed on stop");
}

/// Any failed start leaves a record a person can copy: what failed and where
/// in the profile, never where the profile is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_failure_leaves_a_detail_without_the_profiles_location() {
    let root = tempfile::tempdir().unwrap();
    let host = start(root.path(), false).await.unwrap();
    host.stop().await;
    // An identity whose key went missing with its folders.
    let hash = "0123456789abcdef0123456789abcdef";
    std::fs::write(
        root.path()
            .join(format!(".ratspeak/identities/{hash}.namespace-ready")),
        b"ratspeak-identity-namespace-v1\n",
    )
    .unwrap();
    let Err(error) = start(root.path(), false).await else {
        panic!("started without the identity's key");
    };
    let failure = owner::read_failure(root.path()).expect("the reason is left behind");
    assert_eq!(failure.reason, "storage");
    let detail = failure.detail.expect("a detail");
    for part in [
        "stage=storage",
        "kind=NotFound",
        "schema=100",
        "identities=1",
        "version=test",
    ] {
        assert!(detail.contains(part), "{part}: {detail}");
    }
    assert!(
        detail.contains(&format!(".ratspeak/identities/{}: ", &hash[..8]))
            && !detail.contains(hash),
        "{detail}"
    );
    let location = root.path().to_string_lossy().into_owned();
    assert!(
        !detail.contains(&location) && !detail.contains(" /"),
        "{detail}"
    );
    assert!(error.to_string().contains(hash));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_profile_has_no_adoption_and_needs_no_consent() {
    let root = tempfile::tempdir().unwrap();
    let host = start(root.path(), false).await.unwrap();
    let (client, _events) = HostClient::connect(host.endpoint(), ClientKind::Messenger, "test")
        .await
        .unwrap();
    let info = json(&client, "host_info", json!({})).await;
    assert_eq!(info["adoption"], json!({ "state": "none" }));
    drop(client);
    host.stop().await;
}

/// One identity creation per profile, even when none is active.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_welcome_creates_no_second_identity_beside_an_inactive_one() {
    let root = tempfile::tempdir().unwrap();
    let host = start(root.path(), false).await.unwrap();
    let (network, _events) = HostClient::connect(host.endpoint(), ClientKind::NetworkApp, "test")
        .await
        .unwrap();
    let created = json(
        &network,
        "api_setup_create",
        json!({ "displayName": "Ada" }),
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    let hash = created["identity_hash"].as_str().unwrap().to_owned();
    // An identity left saved but not in use, as an older build or a switch-away leaves it.
    ratspeak_host::db::deactivate_identity(&host.state.db, &hash).unwrap();
    let again = network
        .call("api_setup_create", json!({ "displayName": "Bea" }))
        .await;
    let error = again.expect_err("a second identity was created");
    assert_eq!(error.code, ratspeak_ipc::codes::CONFLICT, "{error:?}");
    assert_eq!(
        ratspeak_host::db::get_all_identities(&host.state.db).len(),
        1
    );
    drop(network);
    host.stop().await;
}

/// Never two writers: while another process holds the lock (Ratspeak 1.x), even
/// a host allowed to adopt changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_profile_is_never_adopted() {
    let root = tempfile::tempdir().unwrap();
    production_profile(root.path());
    let db = root.path().join(".ratspeak/ratspeak.db");
    let bytes = std::fs::read(&db).unwrap();
    // An independent handle stands in for Ratspeak 1.1's process.
    let lock = std::fs::File::create(root.path().join(ratspeak_ipc::OWNER_LOCK_FILE)).unwrap();
    lock.try_lock().unwrap();
    let Err(error) = start(root.path(), true).await else {
        panic!("adopted beside another owner");
    };
    assert!(ratspeak_host::host::is_profile_busy(&error), "{error}");
    assert_eq!(std::fs::read(&db).unwrap(), bytes);
    assert!(!root.path().join(".ratspeak/backups").exists());
    assert!(owner::read_owner(root.path()).is_none());
    assert!(
        owner::read_failure(root.path()).is_none(),
        "a busy profile is not the host's to mark"
    );
}

/// A PIN-protected identity needs no PIN to update: its vault is saved and
/// kept as it is, and the identity waits locked for its PIN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_identity_is_adopted_without_its_pin() {
    let root = tempfile::tempdir().unwrap();
    production_profile(root.path());
    let identity = root
        .path()
        .join(".ratspeak/identities/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1");
    std::fs::create_dir_all(&identity).unwrap();
    let vault = br#"{"version":1,"kdf":"argon2id","token":"sealed"}"#;
    std::fs::write(identity.join("identity.enc"), vault).unwrap();

    let host = start(root.path(), true).await.unwrap();
    assert_eq!(
        owner::read_owner(root.path()).unwrap().phase,
        Phase::Serving
    );
    assert_eq!(std::fs::read(identity.join("identity.enc")).unwrap(), vault);
    let saved = root.path().join(format!(
        ".ratspeak/{}/identities/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1/identity.enc",
        ratspeak_host::db::adoption::COPY_DIR
    ));
    assert_eq!(std::fs::read(saved).unwrap(), vault);
    let (client, _events) = HostClient::connect(host.endpoint(), ClientKind::NetworkApp, "test")
        .await
        .unwrap();
    let info = json(&client, "host_info", json!({})).await;
    assert_eq!(info["adoption"]["state"], "done");
    assert_eq!(info["identity"]["locked"], true, "{info}");
    drop(client);
    host.stop().await;
}

/// A host stopped mid-update (a restart, a logout) leaves its record. Once its
/// pid names another process, Ratspeak 1.1 holding the profile reads as 1.1,
/// never as an update that is still saving its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_left_mid_update_never_hides_ratspeak_1x() {
    let root = tempfile::tempdir().unwrap();
    production_profile(root.path());
    let left = owner::OwnerRecord {
        app: "ratspeakd".into(),
        version: "1.0.1".into(),
        // Now this test's process, which started after the record was written.
        pid: std::process::id(),
        phase: Phase::Adopting,
        stage: Some("copy".into()),
        bytes: None,
    };
    owner::write_owner(root.path(), &left).unwrap();
    std::fs::File::options()
        .write(true)
        .open(root.path().join(owner::OWNER_RECORD_FILE))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    let lock = std::fs::File::create(root.path().join(ratspeak_ipc::OWNER_LOCK_FILE)).unwrap();
    lock.try_lock().unwrap();
    assert_eq!(owner::holder(root.path()).unwrap(), owner::Holder::OldApp);

    // Once 1.1 quits, the update starts over and finishes.
    drop(lock);
    assert_eq!(owner::holder(root.path()).unwrap(), owner::Holder::Nobody);
    let host = start(root.path(), true).await.unwrap();
    assert_eq!(
        owner::read_owner(root.path()).unwrap().phase,
        Phase::Serving
    );
    host.stop().await;
}
