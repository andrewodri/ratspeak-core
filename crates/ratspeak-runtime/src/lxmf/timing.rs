//! Bounded asynchronous observations from the actual local/shared route owner.
use super::*;
use rns_runtime::reticulum::ReticulumHandle;

const MAX_OBSERVATIONS: usize = 256;
const MAX_QUERIES: usize = 8;
const OBSERVATION_TTL: Duration = Duration::from_secs(15);
const QUERY_DEADLINE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct DeliveryTimingCache {
    owner: Option<ReticulumHandle>,
    observations: HashMap<[u8; 16], Observation>,
}

struct Observation {
    route: Option<([u8; 16], u8, String)>,
    started: Instant,
    reply: Option<oneshot::Receiver<Option<Duration>>>,
    timeout: Option<Duration>,
}

impl LxmfManager {
    /// Route Link timing and recovery queries through `owner`, which opens
    /// delivery and Inbox Links, as Link.py uses the instance's Transport.
    pub fn set_delivery_timing_owner(&mut self, owner: ReticulumHandle) {
        self.shared_recovery_owner = (owner.instance_mode
            == rns_runtime::reticulum::InstanceMode::Client)
            .then(|| owner.clone());
        if let Some(links) = self.delivery_links.as_mut() {
            links.set_runtime(owner.clone());
        }
        if let Some(client) = self.propagation_client.as_mut() {
            client.set_runtime(owner.clone());
        }
        self.delivery_timing = DeliveryTimingCache {
            owner: Some(owner),
            observations: HashMap::new(),
        };
    }

    pub(super) fn delivery_timing_owner(&self) -> Option<ReticulumHandle> {
        self.delivery_timing.owner.clone()
    }

    fn timing_route(&self, dest: [u8; 16]) -> Option<([u8; 16], u8, String)> {
        self.route_entries.get(&dest).map(|entry| {
            (
                entry.via.unwrap_or(dest),
                entry.hops,
                entry.interface.clone(),
            )
        })
    }

    pub(super) fn timing_ready(&mut self, dest: [u8; 16]) -> bool {
        let Some(owner) = self.delivery_timing.owner.clone() else {
            return true; // Retained raw-mailbox embeddings use core defaults.
        };
        let route = self.timing_route(dest);
        let observations = &mut self.delivery_timing.observations;
        observations.retain(|_, entry| entry.started.elapsed() < OBSERVATION_TTL);
        if observations
            .get(&dest)
            .is_some_and(|entry| entry.route != route)
        {
            observations.remove(&dest);
        }
        if let Some(entry) = observations.get_mut(&dest) {
            if let Some(reply) = &mut entry.reply {
                match reply.try_recv() {
                    Ok(timeout) => {
                        entry.timeout = timeout;
                        entry.reply = None;
                    }
                    Err(oneshot::error::TryRecvError::Empty)
                        if entry.started.elapsed() < QUERY_DEADLINE =>
                    {
                        return false;
                    }
                    Err(_) => entry.reply = None,
                }
            }
            return true;
        }
        if observations.len() >= MAX_OBSERVATIONS
            || observations
                .values()
                .filter(|entry| entry.reply.is_some())
                .count()
                >= MAX_QUERIES
        {
            return false;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return true;
        };
        let (mut tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            tokio::select! {
                _ = tx.closed() => {}
                timeout = tokio::time::timeout(QUERY_DEADLINE, owner.first_hop_timeout(dest)) => {
                    let _ = tx.send(timeout.ok().and_then(Result::ok));
                }
            }
        });
        observations.insert(
            dest,
            Observation {
                route,
                started: Instant::now(),
                reply: Some(rx),
                timeout: None,
            },
        );
        false
    }

    pub(super) fn hold_messages_for_timing(&mut self, now: f64) {
        let destinations = self
            .router
            .pending_outbound
            .iter()
            .filter(|message| message.next_delivery_attempt <= now)
            .map(|message| {
                if message.method == DeliveryMethod::Propagated {
                    self.router
                        .outbound_propagation_node
                        .unwrap_or(message.destination_hash())
                } else {
                    message.destination_hash()
                }
            })
            .collect::<HashSet<_>>();
        let waiting = destinations
            .into_iter()
            .filter(|dest| !self.timing_ready(*dest))
            .collect::<HashSet<_>>();
        for message in &mut self.router.pending_outbound {
            let dest = if message.method == DeliveryMethod::Propagated {
                self.router
                    .outbound_propagation_node
                    .unwrap_or(message.destination_hash())
            } else {
                message.destination_hash()
            };
            if waiting.contains(&dest) && message.next_delivery_attempt <= now {
                message.next_delivery_attempt = now + 0.5;
            }
        }
    }

    fn current_observation(&self, dest: [u8; 16]) -> Option<&Observation> {
        self.delivery_timing
            .observations
            .get(&dest)
            .filter(|entry| {
                entry.started.elapsed() < OBSERVATION_TTL && entry.route == self.timing_route(dest)
            })
    }

    /// `Reticulum.get_first_hop_timeout` as the owner last answered it.
    pub(super) fn first_hop_timeout(&self, dest: [u8; 16]) -> Duration {
        self.current_observation(dest)
            .and_then(|entry| entry.timeout)
            .unwrap_or(Duration::from_secs_f64(
                rns_wire::constants::DEFAULT_PER_HOP_TIMEOUT,
            ))
    }

    pub(super) fn packet_retry_window(&self, dest: [u8; 16]) -> Duration {
        let hops = self.route_entries.get(&dest).map(|entry| entry.hops);
        // Unknown routes use the runtime's conservative packet fallback.
        hops.map(|hops| {
            rns_wire::receipt::receipt_timeout_for_route(self.first_hop_timeout(dest), hops)
        })
        .unwrap_or(Duration::from_secs(180))
        .max(Duration::from_secs(DELIVERY_RETRY_WAIT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lxmf::tests::test_manager;

    #[test]
    fn authoritative_slow_first_hop_extends_link_timing_without_interface_id_join() {
        let mut mgr = test_manager();
        let dest = [7; 16];
        mgr.delivery_timing.observations.insert(
            dest,
            Observation {
                route: None,
                started: Instant::now(),
                reply: None,
                timeout: Some(Duration::from_secs(46)),
            },
        );
        assert_eq!(mgr.first_hop_timeout(dest), Duration::from_secs(46));
        mgr.delivery_timing
            .observations
            .get_mut(&dest)
            .unwrap()
            .started = Instant::now() - OBSERVATION_TTL;
        assert_eq!(mgr.first_hop_timeout(dest), Duration::from_secs(6));
    }

    #[tokio::test]
    async fn app_started_slow_link_survives_the_former_twelve_second_deadline() {
        let mut mgr = test_manager();
        let dest = [0xDD; 16];
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        mgr.known_identities
            .insert(hex::encode(dest), Identity::new().get_public_key());
        mgr.router.set_stamp_cost(dest, 0.0);
        mgr.replace_route_hops_from_path_table(&[{
            let mut entry = PathTableRpcEntry::default();
            entry.hash = dest;
            entry.timestamp = now;
            entry.via = None;
            entry.hops = 1;
            entry.expires = now + 600.0;
            entry.value = None;
            entry.used = 0.0;
            entry.lr_cost = None;
            entry.interface = "slow radio".into();
            entry.interface_id = 1;
            entry.interface_mode = rns_transport::constants::InterfaceMode::Full;
            entry.interface_role = rns_transport::messages::InterfaceRole::Normal;
            entry
        }]);
        mgr.delivery_timing.observations.insert(
            dest,
            Observation {
                route: mgr.timing_route(dest),
                started: Instant::now(),
                reply: None,
                timeout: Some(Duration::from_secs(46)),
            },
        );
        let (tx, _rx) = mpsc::channel(64);
        mgr.router.set_transport(tx);
        let message = mgr
            .create_final_message(&hex::encode(dest), "slow Link", "", DeliveryMethod::Direct)
            .unwrap();
        let hash = message.message_id();
        let results = mgr.queue_and_plan(message);
        assert!(results.iter().any(|(_, step)| *step == "link_establishing"));
        tokio::time::sleep(Duration::from_secs(13)).await;
        mgr.tick();
        let snapshot = mgr
            .delivery_links
            .as_ref()
            .unwrap()
            .message_delivery_snapshot(&hash)
            .unwrap();
        assert_eq!(snapshot.delivery_state, DeliveryState::Establishing);
        assert!(mgr.has_bounded_protocol_wait(&hex::encode(hash)));
        assert!(mgr.cancel_outbound_message(&hex::encode(hash)));
        assert!(!mgr.has_bounded_protocol_wait(&hex::encode(hash)));
    }
}
