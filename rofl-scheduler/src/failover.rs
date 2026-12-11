//! Automatic failover of instances from failed provider nodes.
use std::collections::{BTreeMap, BTreeSet};

use base64::prelude::*;
use oasis_runtime_sdk::{
    core::{
        common::crypto::signature::PublicKey, consensus::beacon::EpochTime,
        enclave_rpc::client::RpcClientError,
    },
    modules::rofl::types::Registration,
};
use oasis_runtime_sdk_rofl_market::types::{Deployment, Instance, InstanceId, InstanceStatus};

use crate::manager::METADATA_KEY_SCHEDULER_RAK;

/// Deployment metadata key used to opt into automatic failover.
pub const METADATA_KEY_FAILOVER: &str = "net.oasis.scheduler.failover";

/// Instance failover policy requested by the deployment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FailoverPolicy {
    /// Instance is never taken over automatically.
    #[default]
    Disabled,
    /// Instance may be taken over automatically and restarted with empty storage.
    Fresh,
}

impl FailoverPolicy {
    /// Deployment metadata value for the fresh policy.
    pub const VALUE_FRESH: &str = "fresh";

    /// Determine the failover policy of the given deployment. Missing or unknown values disable
    /// failover.
    pub fn from_deployment(deployment: Option<&Deployment>) -> Self {
        match deployment
            .and_then(|d| d.metadata.get(METADATA_KEY_FAILOVER))
            .map(String::as_str)
        {
            Some(Self::VALUE_FRESH) => Self::Fresh,
            _ => Self::Disabled,
        }
    }

    /// Whether the policy allows automatic failover.
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

/// Liveness observation of a peer node's scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    /// Peer has a valid scheduler registration.
    Alive,
    /// Peer has no valid scheduler registration.
    Missing,
    /// Liveness could not be determined (e.g. due to a query failure).
    Unknown,
}

impl Liveness {
    /// Liveness of the given peer implied by the result of querying the registration of one of
    /// its scheduler instances at the given epoch.
    pub fn from_registration(
        node_id: &PublicKey,
        epoch: EpochTime,
        result: &anyhow::Result<Registration>,
    ) -> Self {
        match result {
            Ok(reg) if &reg.node_id == node_id && reg.expiration > epoch => Self::Alive,
            Ok(_) => Self::Missing,
            Err(err) if is_unknown_rofl_instance(err) => Self::Missing,
            Err(_) => Self::Unknown,
        }
    }

    /// Combine two observations of the same peer. A peer is alive if any observation says so,
    /// otherwise its liveness is unknown if any observation is unknown.
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Alive, _) | (_, Self::Alive) => Self::Alive,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Missing,
        }
    }
}

/// Reason for transferring an instance from another node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferReason {
    /// The owning node is configured as a node to transfer instances from.
    Manual,
    /// The owning node is dead and the instance opted into failover.
    Failover,
}

/// Determine whether an accepted instance owned by the given node should be transferred to the
/// local node and why.
pub fn transfer_reason(
    local_node_id: &PublicKey,
    owner: &PublicKey,
    transfer_from: &BTreeSet<PublicKey>,
    dead_peers: &BTreeSet<PublicKey>,
    deployment: Option<&Deployment>,
) -> Option<TransferReason> {
    if owner == local_node_id {
        return None;
    }
    if transfer_from.contains(owner) {
        return Some(TransferReason::Manual);
    }
    if dead_peers.contains(owner) && FailoverPolicy::from_deployment(deployment).is_enabled() {
        return Some(TransferReason::Failover);
    }
    None
}

/// Determine the peer nodes whose liveness needs to be observed, together with the scheduler RAKs
/// recorded in the metadata of their instances.
///
/// Only peers owning at least one accepted instance that opted into failover are observed. RAKs
/// are collected from all of their accepted instances.
pub fn peers_to_observe(
    local_node_id: &PublicKey,
    instances: &[Instance],
) -> BTreeMap<PublicKey, BTreeSet<PublicKey>> {
    let mut peer_raks: BTreeMap<PublicKey, BTreeSet<PublicKey>> = BTreeMap::new();
    let mut candidates = BTreeSet::new();
    for instance in instances {
        if instance.status != InstanceStatus::Accepted {
            continue;
        }
        let Some(node_id) = instance.node_id else {
            continue;
        };
        if &node_id == local_node_id {
            continue;
        }
        if FailoverPolicy::from_deployment(instance.deployment.as_ref()).is_enabled() {
            candidates.insert(node_id);
        }

        let raks = peer_raks.entry(node_id).or_default();
        let rak = instance
            .metadata
            .get(METADATA_KEY_SCHEDULER_RAK)
            .and_then(|raw| BASE64_STANDARD.decode(raw).ok())
            .filter(|raw| raw.len() == PublicKey::len())
            .map(PublicKey::from);
        if let Some(rak) = rak {
            raks.insert(rak);
        }
    }

    peer_raks.retain(|node_id, _| candidates.contains(node_id));
    peer_raks
}

/// Action to take for a local instance that has been reassigned to another node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrphanAction {
    /// Instance identifier.
    pub instance_id: InstanceId,
    /// Time (UNIX seconds) when the instance was first seen as reassigned.
    pub orphaned_at: u64,
    /// Whether the instance is running and must be stopped.
    pub stop: bool,
    /// Whether the retention period has passed and the instance storage must be wiped.
    pub wipe_storage: bool,
}

/// Tracks local instances that have been reassigned to another node.
#[derive(Clone, Debug, Default)]
pub struct OrphanedInstances {
    orphaned_at: BTreeMap<InstanceId, u64>,
}

impl OrphanedInstances {
    /// Record the instances that are currently orphaned (mapped to whether they are running) and
    /// return the actions needed for them.
    ///
    /// Running instances are always stopped. Storage is only wiped once the instance has been
    /// orphaned for at least the retention period. Instances that are no longer orphaned are
    /// forgotten.
    pub fn update(
        &mut self,
        now: u64,
        retention_secs: u64,
        orphaned: &BTreeMap<InstanceId, bool>,
    ) -> Vec<OrphanAction> {
        self.orphaned_at
            .retain(|instance_id, _| orphaned.contains_key(instance_id));

        let mut actions = Vec::new();
        for (instance_id, is_running) in orphaned {
            let orphaned_at = *self.orphaned_at.entry(*instance_id).or_insert(now);
            let wipe_storage = now.saturating_sub(orphaned_at) >= retention_secs;
            if *is_running || wipe_storage {
                actions.push(OrphanAction {
                    instance_id: *instance_id,
                    orphaned_at,
                    stop: *is_running,
                    wipe_storage,
                });
            }
        }
        actions
    }

    /// Number of tracked orphaned instances.
    pub fn len(&self) -> usize {
        self.orphaned_at.len()
    }
}

/// Tracks liveness of peer nodes based on their scheduler registrations.
///
/// Expired registrations are pruned from on-chain state, so the tracker remembers locally the
/// epoch at which each peer was first observed without a valid registration.
#[derive(Clone, Debug, Default)]
pub struct PeerLiveness {
    missing_since: BTreeMap<PublicKey, EpochTime>,
}

impl PeerLiveness {
    /// Record liveness observations made at the given epoch.
    ///
    /// Peers that are not observed are forgotten, so they need to be missing for the whole grace
    /// period again before being considered dead.
    pub fn observe(&mut self, epoch: EpochTime, observations: &BTreeMap<PublicKey, Liveness>) {
        self.missing_since
            .retain(|node_id, _| observations.contains_key(node_id));

        for (node_id, liveness) in observations {
            match liveness {
                Liveness::Alive => {
                    self.missing_since.remove(node_id);
                }
                Liveness::Missing => {
                    self.missing_since.entry(*node_id).or_insert(epoch);
                }
                Liveness::Unknown => {
                    // Keep previous state.
                }
            }
        }
    }

    /// Set of peers that have been missing for more than the given number of grace epochs.
    pub fn dead_peers(&self, epoch: EpochTime, grace_epochs: u64) -> BTreeSet<PublicKey> {
        self.missing_since
            .iter()
            .filter(|(_, since)| epoch.saturating_sub(**since) >= grace_epochs)
            .map(|(node_id, _)| *node_id)
            .collect()
    }
}

/// Whether the given query error indicates that the queried ROFL instance is not registered.
pub fn is_unknown_rofl_instance(err: &anyhow::Error) -> bool {
    // Oasis Core reports a failed call with the runtime error as its text.
    match err.downcast_ref::<RpcClientError>() {
        Some(RpcClientError::CallFailed(msg)) => msg.starts_with("module: rofl code: 12 "),
        _ => false,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn node(b: u8) -> PublicKey {
        PublicKey::from(vec![b; 32])
    }

    fn fresh_deployment() -> Deployment {
        let mut deployment = Deployment::default();
        deployment.metadata.insert(
            METADATA_KEY_FAILOVER.to_string(),
            FailoverPolicy::VALUE_FRESH.to_string(),
        );
        deployment
    }

    fn instance(
        id: u64,
        status: InstanceStatus,
        node_id: Option<PublicKey>,
        deployment: Option<Deployment>,
        rak: Option<&str>,
    ) -> Instance {
        let mut instance = Instance {
            id: id.into(),
            status,
            node_id,
            deployment,
            ..Default::default()
        };
        if let Some(rak) = rak {
            instance
                .metadata
                .insert(METADATA_KEY_SCHEDULER_RAK.to_string(), rak.to_string());
        }
        instance
    }

    fn encode_rak(rak: &PublicKey) -> String {
        BASE64_STANDARD.encode(rak.as_ref())
    }

    fn unknown_instance_error() -> anyhow::Error {
        RpcClientError::CallFailed("module: rofl code: 12 message: unknown instance".to_string())
            .into()
    }

    #[test]
    fn test_transfer_reason() {
        let (local, owner, other) = (node(1), node(2), node(3));
        let fresh = fresh_deployment();
        let none = BTreeSet::new();
        let from_owner = BTreeSet::from([owner]);

        // Own instances are never transferred.
        assert_eq!(
            transfer_reason(
                &local,
                &local,
                &BTreeSet::from([local]),
                &BTreeSet::from([local]),
                Some(&fresh)
            ),
            None
        );

        // Healthy owner and no manual transfer.
        assert_eq!(
            transfer_reason(&local, &owner, &none, &none, Some(&fresh)),
            None
        );

        // Manual transfer does not depend on liveness or deployment policy.
        assert_eq!(
            transfer_reason(&local, &owner, &from_owner, &none, None),
            Some(TransferReason::Manual)
        );
        assert_eq!(
            transfer_reason(&local, &owner, &from_owner, &from_owner, Some(&fresh)),
            Some(TransferReason::Manual)
        );

        // Failover requires a dead owner and a deployment that opted in.
        assert_eq!(
            transfer_reason(&local, &owner, &none, &from_owner, Some(&fresh)),
            Some(TransferReason::Failover)
        );
        assert_eq!(
            transfer_reason(&local, &owner, &none, &from_owner, None),
            None
        );
        assert_eq!(
            transfer_reason(
                &local,
                &owner,
                &none,
                &from_owner,
                Some(&Deployment::default())
            ),
            None
        );

        // Another node being dead or configured does not affect this owner.
        let other_set = BTreeSet::from([other]);
        assert_eq!(
            transfer_reason(&local, &owner, &other_set, &other_set, Some(&fresh)),
            None
        );
    }

    #[test]
    fn test_peers_to_observe() {
        let (local, a, b, c) = (node(1), node(2), node(3), node(4));
        let (rak_a1, rak_a2, rak_b, rak_c) = (node(10), node(11), node(12), node(13));
        let fresh = Some(fresh_deployment());

        let instances = vec![
            // Local instances are ignored.
            instance(
                0,
                InstanceStatus::Accepted,
                Some(local),
                fresh.clone(),
                Some(&encode_rak(&rak_c)),
            ),
            // Peer a has one opted-in instance; RAKs are collected from all its instances.
            instance(
                1,
                InstanceStatus::Accepted,
                Some(a),
                fresh.clone(),
                Some(&encode_rak(&rak_a1)),
            ),
            instance(
                2,
                InstanceStatus::Accepted,
                Some(a),
                None,
                Some(&encode_rak(&rak_a2)),
            ),
            instance(3, InstanceStatus::Accepted, Some(a), None, Some("garbage")),
            instance(4, InstanceStatus::Accepted, Some(a), None, Some("AAAA")),
            // Peer b has no opted-in instances so it is not observed.
            instance(
                5,
                InstanceStatus::Accepted,
                Some(b),
                None,
                Some(&encode_rak(&rak_b)),
            ),
            // Peer c has an opted-in instance without a recorded RAK.
            instance(6, InstanceStatus::Accepted, Some(c), fresh.clone(), None),
            // Instances that are not accepted are ignored.
            instance(
                7,
                InstanceStatus::Cancelled,
                Some(b),
                fresh.clone(),
                Some(&encode_rak(&rak_b)),
            ),
            instance(8, InstanceStatus::Created, None, fresh.clone(), None),
        ];

        let peers = peers_to_observe(&local, &instances);
        assert_eq!(
            peers,
            BTreeMap::from([(a, BTreeSet::from([rak_a1, rak_a2])), (c, BTreeSet::new()),])
        );
    }

    #[test]
    fn test_liveness_from_registration() {
        let (peer, other) = (node(1), node(2));
        let reg = |node_id, expiration| -> anyhow::Result<Registration> {
            Ok(Registration {
                node_id,
                expiration,
                ..Default::default()
            })
        };

        assert_eq!(
            Liveness::from_registration(&peer, 10, &reg(peer, 11)),
            Liveness::Alive
        );
        // Registrations expire at their expiration epoch.
        assert_eq!(
            Liveness::from_registration(&peer, 10, &reg(peer, 10)),
            Liveness::Missing
        );
        // Registration endorsed by another node does not count.
        assert_eq!(
            Liveness::from_registration(&peer, 10, &reg(other, 11)),
            Liveness::Missing
        );
        assert_eq!(
            Liveness::from_registration(&peer, 10, &Err(unknown_instance_error())),
            Liveness::Missing
        );
        assert_eq!(
            Liveness::from_registration(&peer, 10, &Err(RpcClientError::Transport.into())),
            Liveness::Unknown
        );
    }

    #[test]
    fn test_liveness_combine() {
        use Liveness::*;

        for (a, b, expected) in [
            (Alive, Alive, Alive),
            (Alive, Missing, Alive),
            (Alive, Unknown, Alive),
            (Missing, Missing, Missing),
            (Missing, Unknown, Unknown),
            (Unknown, Unknown, Unknown),
        ] {
            assert_eq!(a.combine(b), expected, "{a:?} + {b:?}");
            assert_eq!(b.combine(a), expected, "{b:?} + {a:?}");
        }
    }

    #[test]
    fn test_orphaned_instances() {
        let (i1, i2): (InstanceId, InstanceId) = (1.into(), 2.into());
        let retention = 100;
        let mut orphans = OrphanedInstances::default();

        // Nothing orphaned.
        assert!(orphans.update(1000, retention, &BTreeMap::new()).is_empty());

        // Running orphans are stopped without wiping storage; stopped ones need no action yet.
        let actions = orphans.update(1000, retention, &BTreeMap::from([(i1, true), (i2, false)]));
        assert_eq!(
            actions,
            vec![OrphanAction {
                instance_id: i1,
                orphaned_at: 1000,
                stop: true,
                wipe_storage: false,
            }]
        );
        assert_eq!(orphans.len(), 2);

        // Before the retention period passes, nothing happens for stopped orphans.
        let actions = orphans.update(1099, retention, &BTreeMap::from([(i1, false), (i2, false)]));
        assert!(actions.is_empty());

        // Once it passes, storage is wiped. The first time an instance was seen is kept.
        let actions = orphans.update(1100, retention, &BTreeMap::from([(i1, false), (i2, false)]));
        assert_eq!(
            actions,
            vec![
                OrphanAction {
                    instance_id: i1,
                    orphaned_at: 1000,
                    stop: false,
                    wipe_storage: true,
                },
                OrphanAction {
                    instance_id: i2,
                    orphaned_at: 1000,
                    stop: false,
                    wipe_storage: true,
                },
            ]
        );

        // Instances no longer orphaned (e.g. wiped or reassigned back) are forgotten, so the
        // retention period starts again if they become orphaned later.
        assert!(orphans
            .update(1200, retention, &BTreeMap::from([(i2, false)]))
            .iter()
            .all(|a| a.instance_id == i2));
        assert_eq!(orphans.len(), 1);
        let actions = orphans.update(1200, retention, &BTreeMap::from([(i1, false)]));
        assert!(actions.is_empty());
        assert_eq!(orphans.len(), 1);

        // Zero retention wipes immediately.
        let mut orphans = OrphanedInstances::default();
        let actions = orphans.update(1000, 0, &BTreeMap::from([(i1, true)]));
        assert_eq!(
            actions,
            vec![OrphanAction {
                instance_id: i1,
                orphaned_at: 1000,
                stop: true,
                wipe_storage: true,
            }]
        );
    }

    #[test]
    fn test_failover_policy() {
        assert_eq!(
            FailoverPolicy::from_deployment(None),
            FailoverPolicy::Disabled
        );

        let mut deployment = Deployment::default();
        assert_eq!(
            FailoverPolicy::from_deployment(Some(&deployment)),
            FailoverPolicy::Disabled
        );

        for (value, expected) in [
            ("fresh", FailoverPolicy::Fresh),
            ("disabled", FailoverPolicy::Disabled),
            ("restore", FailoverPolicy::Disabled), // Not yet supported.
            ("Fresh", FailoverPolicy::Disabled),
            ("", FailoverPolicy::Disabled),
        ] {
            deployment
                .metadata
                .insert(METADATA_KEY_FAILOVER.to_string(), value.to_string());
            assert_eq!(
                FailoverPolicy::from_deployment(Some(&deployment)),
                expected,
                "{value}"
            );
        }

        assert!(FailoverPolicy::Fresh.is_enabled());
        assert!(!FailoverPolicy::Disabled.is_enabled());
    }

    #[test]
    fn test_peer_liveness() {
        let (a, b, c) = (node(1), node(2), node(3));
        let mut peers = PeerLiveness::default();

        // Nothing is dead initially.
        assert!(peers.dead_peers(10, 0).is_empty());

        peers.observe(
            10,
            &BTreeMap::from([
                (a, Liveness::Missing),
                (b, Liveness::Alive),
                (c, Liveness::Unknown),
            ]),
        );
        assert_eq!(peers.dead_peers(10, 0), BTreeSet::from([a]));
        assert!(peers.dead_peers(10, 1).is_empty());
        assert!(peers.dead_peers(11, 2).is_empty());

        // Missing again in later epochs keeps the first epoch.
        peers.observe(
            11,
            &BTreeMap::from([(a, Liveness::Missing), (b, Liveness::Missing)]),
        );
        assert_eq!(peers.dead_peers(12, 2), BTreeSet::from([a]));
        assert_eq!(peers.dead_peers(13, 2), BTreeSet::from([a, b]));

        // Unknown observations keep the previous state.
        peers.observe(
            12,
            &BTreeMap::from([(a, Liveness::Unknown), (b, Liveness::Missing)]),
        );
        assert_eq!(peers.dead_peers(13, 2), BTreeSet::from([a, b]));

        // Coming back alive resets the state.
        peers.observe(
            13,
            &BTreeMap::from([(a, Liveness::Alive), (b, Liveness::Missing)]),
        );
        assert_eq!(peers.dead_peers(13, 2), BTreeSet::from([b]));
        peers.observe(14, &BTreeMap::from([(a, Liveness::Missing)]));
        assert!(peers.dead_peers(15, 2).is_empty());

        // Peers that are no longer observed are forgotten.
        assert!(peers.dead_peers(100, 2).contains(&a));
        assert!(!peers.dead_peers(100, 2).contains(&b));
    }

    #[test]
    fn test_is_unknown_rofl_instance() {
        let unknown = anyhow::Error::from(RpcClientError::CallFailed(
            "module: rofl code: 12 message: unknown instance".to_string(),
        ));
        assert!(is_unknown_rofl_instance(&unknown));

        for err in [
            anyhow::Error::from(RpcClientError::CallFailed(
                "module: rofl code: 120 message: other".to_string(),
            )),
            anyhow::Error::from(RpcClientError::CallFailed(
                "module: roflmarket code: 12 message: other".to_string(),
            )),
            anyhow::Error::from(RpcClientError::Transport),
            anyhow::anyhow!("module: rofl code: 12 message: unknown instance"),
        ] {
            assert!(!is_unknown_rofl_instance(&err), "{err}");
        }
    }
}
