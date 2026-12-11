//! Automatic failover of instances from failed provider nodes.
use std::collections::{BTreeMap, BTreeSet};

use oasis_runtime_sdk::core::{
    common::crypto::signature::PublicKey, consensus::beacon::EpochTime,
    enclave_rpc::client::RpcClientError,
};
use oasis_runtime_sdk_rofl_market::types::Deployment;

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
