//! A Ratspeak app sending one attachment to a second Reticulum instance over
//! loopback TCP through a tap that reads the link request and Resource parts
//! off the wire. `link_mtu_discovery` is the process's, as
//! `Reticulum.link_mtu_discovery()` reads it, so each setting runs in its own
//! test binary.
#![allow(dead_code)]

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lxmf_core::message::LxMessageDraft;
use lxmf_core::message_api::DeliveryMethod;
use ratspeak_runtime::lxmf::{self, LxmfManager};
use rns_identity::identity::Identity;
use rns_link::link::ResourceStrategy;
use rns_runtime::destination_runtime::{DestinationRuntimeOptions, RegisteredDestination};
use rns_runtime::lifecycle::ShutdownSignal;
use rns_runtime::link_manager::DestinationAnnounceOptions;
use rns_runtime::reticulum::ReticulumHandle;
use rns_transport::messages::{TransportQuery, TransportQueryResponse};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const WAIT: Duration = Duration::from_secs(30);
pub const BASE_MTU: u32 = rns_wire::constants::MTU as u32;

#[derive(Default)]
pub struct Tap {
    pub link_request_mtus: Vec<u32>,
    pub largest_resource_part: usize,
}

/// Forward one app connection to `target`, recording what the app sends.
async fn tap_proxy(target: u16) -> (u16, Arc<Mutex<Tap>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let tap = Arc::new(Mutex::new(Tap::default()));
    let recorder = Arc::clone(&tap);
    tokio::spawn(async move {
        let (app, _) = listener.accept().await.unwrap();
        let node = TcpStream::connect(("127.0.0.1", target)).await.unwrap();
        let (mut app_rx, mut app_tx) = app.into_split();
        let (mut node_rx, mut node_tx) = node.into_split();
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut node_rx, &mut app_tx).await;
        });
        let mut deframer = rns_interface::hdlc::HdlcByteDeframer::new(1 << 20);
        let mut buf = vec![0u8; 65_536];
        loop {
            let n = match app_rx.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            if node_tx.write_all(&buf[..n]).await.is_err() {
                return;
            }
            for frame in deframer.feed(&buf[..n]) {
                let Ok((header, offset)) = rns_wire::header::PacketHeader::unpack(&frame) else {
                    continue;
                };
                let mut tap = recorder.lock().unwrap();
                if header.flags.packet_type == rns_wire::flags::PacketType::LinkRequest {
                    let request = rns_link::handshake::LinkRequestData::unpack(&frame[offset..]);
                    tap.link_request_mtus
                        .push(request.map_or(0, |request| request.signalling.mtu));
                } else if header.context == rns_wire::context::PacketContext::Resource {
                    tap.largest_resource_part = tap.largest_resource_part.max(frame.len());
                }
            }
        }
    });
    (port, tap)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Every instance makes and requires cheap stamps: the stamper is
/// process-wide, so the last config read sets it, and a debug build makes the
/// defaults slowly.
async fn reticulum(dir: &std::path::Path, reticulum: &str, interface: &str) -> ReticulumHandle {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("config"),
        format!(
            "[reticulum]\n  enable_transport = no\n  share_instance = no\n{reticulum}\n\
             [stamps]\n  destination_value = 8\n  destination_cost = 8\n  lr_cost = 6\n\n\
             [interfaces]\n  [[loopback]]\n    enabled = yes\n{interface}"
        ),
    )
    .unwrap();
    rns_runtime::reticulum::init(
        Some(dir.to_str().unwrap()),
        Some(dir.join("sockets")),
        ShutdownSignal::new(),
        Arc::new(AtomicBool::new(true)),
    )
    .await
    .unwrap()
}

/// Incompressible bytes, so the Resource keeps its size.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

fn attachment_message(
    mgr: &LxmfManager,
    dest: [u8; 16],
    bytes: Vec<u8>,
) -> lxmf_core::message_api::LxMessage {
    let attachments = rmpv::Value::Array(vec![rmpv::Value::Array(vec![
        rmpv::Value::from("noise.bin"),
        rmpv::Value::Binary(bytes),
    ])]);
    let mut encoded = Vec::new();
    rmpv::encode::write_value(&mut encoded, &attachments).unwrap();
    let mut draft = LxMessageDraft::new(
        dest,
        mgr.lxmf_dest_hash,
        "",
        "attachment",
        DeliveryMethod::Direct,
    )
    .unwrap();
    draft
        .set_msgpack_field(lxmf_core::constants::FIELD_FILE_ATTACHMENTS, encoded)
        .unwrap();
    let signed = draft
        .sign(&mgr.identity.get_signing_key().unwrap())
        .unwrap();
    let stamp = signed.generate_recipient_stamp().unwrap();
    signed.finalize(stamp).unwrap()
}

/// Send one attachment from a fresh app instance through a tap; return what
/// the tap saw and the next-hop hardware MTU the app's Transport reports.
async fn send_through_tap(
    work: &std::path::Path,
    node_port: u16,
    discovery: bool,
    responder: &RegisteredDestination,
    responder_key: [u8; 64],
) -> (Tap, Option<u32>) {
    let (port, tap) = tap_proxy(node_port).await;
    let rns = reticulum(
        &work.join("rns"),
        &format!(
            "  link_mtu_discovery = {}\n",
            if discovery { "yes" } else { "no" }
        ),
        &format!(
            "    type = TCPClientInterface\n    target_host = 127.0.0.1\n    target_port = {port}\n"
        ),
    )
    .await;
    let dest = responder.handle.destination_hash();

    let deadline = Instant::now() + WAIT;
    let entries = loop {
        let _ = responder
            .handle
            .announce(DestinationAnnounceOptions::default())
            .await;
        if let Some(TransportQueryResponse::PathTable(entries)) =
            rns.query_transport(TransportQuery::GetPathTable).await
            && entries.iter().any(|entry| entry.hash == dest)
        {
            break entries;
        }
        assert!(Instant::now() < deadline, "no path to the responder");
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    let hardware_mtu = rns.next_hop_hardware_mtu(dest).await.unwrap();

    let app_root = work.join("app");
    lxmf::initialize_storage_namespace(&app_root).unwrap();
    let mut mgr = LxmfManager::load_or_create(&app_root, None, None).unwrap();
    mgr.router.set_transport(rns.transport_tx.clone());
    mgr.set_delivery_timing_owner(rns.clone());
    mgr.known_identities
        .insert(hex::encode(dest), responder_key);
    mgr.replace_route_hops_from_path_table(&entries);

    let message = attachment_message(&mgr, dest, noise(64 * 1024));
    let id = hex::encode(message.message_id());
    mgr.router.try_send(message).unwrap();
    let deadline = Instant::now() + WAIT;
    'delivery: loop {
        for (msg, step) in mgr.tick() {
            assert!(!(msg == id && step == "failed"), "Direct delivery failed");
            if msg == id && step == "delivered" {
                break 'delivery;
            }
        }
        assert!(Instant::now() < deadline, "attachment not delivered");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    rns.shutdown.trigger();
    let tap = std::mem::take(&mut *tap.lock().unwrap());
    (tap, hardware_mtu)
}

/// One node and one app instance, both with `link_mtu_discovery = discovery`.
pub async fn send_one(discovery: bool) -> (Tap, Option<u32>) {
    let work = tempfile::tempdir().unwrap();
    let node_port = free_port();
    let setting = format!(
        "  link_mtu_discovery = {}\n",
        if discovery { "yes" } else { "no" }
    );
    let node = reticulum(
        &work.path().join("node"),
        &setting,
        &format!(
            "    type = TCPServerInterface\n    listen_ip = 127.0.0.1\n    listen_port = {node_port}\n"
        ),
    )
    .await;
    let identity = Identity::new();
    let responder_key = identity.get_public_key();
    let mut responder = RegisteredDestination::register(
        node.transport_tx.clone(),
        identity,
        "lxmf.delivery",
        DestinationRuntimeOptions {
            resource_strategy: ResourceStrategy::AcceptAll,
            proof_strategy: rns_identity::destination::ProofStrategy::ProveAll,
            ..DestinationRuntimeOptions::default()
        },
    )
    .await
    .unwrap();
    let mut completions = std::mem::replace(
        &mut responder.events.resource_completions,
        tokio::sync::mpsc::channel(1).1,
    );
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    tokio::spawn(async move {
        while let Some(completion) = completions.recv().await {
            sink.lock().unwrap().push(completion.data.len());
        }
    });
    let sent = send_through_tap(
        &work.path().join("app"),
        node_port,
        discovery,
        &responder,
        responder_key,
    )
    .await;
    assert_eq!(received.lock().unwrap().len(), 1);
    node.shutdown.trigger();
    sent
}
