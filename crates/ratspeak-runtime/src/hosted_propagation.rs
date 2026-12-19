//! Hosted relay admission. Packet proofs follow durable storage; Resource
//! proofs retain their transport-only meaning.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use lxmf_core::propagation_node::{
    PropagationAdmission, PropagationAdmissionOutcome, PropagationAdmissionWaiter, PropagationNode,
    ValidatedOpaquePropagationBlob,
};
use rns_runtime::lifecycle::ShutdownSignal;
use rns_runtime::link_manager::{InboundLinkPacket, LinkPacketReceipt, LinkPacketRejection};
use rns_runtime::link_manager::{
    LinkManager, LinkManagerAccountingEvent, LinkManagerCommand, LinkResourceConclusion,
    LinkResourceEvent,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::AppState;

const MAX_RESOURCE_BYTES: usize = lxmf_core::admission::MAX_RETAINED_DOWNLOAD_BYTES;
pub(crate) struct ResourceOwner {
    original: [u8; 32],
    _permit: OwnedSemaphorePermit,
}
type ResourceOwners = Arc<Mutex<HashMap<[u8; 16], Arc<ResourceOwner>>>>;
type LinkIdentities = Arc<Mutex<HashMap<[u8; 16], [u8; 16]>>>;

/// Python `throttled_peers`: an identified sender of invalid stamps, by its
/// propagation destination, is answered THROTTLED on `/offer` until the deadline.
#[derive(Clone, Default)]
pub(crate) struct Throttles(Arc<Mutex<HashMap<[u8; 16], Instant>>>);

impl Throttles {
    fn throttle(&self, remote: [u8; 16], now: Instant) {
        if let Ok(mut throttles) = self.0.lock() {
            throttles.retain(|_, until| *until > now);
            throttles.insert(
                remote,
                now + Duration::from_secs(lxmf_core::constants::PN_STAMP_THROTTLE),
            );
        }
    }

    pub(crate) fn is_throttled(&self, remote: &[u8; 16], now: Instant) -> bool {
        let Ok(mut throttles) = self.0.lock() else {
            return false;
        };
        match throttles.get(remote) {
            Some(until) if *until > now => true,
            Some(_) => {
                throttles.remove(remote);
                false
            }
            None => false,
        }
    }
}

/// What the hosted ingest needs of the inbox's Links: who is on each, a way
/// to tear one down, and the senders it throttles.
pub(crate) struct LinkControl {
    pub(crate) identities: LinkIdentities,
    pub(crate) commands: mpsc::Sender<LinkManagerCommand>,
    pub(crate) throttles: Throttles,
}
fn resource_slots() -> &'static Arc<Semaphore> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(3)))
}

pub(crate) fn install_resource_admission(
    manager: &mut LinkManager,
    state: &Arc<AppState>,
) -> ResourceOwners {
    let owners: ResourceOwners = Arc::new(Mutex::new(HashMap::new()));
    let accept_owners = owners.clone();
    let identities = manager.link_identities_handle();
    let state = Arc::downgrade(state);
    manager.set_resource_strategy(rns_runtime::prelude::ResourceStrategy::AcceptApp);
    manager.set_resource_accept_handler(move |link, advertisement| {
        let Some(state) = state.upgrade() else {
            return false;
        };
        if !state.effective_propagation_hosting() {
            return false;
        }
        // A deposit carries the app flag; a sync must come from a chosen peer.
        if !advertisement.flags.app_flag {
            let remote = identities
                .lock()
                .ok()
                .and_then(|identities| identities.get(&link).copied());
            if !crate::hosted_sync_allowed(&state, remote.as_ref()) {
                return false;
            }
        }
        if crate::inbound_resource_admission_bytes(
            advertisement.data_size,
            advertisement.total_segments,
            MAX_RESOURCE_BYTES,
        )
        .is_none()
        {
            return false;
        }
        let original = advertisement.original_hash;
        let Ok(mut owners) = accept_owners.lock() else {
            return false;
        };
        if let Some(owner) = owners.get(&link) {
            return owner.original == original;
        }
        let Ok(permit) = resource_slots().clone().try_acquire_owned() else {
            return false;
        };
        owners.insert(
            link,
            Arc::new(ResourceOwner {
                original,
                _permit: permit,
            }),
        );
        true
    });
    owners
}

fn worker_slots() -> &'static Arc<Semaphore> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(4)))
}
fn active_hosts() -> &'static Arc<tokio::sync::RwLock<()>> {
    static HOSTS: OnceLock<Arc<tokio::sync::RwLock<()>>> = OnceLock::new();
    HOSTS.get_or_init(|| Arc::new(tokio::sync::RwLock::new(())))
}
pub(crate) async fn quiesce() -> tokio::sync::OwnedRwLockWriteGuard<()> {
    active_hosts().clone().write_owned().await
}

struct GetLease {
    state: Arc<AppState>,
    generation: u64,
    _host: tokio::sync::OwnedRwLockReadGuard<()>,
}
impl GetLease {
    fn acquire(state: &Arc<AppState>, generation: u64) -> Option<Self> {
        let lease = Self {
            state: state.clone(),
            generation,
            _host: active_hosts().clone().try_read_owned().ok()?,
        };
        lease.is_current().then_some(lease)
    }
    fn is_current(&self) -> bool {
        self.state.current_identity_session_generation() == self.generation
            && self.state.effective_propagation_hosting()
            && self
                .state
                .session_shutdown
                .read()
                .is_ok_and(|shutdown| !shutdown.is_triggered())
    }
}

/// The Link loop only captures the already-budgeted request. All planning,
/// native purge barriers and validated file reads run on its bounded worker.
/// The host read lease joins actual work before migration or identity teardown.
pub(crate) fn install_get_handler(
    manager: &mut LinkManager,
    state: &Arc<AppState>,
    node: Arc<Mutex<PropagationNode>>,
    response_limit: usize,
) -> bool {
    let generation = state.current_identity_session_generation();
    let state = Arc::downgrade(state);
    manager.register_deferred_request_handler(
        lxmf_core::constants::MESSAGE_GET_PATH,
        rns_identity::destination::AllowPolicy::AllowAll,
        None,
        false,
        response_limit,
        move |request, responder| {
            let Some(state) = state.upgrade() else {
                return;
            };
            let Some(lease) = GetLease::acquire(&state, generation) else {
                return;
            };
            let Some(identity) = request.remote_identity else {
                // LXMRouter.message_get_request: the client is told to identify.
                let mut reply = Vec::new();
                let error = lxmf_core::constants::PeerError::NoIdentity as u64;
                if rmpv::encode::write_value(&mut reply, &rmpv::Value::from(error)).is_ok() {
                    drop(
                        responder
                            .respond(rns_runtime::link_manager::RequestOutcome::ReplyValue(reply)),
                    );
                }
                return;
            };
            let destination = rns_identity::destination::Destination::hash_from_name_and_identity(
                ratspeak_common::LXMF_DELIVERY_APP_NAME,
                Some(&identity.hash),
            );
            let node = node.clone();
            tokio::task::spawn_blocking(move || {
                if !lease.is_current() || responder.is_cancelled() {
                    return;
                }
                let limit = responder.response_byte_limit();
                let action = match node.lock() {
                    Ok(mut node) => {
                        node.handle_get_request_bounded(&request.data, &destination, limit)
                    }
                    Err(_) => return,
                };
                let (response, _) = action.into_response_with_served_count_bounded(limit);
                if lease.is_current() && !responder.is_cancelled() {
                    drop(
                        responder.respond(rns_runtime::link_manager::RequestOutcome::ReplyValue(
                            response,
                        )),
                    );
                }
            });
        },
    )
}

struct Job {
    link: [u8; 16],
    data: Bytes,
    receipt: Option<LinkPacketReceipt>,
    _resource: Option<Arc<ResourceOwner>>,
    /// An identified sender's propagation destination, for a Resource.
    remote: Option<[u8; 16]>,
    /// Entries stored before the batch waited on another writer.
    stored: Vec<[u8; 32]>,
}
/// Messages in a batch: every validated one with its size, those newly
/// stored, and how many failed stamp validation.
#[derive(Default)]
struct Admitted {
    validated: Vec<([u8; 32], u64)>,
    stored: Vec<[u8; 32]>,
    invalid: usize,
}
enum Outcome {
    Stored(Admitted),
    Unavailable,
    Pending(PropagationAdmissionWaiter, Vec<[u8; 32]>),
}

fn execute(node: &Arc<Mutex<PropagationNode>>, data: &Bytes) -> Outcome {
    let cost = match node.lock() {
        Ok(node) if node.is_durable() => node.min_stamp_cost(),
        _ => return Outcome::Unavailable,
    };
    let Ok((_, entries)) = lxmf_core::message_api::LxMessage::unpack_propagation_wrapper_owned(
        data.clone(),
        MAX_RESOURCE_BYTES,
    ) else {
        return Outcome::Unavailable;
    };
    // validate_pn_stamps: each entry on its own, before any is reserved; the
    // valid ones are stored and the rest counted.
    let total = entries.len();
    let validated = entries
        .into_iter()
        .filter_map(|entry| ValidatedOpaquePropagationBlob::validate(entry, cost))
        .collect::<Vec<_>>();
    let mut admitted = Admitted {
        validated: validated
            .iter()
            .map(|blob| (blob.transient_id(), blob.len().saturating_sub(32) as u64))
            .collect(),
        stored: Vec::new(),
        invalid: total - validated.len(),
    };
    for blob in validated {
        let plan = match node.lock() {
            Ok(mut node) => node.plan_opaque_admission(blob),
            Err(_) => return Outcome::Unavailable,
        };
        let plan = match plan {
            PropagationAdmission::Reserved(plan) => plan,
            PropagationAdmission::CommittedDuplicate(check) => {
                if check.verify().is_err() {
                    return Outcome::Unavailable;
                }
                continue;
            }
            PropagationAdmission::Pending(waiter) => {
                return Outcome::Pending(waiter, admitted.stored);
            }
            // Processed before and no longer stored: accepted, nothing written.
            PropagationAdmission::AlreadyProcessed => continue,
            PropagationAdmission::Rejected => return Outcome::Unavailable,
        };
        let tid = plan.transient_id();
        let size = plan.size();
        match plan.persist() {
            Ok(persisted) => {
                if !node
                    .lock()
                    .is_ok_and(|mut node| node.commit_store_write(persisted))
                {
                    return Outcome::Unavailable;
                }
                admitted.stored.push(tid);
            }
            Err(_) => {
                if let Ok(mut node) = node.lock() {
                    node.abort_store_write(&tid, size);
                }
                tracing::warn!(
                    reason = "deposit_not_committed",
                    "hosted propagation deposit was not durably committed"
                );
                return Outcome::Unavailable;
            }
        }
    }
    Outcome::Stored(admitted)
}

/// `propagation_resource_concluded` and `lxmf_propagation` for the hosted
/// inbox's peering: an identified sender's handled messages and autopeering,
/// and each newly stored message queued for the other peers.
fn report_admitted(state: &AppState, remote: Option<[u8; 16]>, admitted: Admitted) {
    let Ok(mut lxmf) = state.lxmf.lock() else {
        return;
    };
    let Some(manager) = lxmf.as_mut() else {
        return;
    };
    let Some(peering) = manager.peering.as_mut() else {
        return;
    };
    let from_peer = remote.filter(|remote| manager.router.peers.contains_key(remote));
    if let Some(remote) = remote {
        peering.on_peer_resource_concluded(&manager.router, remote);
        peering.on_peer_messages_validated(&mut manager.router, remote, &admitted.validated);
    }
    for transient_id in admitted.stored {
        peering.on_message_stored(transient_id, from_peer);
    }
}

/// Four actual blocking workers, FIFO per Link and round-robin between Links.
/// All queue and worker owners retain RNS receipt or Resource admission leases.
pub(crate) async fn run(
    state: Arc<AppState>,
    node: Arc<Mutex<PropagationNode>>,
    mut packets: mpsc::Receiver<InboundLinkPacket>,
    mut resources: mpsc::UnboundedReceiver<LinkManagerAccountingEvent>,
    owners: ResourceOwners,
    control: LinkControl,
    shutdown: ShutdownSignal,
) {
    let LinkControl {
        identities,
        commands,
        throttles,
    } = control;
    let _host = active_hosts().clone().read_owned().await;
    if shutdown.is_triggered() {
        return;
    }
    let generation = state.current_identity_session_generation();
    let mut queues: HashMap<[u8; 16], VecDeque<Job>> = HashMap::new();
    let mut ready = VecDeque::new();
    let mut workers = tokio::task::JoinSet::new();
    let mut pending = tokio::task::JoinSet::new();
    let mut stopping = false;
    loop {
        while !stopping && workers.len() < 4 {
            let Ok(permit) = worker_slots().clone().try_acquire_owned() else {
                break;
            };
            let Some(link) = ready.pop_front() else {
                break;
            };
            let Some(queue) = queues.get_mut(&link) else {
                continue;
            };
            let Some(job) = queue.pop_front() else {
                continue;
            };
            if queue.is_empty() {
                queues.remove(&link);
            } else {
                ready.push_back(link);
            }
            let node = node.clone();
            let state = state.clone();
            workers.spawn_blocking(move || {
                let _worker = permit;
                let outcome = if state.current_identity_session_generation() == generation
                    && state.effective_propagation_hosting()
                {
                    execute(&node, &job.data)
                } else {
                    Outcome::Unavailable
                };
                (job, outcome)
            });
        }
        if stopping && workers.is_empty() {
            break;
        }
        let job = tokio::select! {
            biased;
            _ = shutdown.wait(), if !stopping => { stopping=true; queues.clear(); ready.clear(); pending.abort_all(); if let Ok(mut owners)=owners.lock(){owners.clear();} None },
            finished = workers.join_next(), if !workers.is_empty() => {
                if let Some(Ok((mut job, outcome))) = finished {
                    let mut outcome = if let Outcome::Pending(waiter, stored) = outcome {
                        job.stored.extend(stored);
                        if !stopping {
                            pending.spawn(async move { let result=waiter.wait().await; (job,result) });
                        }
                        continue;
                    } else { outcome };
                    let current = !stopping && !shutdown.is_triggered() && state.current_identity_session_generation()==generation && state.effective_propagation_hosting();
                    let invalid = match &outcome { Outcome::Stored(admitted) => admitted.invalid, _ => 0 };
                    if current && let Outcome::Stored(admitted) = &mut outcome {
                        let mut admitted = std::mem::take(admitted);
                        admitted.stored.append(&mut job.stored);
                        report_admitted(&state, job.remote, admitted);
                    }
                    if current {
                        match (job.receipt, outcome) {
                            // propagation_packet: the valid ones stored, an invalid stamp rejects and closes.
                            (Some(receipt), Outcome::Stored(_)) if invalid > 0 => { drop(receipt.reject_and_close(LinkPacketRejection::InvalidPropagationStamp)); }
                            (Some(receipt), Outcome::Stored(_)) => { drop(receipt.accept()); }
                            (Some(receipt), Outcome::Unavailable) => { drop(receipt.close_without_proof()); }
                            (_, Outcome::Pending(..)) => unreachable!("waiter moved into pending set"),
                            // propagation_resource_concluded: tear the Link down, throttle an identified sender.
                            (None, Outcome::Stored(_)) if invalid > 0 => {
                                tracing::info!(invalid, "hosted inbox transfer contained invalid stamps");
                                drop(commands.try_send(LinkManagerCommand::CloseLink { link_id: job.link, reason: rns_link::link::CloseReason::DestinationClosed, send_teardown: true }));
                                if let Some(remote) = job.remote { throttles.throttle(remote, Instant::now()); }
                            }
                            (None, _) => {}
                        }
                    }
                    // The payload lease stays alive through resolution and
                    // drops only now, after the actual storage worker exited.
                }
                None
            },
            item = pending.join_next(), if !pending.is_empty() && !stopping => {
                match item {
                    Some(Ok((job,PropagationAdmissionOutcome::Committed))) => Some(job),
                    Some(Ok((job,PropagationAdmissionOutcome::Failed))) => {
                        // What the batch stored before it waited is still distributed.
                        report_admitted(&state, None, Admitted { stored: job.stored, ..Admitted::default() });
                        if let Some(receipt)=job.receipt { drop(receipt.close_without_proof()); }
                        None
                    },
                    _ => None,
                }
            },
            _ = worker_slots().acquire(), if !stopping && !ready.is_empty() && workers.len()<4 => None,
            packet=packets.recv(), if !stopping => match packet {
                Some(packet) => { let link=packet.link_id(); let (data,receipt)=packet.into_parts(); Some(Job {link,data,receipt,_resource:None,remote:None,stored:Vec::new()}) },
                None => { stopping=true; queues.clear(); ready.clear(); None },
            },
            event=resources.recv(), if !stopping => match event {
                Some(LinkManagerAccountingEvent::ResourceCompletion(completion)) => {
                    let owner=owners.lock().ok().and_then(|mut owners|owners.remove(&completion.link_id));
                    let remote=identities.lock().ok().and_then(|identities|identities.get(&completion.link_id).copied()).map(|identity|{
                        rns_identity::destination::Destination::hash_from_name_and_identity(ratspeak_common::LXMF_PROPAGATION_APP_NAME, Some(&identity))
                    });
                    owner.map(|owner|Job {link:completion.link_id,data:Bytes::from(completion.data),receipt:None,_resource:Some(owner),remote,stored:Vec::new()})
                },
                Some(LinkManagerAccountingEvent::LinkClosed {link_id}) => {if let Ok(mut owners)=owners.lock(){owners.remove(&link_id);}None},
                Some(LinkManagerAccountingEvent::ResourceEvent(LinkResourceEvent::Concluded {link_id,conclusion,direction:rns_runtime::link_manager::LinkResourceDirection::Inbound,..})) => {
                    if !matches!(conclusion,LinkResourceConclusion::Complete) && let Ok(mut owners)=owners.lock(){owners.remove(&link_id);} None
                },
                Some(_) => None,
                None => {stopping=true;queues.clear();ready.clear();None},
            },
        };
        if let Some(job) = job {
            let queue = queues.entry(job.link).or_default();
            if queue.is_empty() {
                ready.push_back(job.link);
            }
            queue.push_back(job);
        }
    }
}

#[cfg(test)]
pub(crate) mod get_tests {
    use super::*;
    use std::sync::atomic::Ordering;
    pub(crate) static GET_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    fn ready_state() -> Arc<AppState> {
        let (state, _) = crate::inbound_pipeline_tests::pipeline_state();
        state
            .propagation_node_hosting_enabled
            .store(true, Ordering::Relaxed);
        state.set_propagation_host_readiness(
            "fixture".into(),
            state.current_identity_session_generation(),
            crate::state::PropagationHostReadiness::Ready,
            None,
        );
        state
    }
    #[tokio::test(flavor = "current_thread")]
    async fn hosted_get_quiescence_joins_cancelled_blocking_work_and_invalidates_generation() {
        let _test = GET_TEST_LOCK.lock().await;
        let state = ready_state();
        let lease = GetLease::acquire(&state, state.current_identity_session_generation()).unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            assert!(
                !lease.is_current(),
                "old generation cannot publish response"
            );
            drop(lease);
            finished_tx.send(()).unwrap();
        });
        started_rx.await.unwrap();
        worker.abort(); // Already-running native work must keep its lifecycle lease.
        state.bump_identity_session_generation();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), quiesce())
                .await
                .is_err()
        );
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        release_tx.send(()).unwrap();
        finished_rx.await.unwrap();
        let _stopped = tokio::time::timeout(std::time::Duration::from_secs(5), quiesce())
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn hosted_get_requires_current_ready_enabled_host() {
        let _test = GET_TEST_LOCK.lock().await;
        let state = ready_state();
        let old = state.current_identity_session_generation();
        assert!(GetLease::acquire(&state, old).is_some());
        state
            .propagation_node_hosting_enabled
            .store(false, Ordering::Relaxed);
        assert!(GetLease::acquire(&state, old).is_none());
        state
            .propagation_node_hosting_enabled
            .store(true, Ordering::Relaxed);
        state.bump_identity_session_generation();
        assert!(GetLease::acquire(&state, old).is_none());
        assert!(GetLease::acquire(&state, state.current_identity_session_generation()).is_none());
    }
}

#[cfg(test)]
mod ingest_tests {
    use super::*;
    use lxmf_core::propagation_node::PropagationNodeConfig;
    use lxmf_core::stamper::{StampControl, generate_stamp, stamp_valid};

    fn entry(index: u8, valid: bool) -> Vec<u8> {
        let mut data = vec![0xD0; 16];
        data.resize(200, index);
        let tid = rns_crypto::sha::full_hash(&data);
        let stamp = if valid {
            generate_stamp(&tid, 8.0, 0, &StampControl::default())
                .unwrap()
                .unwrap()
                .0
        } else {
            (0u64..)
                .map(|n| {
                    let mut stamp = [0; 32];
                    stamp[..8].copy_from_slice(&n.to_be_bytes());
                    stamp
                })
                .find(|stamp| !stamp_valid(stamp, 8.0, &tid))
                .unwrap()
        };
        [data, stamp.to_vec()].concat()
    }

    /// propagation_resource_concluded stores the entries whose stamps
    /// validate and counts the rest.
    #[test]
    fn a_batch_with_an_invalid_stamp_stores_its_valid_entries() {
        let storage = tempfile::tempdir().unwrap();
        let node = Arc::new(Mutex::new(
            PropagationNode::with_storage(
                PropagationNodeConfig {
                    min_stamp_cost: 8.0,
                    ..Default::default()
                },
                [0xA1; 16],
                storage.path().join("messages"),
            )
            .unwrap(),
        ));
        let (good, bad) = (entry(1, true), entry(2, false));
        let batch = rmpv::Value::Array(vec![
            rmpv::Value::F64(1.0),
            rmpv::Value::Array(vec![
                rmpv::Value::Binary(bad.clone()),
                rmpv::Value::Binary(good.clone()),
            ]),
        ]);
        let mut data = Vec::new();
        rmpv::encode::write_value(&mut data, &batch).unwrap();
        let Outcome::Stored(admitted) = execute(&node, &Bytes::from(data)) else {
            panic!("the valid entry is stored");
        };
        let good_id = rns_crypto::sha::full_hash(&good[..good.len() - 32]);
        assert_eq!(admitted.invalid, 1);
        assert_eq!(admitted.stored, vec![good_id]);
        assert_eq!(admitted.validated, vec![(good_id, 200)]);
        assert!(node.lock().unwrap().contains(&good_id));
        assert_eq!(node.lock().unwrap().message_count(), 1);
    }

    #[test]
    fn a_throttled_sender_is_refused_until_pn_stamp_throttle_passes() {
        let throttles = Throttles::default();
        let now = Instant::now();
        let after = Duration::from_secs(lxmf_core::constants::PN_STAMP_THROTTLE);
        assert!(!throttles.is_throttled(&[1; 16], now));
        throttles.throttle([1; 16], now);
        assert!(throttles.is_throttled(&[1; 16], now + after - Duration::from_secs(1)));
        assert!(!throttles.is_throttled(&[2; 16], now));
        assert!(!throttles.is_throttled(&[1; 16], now + after));
        assert!(throttles.0.lock().unwrap().is_empty());
    }
}
