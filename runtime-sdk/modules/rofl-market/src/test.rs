use std::collections::BTreeMap;

use anyhow::Context;
use base64::prelude::*;
use oasis_runtime_sdk::{
    core::{
        common::crypto::signature::SignatureBundle,
        consensus::{registry::EndorsedCapabilityTEE, roothash::Header},
        host::attestation::{LabelAttestation, ATTEST_LABELS_SIGNATURE_CONTEXT},
    },
    crypto::signature::Signer,
    module,
    modules::{
        accounts::{self, API as _},
        core,
        rofl::{
            self,
            policy::{BasicEndorsementPolicyEvaluator, EndorsementPolicyEvaluator},
        },
    },
    subcall,
    testing::{keys, mock},
    types::{
        address::Address,
        token::{BaseUnits, Denomination},
        transaction::CallerAddress,
    },
    Runtime, Version,
};

use super::{policy, state, types, ADDRESS_PROVIDER_STAKE_POOL};

type Accounts = accounts::Module;
type Core = core::Module<Config>;

struct Config;

impl core::Config for Config {}

impl rofl::Config for Config {
    type EndorsementPolicyEvaluator = BasicEndorsementPolicyEvaluator;
}

impl super::Config for Config {
    type Rofl = rofl::Module<Config>;

    const STAKE_PROVIDER_CREATE: BaseUnits = BaseUnits::native(1_000);
}

/// Test runtime.
struct TestRuntime;

impl Runtime for TestRuntime {
    const VERSION: Version = Version::new(0, 0, 0);

    type Core = Core;
    type Accounts = Accounts;

    type Modules = (Core, Accounts, rofl::Module<Config>, super::Module<Config>);

    fn genesis_state() -> <Self::Modules as module::MigrationHandler>::Genesis {
        (
            core::Genesis {
                parameters: core::Parameters {
                    max_batch_gas: 10_000_000,
                    min_gas_price: BTreeMap::from([(Denomination::NATIVE, 0)]),
                    ..Default::default()
                },
            },
            accounts::Genesis {
                balances: BTreeMap::from([
                    (
                        keys::alice::address(),
                        BTreeMap::from([(Denomination::NATIVE, 1_000_000)]),
                    ),
                    (
                        keys::charlie::address(),
                        BTreeMap::from([(Denomination::NATIVE, 1_000_000)]),
                    ),
                ]),
                total_supplies: BTreeMap::from([(Denomination::NATIVE, 2_000_000)]),
                ..Default::default()
            },
            Default::default(),
            Default::default(),
        )
    }
}

#[test]
fn test_provider_stake_pool_address() {
    // Make sure the provider stake pool address doesn't change.
    assert_eq!(
        ADDRESS_PROVIDER_STAKE_POOL.to_bech32(),
        "oasis1qzta0kk6vy0yrwgllual4ntnjay68lp7vq5fs8jy"
    );
}

#[test]
fn test_provider_management() {
    let mut mock = mock::Mock::default();
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Create a provider.
    let create = types::ProviderCreate {
        nodes: vec![],
        scheduler_app: Default::default(),
        payment_address: types::PaymentAddress::Native(keys::alice::address()),
        offers: vec![types::Offer {
            capacity: 1,
            metadata: BTreeMap::from([("foo".to_string(), "bar".to_string())]),
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            ..Default::default()
        }],
        metadata: Default::default(),
    };

    // Bob attempts to create a new provider, but he doesn't have enough to stake.
    let mut signer_bob = mock::Signer::new(0, keys::bob::sigspec());
    let dispatch_result = signer_bob.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "accounts");
    assert_eq!(code, 2); // Insufficient balance.

    // Alice should be able to create a new provider.
    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Re-creating a provider should be rejected.
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(
        !dispatch_result.result.is_success(),
        "re-create call should fail"
    );
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 2); // Provider already exists.

    // Query the provider.
    let provider: types::Provider = signer_alice
        .query(
            &ctx,
            "roflmarket.Provider",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(provider.nodes, create.nodes);
    assert_eq!(provider.scheduler_app, create.scheduler_app);
    assert_eq!(provider.payment_address, create.payment_address);
    assert_eq!(provider.metadata, create.metadata);

    // Query all providers.
    let providers: Vec<types::Provider> = signer_alice
        .query(&ctx, "roflmarket.Providers", ())
        .unwrap();
    assert_eq!(providers.len(), 1);

    // Query offer.
    let offer: types::Offer = signer_alice
        .query(
            &ctx,
            "roflmarket.Offer",
            types::OfferQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(offer, create.offers[0]);

    // Query offers.
    let offers: Vec<types::Offer> = signer_alice
        .query(
            &ctx,
            "roflmarket.Offers",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0], create.offers[0]);

    // Update provider.
    let update = types::ProviderUpdate {
        provider: keys::alice::address(),
        nodes: vec![keys::bob::pk_ed25519().into()],
        scheduler_app: create.scheduler_app,
        payment_address: create.payment_address,
        metadata: create.metadata,
    };

    // Bob attempts to update the provider, but he doesn't have permission.
    let dispatch_result = signer_bob.call(&ctx, "roflmarket.ProviderUpdate", update.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Alice can update the provider.
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderUpdate", update.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query the provider again.
    let provider: types::Provider = signer_alice
        .query(
            &ctx,
            "roflmarket.Provider",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(provider.nodes, update.nodes);

    // Query all providers.
    let providers: Vec<types::Provider> = signer_alice
        .query(&ctx, "roflmarket.Providers", ())
        .unwrap();
    assert_eq!(providers.len(), 1);

    // Update an offer.
    let update = types::ProviderUpdateOffers {
        provider: keys::alice::address(),
        update: vec![types::Offer {
            id: 0.into(),
            capacity: 2, // Bump capacity to 2.
            metadata: BTreeMap::from([("foo".to_string(), "bar".to_string())]),
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            ..Default::default()
        }],
        ..Default::default()
    };

    // Bob attempts to update an offer, but he doesn't have permission.
    let dispatch_result = signer_bob.call(&ctx, "roflmarket.ProviderUpdateOffers", update.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Alice can update an offer.
    let dispatch_result =
        signer_alice.call(&ctx, "roflmarket.ProviderUpdateOffers", update.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query offer.
    let offer: types::Offer = signer_alice
        .query(
            &ctx,
            "roflmarket.Offer",
            types::OfferQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(offer, update.update[0]);

    // Remove provider.
    let remove = types::ProviderRemove {
        provider: keys::alice::address(),
    };

    // Bob attempts to remove the provider, but he doesn't have permission.
    let dispatch_result = signer_bob.call(&ctx, "roflmarket.ProviderRemove", remove.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Alice can remove the provider.
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderRemove", remove.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query the provider again.
    signer_alice
        .query::<_, _, types::Provider>(
            &ctx,
            "roflmarket.Provider",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap_err();

    // Query all providers.
    let providers: Vec<types::Provider> = signer_alice
        .query(&ctx, "roflmarket.Providers", ())
        .unwrap();
    assert!(providers.is_empty(), "there should be no providers");
}

#[test]
fn test_instance_management() {
    let mut mock = mock::Mock {
        epoch: 42,
        runtime_header: Header {
            timestamp: 1741778021,
            ..Default::default()
        },
        ..Default::default()
    };
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Summary of keys used for this test:
    //
    // alice: provider
    // bob: provider's node hosting the scheduler app
    // charlie: instance/app deployer
    // dave: provider's scheduler app
    // erin: random account
    //

    // Create the scheduler app.
    let create = rofl::types::Create {
        scheme: rofl::types::IdentifierScheme::CreatorNonce,
        ..Default::default()
    };

    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "rofl.Create", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let scheduler_app: rofl::app_id::AppId =
        cbor::from_value(dispatch_result.result.unwrap()).unwrap();

    // Create a provider.
    let create = types::ProviderCreate {
        nodes: vec![keys::bob::pk_ed25519().into()], // Bob seems like a nice node.
        scheduler_app,
        payment_address: types::PaymentAddress::Native(keys::alice::address()),
        offers: vec![types::Offer {
            payment: types::Payment::Native {
                denomination: Denomination::NATIVE,
                terms: BTreeMap::from([
                    (types::Term::Month, 10_000),
                    (types::Term::Year, 10_000_000), // Too expensive.
                ]),
            },
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            capacity: 1,
            ..Default::default()
        }],
        metadata: Default::default(),
    };

    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Create a mock instance of the scheduler app where dave is an authorized key.
    let fake_registration = rofl::types::Registration {
        app: scheduler_app,
        extra_keys: vec![keys::dave::pk()],
        ..Default::default()
    };
    rofl::state::update_registration(fake_registration.clone()).unwrap();

    // Create an instance.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: None, // Caller.
        deployment: Some(Default::default()),
        term: types::Term::Hour, // Hourly term does not exist for this offer.
        term_count: 1,
    };

    // Attempt to create an instance with a non-existent term which should fail.
    let mut signer_charlie = mock::Signer::new(0, keys::charlie::sigspec());
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 10); // Payment failed.

    // Attempt to create an instance for a term that is too expensive for us should fail.
    let create = types::InstanceCreate {
        term: types::Term::Year, // The expensive one.
        ..create.clone()
    };
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "accounts");
    assert_eq!(code, 2); // Insufficient balance.

    // Finally create an instance we can afford.
    let create = types::InstanceCreate {
        term: types::Term::Month,
        ..create.clone()
    };
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let result: types::InstanceId = cbor::from_value(dispatch_result.result.unwrap()).unwrap();
    assert_eq!(result, 0.into());

    // Query the instances.
    let instances: Vec<types::Instance> = signer_alice
        .query(
            &ctx,
            "roflmarket.Instances",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].provider, keys::alice::address());
    assert_eq!(instances[0].id, 0.into());
    assert_eq!(instances[0].offer, 0.into());
    assert_eq!(instances[0].status, types::InstanceStatus::Created);
    assert_eq!(instances[0].admin, keys::charlie::address());
    assert_eq!(instances[0].node_id, None);
    assert!(instances[0].metadata.is_empty());
    assert_eq!(instances[0].deployment, create.deployment);
    assert_eq!(instances[0].created_at, 1741778021);
    assert_eq!(instances[0].updated_at, 1741778021);
    assert_eq!(instances[0].paid_from, 1741778021);
    assert_eq!(instances[0].paid_until, 1741778021 + 30 * 24 * 60 * 60); // One month term.
    assert_eq!(
        instances[0].payment_address,
        [
            190, 103, 35, 233, 66, 149, 162, 148, 91, 11, 252, 184, 132, 97, 247, 193, 82, 63, 150,
            76
        ]
    );

    // Ensure instance payment address has the correct amount of funds.
    let payment_address = Address::from_eth(&instances[0].payment_address);
    let balance = Accounts::get_balance(payment_address, Denomination::NATIVE).unwrap();
    assert_eq!(balance, 10_000);

    // Query the provider metadata.
    let provider: types::Provider = signer_alice
        .query(
            &ctx,
            "roflmarket.Provider",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(provider.instances_count, 1);

    // Accept instance.
    let accept = types::InstanceAccept {
        provider: keys::alice::address(),
        ids: vec![0.into()],
        metadata: Default::default(),
    };

    // Only the scheduler app from the correct node should be allowed to accept.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceAccept", accept.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Scheduler app (dave), but incorrect node should still be forbidden.
    let mut signer_dave = mock::Signer::new(0, keys::dave::sigspec());
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceAccept", accept.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Update scheduler app's mock registration such that it is endorsed by the right node.
    let fake_registration = rofl::types::Registration {
        node_id: keys::bob::pk_ed25519().into(), // Bob is a nice approved node.
        ..fake_registration.clone()
    };
    rofl::state::update_registration(fake_registration.clone()).unwrap();

    // Scheduler app from the correct node should be allowed to accept.
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceAccept", accept.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query instance.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.status, types::InstanceStatus::Accepted);
    assert_eq!(instance.node_id, Some(keys::bob::pk_ed25519().into()));

    // Query offer.
    let offer: types::Offer = signer_alice
        .query(
            &ctx,
            "roflmarket.Offer",
            types::OfferQuery {
                provider: keys::alice::address(),
                id: instance.offer,
            },
        )
        .unwrap();
    assert_eq!(offer.capacity, 0, "offer capacity should be updated");

    // Update instance metadata.
    let update = types::InstanceUpdate {
        provider: keys::alice::address(),
        updates: vec![types::Update {
            id: 0.into(),
            deployment: Some(None.into()),
            metadata: Some(BTreeMap::from([("foo".to_string(), "bar".to_string())])),
            // Other fields are unchanged.
            ..Default::default()
        }],
    };

    // Only the scheduler app from the correct node should be allowed to update metadata.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceUpdate", update.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Query instance.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.metadata.get("foo"), None);

    // Scheduler app from the correct node should be allowed to update metadata.
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceUpdate", update.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query instance.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.metadata.get("foo"), Some(&"bar".to_string()));
    assert_eq!(instance.deployment, None);

    // Top-up instance.
    let topup = types::InstanceTopUp {
        provider: keys::alice::address(),
        id: 0.into(),
        term: types::Term::Year, // The expensive one.
        term_count: 2,
    };

    // Attempting to top-up for a term that one doesn't have the funds for should fail.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceTopUp", topup.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "accounts");
    assert_eq!(code, 2); // Insufficient balance.

    // Top-up for a sane term.
    let topup = types::InstanceTopUp {
        term: types::Term::Month,
        ..topup.clone()
    };
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceTopUp", topup.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure payment address now has additional funds.
    let balance = Accounts::get_balance(payment_address, Denomination::NATIVE).unwrap();
    assert_eq!(balance, 30_000); // 10_000 from before and 2*10_000 for the top-up.

    // Ensure paid_until timestamp has been correctly updated.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.paid_from, 1741778021); // Nothing has been claimed yet.
    assert_eq!(instance.paid_until, 1741778021 + 3 * 30 * 24 * 60 * 60); // Three months in total.

    // Advance current time so the provider can claim some funds.
    mock.runtime_header.timestamp += 24 * 60 * 60; // One day.
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    // Claim payment.
    let claim = types::InstanceClaimPayment {
        provider: keys::alice::address(),
        instances: vec![0.into()],
    };

    // Only the scheduler app from the correct node should be allowed to claim payment.
    let dispatch_result =
        signer_charlie.call(&ctx, "roflmarket.InstanceClaimPayment", claim.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    let prev_balance = Accounts::get_balance(keys::alice::address(), Denomination::NATIVE).unwrap();

    // Scheduler app from the correct node should be allowed to claim payment.
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceClaimPayment", claim.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure payment address now has less funds.
    let balance = Accounts::get_balance(payment_address, Denomination::NATIVE).unwrap();
    assert_eq!(balance, 29_667); // 30_000 - 1/90 * 30_000.

    // Ensure paid_from timestamp has been correctly updated.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.paid_from, 1741778021 + 24 * 60 * 60); // One day has been claimed.
    assert_eq!(instance.paid_until, 1741778021 + 3 * 30 * 24 * 60 * 60); // Nothing has changed.

    // Ensure provider's payment address now has more funds.
    let new_balance = Accounts::get_balance(keys::alice::address(), Denomination::NATIVE).unwrap();
    assert!(new_balance > prev_balance);
    assert_eq!(new_balance - prev_balance, 333); // 30_000 - 29_667.

    // Execute instance commands.
    let exec = types::InstanceExecuteCmds {
        provider: keys::alice::address(),
        id: 0.into(),
        cmds: vec![
            b"do the thing. now!".to_vec(),
            b"and then one more.".to_vec(),
            b"and the last one.".to_vec(),
        ],
    };

    // Only the instance admin should be allowed to execute commands.
    let mut signer_erin = mock::Signer::new(0, keys::erin::sigspec());
    let dispatch_result = signer_erin.call(&ctx, "roflmarket.InstanceExecuteCmds", exec.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Instance admin should be allowed to execute commands.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceExecuteCmds", exec.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure command count has been correctly updated.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.cmd_count, 3);

    // Query instance commands.
    let cmds: Vec<types::QueuedCommand> = signer_alice
        .query(
            &ctx,
            "roflmarket.InstanceCommands",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(cmds.len(), 3);
    assert_eq!(cmds[0].id, 0.into());
    assert_eq!(&cmds[0].cmd, b"do the thing. now!");
    assert_eq!(cmds[1].id, 1.into());
    assert_eq!(&cmds[1].cmd, b"and then one more.");
    assert_eq!(cmds[2].id, 2.into());
    assert_eq!(&cmds[2].cmd, b"and the last one.");

    // Complete instance commands.
    let complete = types::InstanceUpdate {
        provider: keys::alice::address(),
        updates: vec![types::Update {
            id: 0.into(),
            last_completed_cmd: Some(0.into()), // Complete the first command.
            // Leave the rest unchanged.
            ..Default::default()
        }],
    };

    // Only the scheduler app from the correct node should be allowed to complete commands.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceUpdate", complete.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Scheduler app from the correct node should be allowed to complete commands.
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceUpdate", complete.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure command count has been correctly updated.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.cmd_count, 2);

    // Query instance commands.
    let cmds: Vec<types::QueuedCommand> = signer_alice
        .query(
            &ctx,
            "roflmarket.InstanceCommands",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[0].id, 1.into());
    assert_eq!(&cmds[0].cmd, b"and then one more.");
    assert_eq!(cmds[1].id, 2.into());
    assert_eq!(&cmds[1].cmd, b"and the last one.");

    // Cancel instance. Since it happened outside the acceptance window, the provider may claim the
    // entire amount.
    let cancel = types::InstanceCancel {
        provider: keys::alice::address(),
        id: 0.into(),
    };

    // Only the instance admin should be allowed to cancel the instance.
    let dispatch_result = signer_erin.call(&ctx, "roflmarket.InstanceCancel", cancel.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Instance admin should be allowed to cancel the instance.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCancel", cancel.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure provider's payment address now has more funds.
    let new_balance = Accounts::get_balance(keys::alice::address(), Denomination::NATIVE).unwrap();
    assert!(new_balance > prev_balance);
    assert_eq!(new_balance - prev_balance, 30_000); // The entire amount.

    // Ensure instance has been correctly updated.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.status, types::InstanceStatus::Cancelled);
    assert_eq!(instance.paid_from, 1741778021 + 3 * 30 * 24 * 60 * 60); // Everything has been claimed.
    assert_eq!(instance.paid_until, 1741778021 + 3 * 30 * 24 * 60 * 60);

    // Attempt to remove provider with instances. It should fail.
    let remove = types::ProviderRemove {
        provider: keys::alice::address(),
    };

    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderRemove", remove.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 5); // Provider has instances.

    // Remove instance.
    let remove = types::InstanceRemove {
        provider: keys::alice::address(),
        id: 0.into(),
    };

    // Only the scheduler app from the correct node should be allowed to remove instances.
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceRemove", remove.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Ensure we are after paid_until to test the claim case.
    mock.runtime_header.timestamp = instance.paid_until + 10;
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    // Scheduler app from the correct node should be allowed to remove instances.
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceRemove", remove.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query the instances.
    let instances: Vec<types::Instance> = signer_alice
        .query(
            &ctx,
            "roflmarket.Instances",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(instances.len(), 0, "instance should be removed");

    // Query instance commands.
    let cmds: Vec<types::QueuedCommand> = signer_alice
        .query(
            &ctx,
            "roflmarket.InstanceCommands",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(cmds.len(), 0, "instance commands should be removed");

    // Query offer.
    let offer: types::Offer = signer_alice
        .query(
            &ctx,
            "roflmarket.Offer",
            types::OfferQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(offer.capacity, 1, "offer capacity should be updated");

    // Query the provider metadata.
    let provider: types::Provider = signer_alice
        .query(
            &ctx,
            "roflmarket.Provider",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(
        provider.instances_count, 0,
        "instance count should be decremented"
    );

    // Remove provider.
    let remove = types::ProviderRemove {
        provider: keys::alice::address(),
    };

    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderRemove", remove.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Query all providers.
    let providers: Vec<types::Provider> = signer_alice
        .query(&ctx, "roflmarket.Providers", ())
        .unwrap();
    assert!(providers.is_empty(), "there should be no providers");

    // Query offers.
    let offers: Vec<types::Offer> = signer_alice
        .query(
            &ctx,
            "roflmarket.Offers",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(offers.len(), 0, "there should be no offers");
}

#[test]
fn test_instance_node_reassignment() {
    let mut mock = mock::Mock {
        epoch: 42,
        runtime_header: Header {
            timestamp: 1741778021,
            ..Default::default()
        },
        ..Default::default()
    };
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Summary of keys used for this test:
    //
    // alice: provider
    // bob: provider's first node
    // charlie (ed25519 key): provider's second node
    // charlie: instance/app deployer
    // dave: provider's scheduler app
    //
    let node_bob = keys::bob::pk_ed25519().into();
    let node_second = keys::charlie::pk_ed25519().into();
    let node_unknown = keys::alice::pk_ed25519().into();

    // Create the scheduler app.
    let create = rofl::types::Create {
        scheme: rofl::types::IdentifierScheme::CreatorNonce,
        ..Default::default()
    };
    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "rofl.Create", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let scheduler_app: rofl::app_id::AppId =
        cbor::from_value(dispatch_result.result.unwrap()).unwrap();

    // Create a provider with two nodes.
    let create = types::ProviderCreate {
        nodes: vec![node_bob, node_second],
        scheduler_app,
        payment_address: types::PaymentAddress::Native(keys::alice::address()),
        offers: vec![types::Offer {
            payment: types::Payment::Native {
                denomination: Denomination::NATIVE,
                terms: BTreeMap::from([(types::Term::Month, 10_000)]),
            },
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            capacity: 1,
            ..Default::default()
        }],
        metadata: Default::default(),
    };
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Scheduler app running on bob's node.
    let registration_bob = rofl::types::Registration {
        app: scheduler_app,
        node_id: node_bob,
        extra_keys: vec![keys::dave::pk()],
        ..Default::default()
    };
    rofl::state::update_registration(registration_bob.clone()).unwrap();

    // Create and accept an instance on bob's node.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: None,
        deployment: Some(Default::default()),
        term: types::Term::Month,
        term_count: 1,
    };
    let mut signer_charlie = mock::Signer::new(0, keys::charlie::sigspec());
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    let accept = types::InstanceAccept {
        provider: keys::alice::address(),
        ids: vec![0.into()],
        metadata: Default::default(),
    };
    let mut signer_dave = mock::Signer::new(0, keys::dave::sigspec());
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceAccept", accept);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    fn query_instance<C: oasis_runtime_sdk::Context>(ctx: &C) -> types::Instance {
        mock::Signer::new(0, keys::alice::sigspec())
            .query(
                ctx,
                "roflmarket.Instance",
                types::InstanceQuery {
                    provider: keys::alice::address(),
                    id: 0.into(),
                },
            )
            .unwrap()
    }
    assert_eq!(query_instance(&ctx).node_id, Some(node_bob));

    // Scheduler app now runs on the second node and attempts a takeover.
    let registration_second = rofl::types::Registration {
        node_id: node_second,
        ..registration_bob.clone()
    };
    rofl::state::update_registration(registration_second).unwrap();

    let takeover = |node_id, expected_node_id| types::InstanceUpdate {
        provider: keys::alice::address(),
        updates: vec![types::Update {
            id: 0.into(),
            node_id: Some(node_id),
            expected_node_id,
            ..Default::default()
        }],
    };

    // Reassigning to a node that is not one of the provider's nodes should fail.
    let dispatch_result = signer_dave.call(
        &ctx,
        "roflmarket.InstanceUpdate",
        takeover(node_unknown, Some(node_bob)),
    );
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 1); // Invalid argument.

    // Takeover with a stale expected node should fail.
    let dispatch_result = signer_dave.call(
        &ctx,
        "roflmarket.InstanceUpdate",
        takeover(node_second, Some(node_second)),
    );
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 13); // Unexpected instance node.
    assert_eq!(query_instance(&ctx).node_id, Some(node_bob));

    // Takeover with the correct expected node should succeed.
    let dispatch_result = signer_dave.call(
        &ctx,
        "roflmarket.InstanceUpdate",
        takeover(node_second, Some(node_bob)),
    );
    assert!(dispatch_result.result.is_success(), "call should succeed");
    assert_eq!(query_instance(&ctx).node_id, Some(node_second));

    // A concurrent takeover that observed the old node should now fail.
    let dispatch_result = signer_dave.call(
        &ctx,
        "roflmarket.InstanceUpdate",
        takeover(node_second, Some(node_bob)),
    );
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 13); // Unexpected instance node.

    // Updates without an expected node remain unconditional.
    let dispatch_result = signer_dave.call(
        &ctx,
        "roflmarket.InstanceUpdate",
        takeover(node_second, None),
    );
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Payment can still be claimed after the node changed mid-term.
    mock.runtime_header.timestamp += 24 * 60 * 60; // One day.
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    let prev_balance = Accounts::get_balance(keys::alice::address(), Denomination::NATIVE).unwrap();
    let claim = types::InstanceClaimPayment {
        provider: keys::alice::address(),
        instances: vec![0.into()],
    };
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceClaimPayment", claim);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    let new_balance = Accounts::get_balance(keys::alice::address(), Denomination::NATIVE).unwrap();
    assert_eq!(new_balance - prev_balance, 333); // 1/30 * 10_000.
    assert_eq!(
        query_instance(&ctx).paid_from,
        1741778021 + 24 * 60 * 60,
        "one day should be claimed"
    );
}

#[test]
fn test_instance_change_admin() {
    let mut mock = mock::Mock::default();
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Create a provider.
    let create = types::ProviderCreate {
        offers: vec![types::Offer {
            payment: types::Payment::Native {
                denomination: Denomination::NATIVE,
                terms: BTreeMap::from([(types::Term::Month, 10_000)]),
            },
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            capacity: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Create an instance.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: None, // Caller.
        deployment: Some(types::Deployment::default()),
        term: types::Term::Month,
        term_count: 1,
    };

    let mut signer_charlie = mock::Signer::new(0, keys::charlie::sigspec());
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Fake provider accepting the instance.
    let mut instance = state::get_instance(keys::alice::address(), 0.into()).unwrap();
    instance.status = types::InstanceStatus::Accepted;
    state::set_instance(instance);

    // Queue a command.
    let exec = types::InstanceExecuteCmds {
        provider: keys::alice::address(),
        id: 0.into(),
        cmds: vec![b"do the thing. now!".to_vec()],
    };
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceExecuteCmds", exec);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure instance has been correctly configured.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.admin, keys::charlie::address());
    assert!(instance.deployment.is_some());
    assert_eq!(instance.cmd_count, 1);

    // Transfer instance to a new admin and then back again.
    let change_admin = types::InstanceChangeAdmin {
        provider: keys::alice::address(),
        id: 0.into(),
        admin: keys::erin::address(),
    };
    let accept_admin = types::InstanceAcceptAdmin {
        provider: keys::alice::address(),
        id: 0.into(),
    };
    let query_instance = |signer: &mock::Signer| -> types::Instance {
        signer
            .query(
                &ctx,
                "roflmarket.Instance",
                types::InstanceQuery {
                    provider: keys::alice::address(),
                    id: 0.into(),
                },
            )
            .unwrap()
    };

    // Only the current instance admin should be allowed to change the admin.
    let mut signer_erin = mock::Signer::new(0, keys::erin::sigspec());
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceChangeAdmin", change_admin.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Nobody should be able to accept the admin change before it is proposed.
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceAcceptAdmin", accept_admin.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Instance admin should be allowed to propose a new admin of an instance.
    let dispatch_result =
        signer_charlie.call(&ctx, "roflmarket.InstanceChangeAdmin", change_admin.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure the admin has not yet changed.
    let instance = query_instance(&signer_alice);
    assert_eq!(
        instance.admin,
        keys::charlie::address(),
        "admin should not be changed before the new admin accepts"
    );
    assert_eq!(instance.pending_admin, Some(keys::erin::address()));
    assert!(
        instance.deployment.is_some(),
        "deployment should not be cleared before the new admin accepts"
    );
    assert_eq!(
        instance.cmd_count, 1,
        "queued commands should not be cleared before the new admin accepts"
    );

    // Only the pending admin should be allowed to accept the change.
    for signer in [
        &mut signer_charlie,
        &mut mock::Signer::new(0, keys::dave::sigspec()),
    ] {
        let dispatch_result =
            signer.call(&ctx, "roflmarket.InstanceAcceptAdmin", accept_admin.clone());
        assert!(!dispatch_result.result.is_success(), "call should fail");
        let (module, code) = dispatch_result.result.unwrap_failed();
        assert_eq!(module, "roflmarket");
        assert_eq!(code, 4); // Forbidden.
    }

    // Pending admin should be allowed to accept the change.
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceAcceptAdmin", accept_admin.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure instance has been correctly updated.
    let instance = query_instance(&signer_alice);
    assert_eq!(
        instance.admin,
        keys::erin::address(),
        "admin should be changed"
    );
    assert_eq!(
        instance.pending_admin, None,
        "pending admin should be cleared"
    );
    assert_eq!(
        instance.deployment, None,
        "deployment should be cleared on transfer"
    );
    assert_eq!(
        instance.cmd_count, 0,
        "queued commands should be cleared on transfer"
    );
    let cmds: Vec<types::QueuedCommand> = signer_alice
        .query(
            &ctx,
            "roflmarket.InstanceCommands",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert!(
        cmds.is_empty(),
        "queued commands should be removed on transfer"
    );

    // Accepting again should fail as there is no pending change.
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceAcceptAdmin", accept_admin.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Change the instance back.
    let change_admin = types::InstanceChangeAdmin {
        provider: keys::alice::address(),
        id: 0.into(),
        admin: keys::charlie::address(),
    };

    // Old admin should not be allowed to change.
    let dispatch_result =
        signer_charlie.call(&ctx, "roflmarket.InstanceChangeAdmin", change_admin.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Instance admin should be allowed to propose transferring the instance back.
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceChangeAdmin", change_admin.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let instance = query_instance(&signer_alice);
    assert_eq!(instance.pending_admin, Some(keys::charlie::address()));

    // Instance admin should be allowed to cancel the pending change by proposing itself.
    let cancel_change_admin = types::InstanceChangeAdmin {
        provider: keys::alice::address(),
        id: 0.into(),
        admin: keys::erin::address(),
    };
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceChangeAdmin", cancel_change_admin);
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let instance = query_instance(&signer_alice);
    assert_eq!(instance.admin, keys::erin::address());
    assert_eq!(
        instance.pending_admin, None,
        "pending admin should be cleared"
    );

    // Previously proposed admin should no longer be able to accept.
    let dispatch_result =
        signer_charlie.call(&ctx, "roflmarket.InstanceAcceptAdmin", accept_admin.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 4); // Forbidden.

    // Propose again and accept.
    let dispatch_result =
        signer_erin.call(&ctx, "roflmarket.InstanceChangeAdmin", change_admin.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let dispatch_result =
        signer_charlie.call(&ctx, "roflmarket.InstanceAcceptAdmin", accept_admin.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Ensure instance has been correctly updated.
    let instance = query_instance(&signer_alice);
    assert_eq!(instance.admin, keys::charlie::address());
    assert_eq!(instance.pending_admin, None);
}

#[test]
fn test_instance_change_admin_contract() {
    let mut mock = mock::Mock::default();
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Create a provider.
    let create = types::ProviderCreate {
        offers: vec![types::Offer {
            payment: types::Payment::Native {
                denomination: Denomination::NATIVE,
                terms: BTreeMap::from([(types::Term::Month, 10_000)]),
            },
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            capacity: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Create an instance.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: None, // Caller.
        deployment: None,
        term: types::Term::Month,
        term_count: 1,
    };
    let mut signer_charlie = mock::Signer::new(0, keys::charlie::sigspec());
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Propose a smart contract (which cannot sign transactions) as the new admin.
    let contract = [0x42; 20];
    let contract_address = Address::from_eth(&contract);
    let change_admin = types::InstanceChangeAdmin {
        provider: keys::alice::address(),
        id: 0.into(),
        admin: contract_address,
    };
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceChangeAdmin", change_admin);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // The contract accepts the change via a subcall, the same way the EVM subcall precompile
    // dispatches calls on behalf of a contract.
    let accept_admin = |caller: [u8; 20]| {
        subcall::call(
            &ctx,
            subcall::SubcallInfo {
                caller: CallerAddress::EthAddress(caller),
                method: "roflmarket.InstanceAcceptAdmin".to_string(),
                body: cbor::to_value(types::InstanceAcceptAdmin {
                    provider: keys::alice::address(),
                    id: 0.into(),
                }),
                max_depth: 8,
                max_gas: 1_000_000,
                read_only: false,
            },
            subcall::AllowAllValidator,
        )
        .expect("subcall should be dispatched")
    };

    // A different contract should not be able to accept.
    let result = accept_admin([0x43; 20]);
    assert!(!result.call_result.is_success(), "call should fail");

    // The pending admin contract should be able to accept.
    let result = accept_admin(contract);
    assert!(result.call_result.is_success(), "call should succeed");

    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();
    assert_eq!(instance.admin, contract_address, "admin should be changed");
    assert_eq!(instance.pending_admin, None);
}

#[test]
fn test_instance_create_with_admin() {
    let mut mock = mock::Mock::default();
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Create a provider.
    let create = types::ProviderCreate {
        offers: vec![types::Offer {
            payment: types::Payment::Native {
                denomination: Denomination::NATIVE,
                terms: BTreeMap::from([(types::Term::Month, 10_000)]),
            },
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            capacity: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    let query_instance = |id: u64| -> types::Instance {
        signer_alice
            .query(
                &ctx,
                "roflmarket.Instance",
                types::InstanceQuery {
                    provider: keys::alice::address(),
                    id: id.into(),
                },
            )
            .unwrap()
    };

    // Create an instance requesting a different admin.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: Some(keys::erin::address()),
        deployment: Some(types::Deployment::default()),
        term: types::Term::Month,
        term_count: 1,
    };
    let mut signer_charlie = mock::Signer::new(0, keys::charlie::sigspec());
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // The caller should be the admin until the requested admin accepts.
    let instance = query_instance(0);
    assert_eq!(instance.creator, keys::charlie::address());
    assert_eq!(
        instance.admin,
        keys::charlie::address(),
        "caller should be the initial admin"
    );
    assert_eq!(
        instance.pending_admin,
        Some(keys::erin::address()),
        "requested admin should be pending"
    );
    assert!(instance.deployment.is_some());

    // Requested admin should be allowed to accept the change.
    let mut signer_erin = mock::Signer::new(0, keys::erin::sigspec());
    let dispatch_result = signer_erin.call(
        &ctx,
        "roflmarket.InstanceAcceptAdmin",
        types::InstanceAcceptAdmin {
            provider: keys::alice::address(),
            id: 0.into(),
        },
    );
    assert!(dispatch_result.result.is_success(), "call should succeed");

    let instance = query_instance(0);
    assert_eq!(instance.creator, keys::charlie::address());
    assert_eq!(
        instance.admin,
        keys::erin::address(),
        "admin should be changed"
    );
    assert_eq!(instance.pending_admin, None);
    assert_eq!(
        instance.deployment, None,
        "deployment should be cleared on transfer"
    );

    // Requesting the caller as the admin should not result in a pending change.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: Some(keys::charlie::address()),
        deployment: None,
        term: types::Term::Month,
        term_count: 1,
    };
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");

    let instance = query_instance(1);
    assert_eq!(instance.admin, keys::charlie::address());
    assert_eq!(instance.pending_admin, None);
}

#[test]
fn test_instance_accept_timeout() {
    let mut mock = mock::Mock {
        epoch: 42,
        runtime_header: Header {
            timestamp: 1741778021,
            ..Default::default()
        },
        ..Default::default()
    };
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Summary of keys used for this test:
    //
    // alice: provider
    // bob: provider's node hosting the scheduler app
    // charlie: instance/app deployer
    // dave: provider's scheduler app
    //

    // Create the scheduler app.
    let create = rofl::types::Create {
        scheme: rofl::types::IdentifierScheme::CreatorNonce,
        ..Default::default()
    };

    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "rofl.Create", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let scheduler_app: rofl::app_id::AppId =
        cbor::from_value(dispatch_result.result.unwrap()).unwrap();

    // Create a provider.
    let create = types::ProviderCreate {
        nodes: vec![keys::bob::pk_ed25519().into()], // Bob seems like a nice node.
        scheduler_app,
        payment_address: types::PaymentAddress::Native(keys::alice::address()),
        offers: vec![types::Offer {
            payment: types::Payment::Native {
                denomination: Denomination::NATIVE,
                terms: BTreeMap::from([(types::Term::Month, 10_000)]),
            },
            resources: types::Resources {
                tee: types::TeeType::TDX,
                memory: 512,
                cpus: 1,
                storage: 1024,
                gpu: None,
            },
            capacity: 1,
            ..Default::default()
        }],
        metadata: Default::default(),
    };

    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Create a mock instance of the scheduler app where dave is an authorized key.
    let fake_registration = rofl::types::Registration {
        app: scheduler_app,
        node_id: keys::bob::pk_ed25519().into(), // Bob is a nice approved node.
        extra_keys: vec![keys::dave::pk()],
        ..Default::default()
    };
    rofl::state::update_registration(fake_registration).unwrap();

    // Create an instance.
    let create = types::InstanceCreate {
        provider: keys::alice::address(),
        offer: 0.into(),
        admin: None, // Caller.
        deployment: None,
        term: types::Term::Month,
        term_count: 1,
    };

    let mut signer_charlie = mock::Signer::new(0, keys::charlie::sigspec());
    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Simulate the provider not accepting an instance so that the accept timeout passes.
    mock.runtime_header.timestamp += 1800; // Default accept timeout is 300 sec.
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    // Make sure the provider cannot claim anything in case the instance has not been accepted.
    let claim = types::InstanceClaimPayment {
        provider: keys::alice::address(),
        instances: vec![0.into()],
    };

    let mut signer_dave = mock::Signer::new(0, keys::dave::sigspec());
    let dispatch_result = signer_dave.call(&ctx, "roflmarket.InstanceClaimPayment", claim.clone());
    assert!(!dispatch_result.result.is_success(), "call should fail");
    let (module, code) = dispatch_result.result.unwrap_failed();
    assert_eq!(module, "roflmarket");
    assert_eq!(code, 1); // Invalid argument.

    // Query instance.
    let instance: types::Instance = signer_alice
        .query(
            &ctx,
            "roflmarket.Instance",
            types::InstanceQuery {
                provider: keys::alice::address(),
                id: 0.into(),
            },
        )
        .unwrap();

    // Instance should hold its prepayment.
    let payment_address = Address::from_eth(&instance.payment_address);
    let balance = Accounts::get_balance(payment_address, Denomination::NATIVE).unwrap();
    assert_eq!(balance, 10_000);

    // The deployer has enough of waiting so a cancellation is issued.
    let cancel = types::InstanceCancel {
        provider: keys::alice::address(),
        id: 0.into(),
    };

    let dispatch_result = signer_charlie.call(&ctx, "roflmarket.InstanceCancel", cancel.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Instance should be fully refunded.
    let payment_address = Address::from_eth(&instance.payment_address);
    let balance = Accounts::get_balance(payment_address, Denomination::NATIVE).unwrap();
    assert_eq!(balance, 0);
    let balance = Accounts::get_balance(keys::charlie::address(), Denomination::NATIVE).unwrap();
    assert_eq!(balance, 1_000_000);

    // Instance should be removed.
    let instances: Vec<types::Instance> = signer_alice
        .query(
            &ctx,
            "roflmarket.Instances",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(instances.len(), 0, "instance should be removed");

    // Provider should have no instances.
    let provider: types::Provider = signer_alice
        .query(
            &ctx,
            "roflmarket.Provider",
            types::ProviderQuery {
                provider: keys::alice::address(),
            },
        )
        .unwrap();
    assert_eq!(
        provider.instances_count, 0,
        "provider should have no instances"
    );
}

#[test]
fn test_endorsement_policy_evaluator() {
    let mut mock = mock::Mock::default();
    let ctx = mock.create_ctx_for_runtime::<TestRuntime>(true);

    TestRuntime::migrate(&ctx);

    // Summary of keys used for this test:
    //
    // alice: provider
    // bob: provider's node and scheduler's RAK
    //

    // Create the scheduler app.
    let create = rofl::types::Create {
        scheme: rofl::types::IdentifierScheme::CreatorNonce,
        ..Default::default()
    };

    let mut signer_alice = mock::Signer::new(0, keys::alice::sigspec());
    let dispatch_result = signer_alice.call(&ctx, "rofl.Create", create);
    assert!(dispatch_result.result.is_success(), "call should succeed");
    let scheduler_app: rofl::app_id::AppId =
        cbor::from_value(dispatch_result.result.unwrap()).unwrap();

    // Create a provider.
    let create = types::ProviderCreate {
        scheduler_app,
        nodes: vec![keys::bob::pk_ed25519().into()], // Bob seems like a nice node.
        ..Default::default()
    };

    let dispatch_result = signer_alice.call(&ctx, "roflmarket.ProviderCreate", create.clone());
    assert!(dispatch_result.result.is_success(), "call should succeed");

    // Create a mock instance of the scheduler app.
    let fake_registration = rofl::types::Registration {
        app: scheduler_app,
        node_id: keys::bob::pk_ed25519().into(), // Bob is a nice approved node.
        rak: keys::bob::pk_ed25519().into(),     // Bob is also a nice RAK.
        ..Default::default()
    };
    rofl::state::update_registration(fake_registration).unwrap();

    // Create a new accepted instance directly in state.
    let accepted_instance = types::Instance {
        provider: keys::alice::address(),
        status: types::InstanceStatus::Accepted,
        node_id: Some(keys::bob::pk_ed25519().into()),
        creator: keys::erin::address(),
        admin: keys::charlie::address(),
        ..Default::default()
    };
    state::set_instance(accepted_instance.clone());

    // Construct a composite endorsement policy evaluator.
    type Evaluator = (
        rofl::policy::BasicEndorsementPolicyEvaluator,
        super::policy::ProviderEndorsementPolicyEvaluator,
    );

    // Mock an endorsed TEE with attested labels.
    let ect = EndorsedCapabilityTEE {
        node_endorsement: SignatureBundle {
            public_key: keys::bob::pk_ed25519().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let provider_label = policy::ProviderLabel {
        provider: keys::alice::address(),
        instance: accepted_instance.id,
    };
    let label_attestation = cbor::to_vec(LabelAttestation {
        labels: BTreeMap::from([(
            policy::LABEL_PROVIDER.to_string(),
            BASE64_STANDARD.encode(cbor::to_vec(provider_label)),
        )]),
        rak: ect.capability_tee.rak,
    });
    let signature = keys::bob::signer()
        .sign(ATTEST_LABELS_SIGNATURE_CONTEXT, &label_attestation)
        .unwrap();
    let provider_attestation = policy::ProviderAttestation {
        label_attestation,
        signature: signature.into(),
    };
    let metadata = BTreeMap::from([(
        policy::METADATA_KEY_POLICY_PROVIDER_ATTESTATION.to_string(),
        BASE64_STANDARD.encode(cbor::to_vec(provider_attestation)),
    )]);

    let tcs = [
        (
            vec![Box::new(rofl::policy::AllowedEndorsement::Provider(
                keys::alice::address(),
            ))],
            true,
        ),
        (
            vec![Box::new(rofl::policy::AllowedEndorsement::And(vec![
                Box::new(rofl::policy::AllowedEndorsement::Provider(
                    keys::alice::address(),
                )),
                Box::new(rofl::policy::AllowedEndorsement::Node(
                    keys::bob::pk_ed25519().into(),
                )),
            ]))],
            true,
        ),
        (
            vec![Box::new(
                rofl::policy::AllowedEndorsement::ProviderInstanceAdmin(keys::charlie::address()),
            )],
            true,
        ),
        (
            vec![Box::new(
                rofl::policy::AllowedEndorsement::ProviderInstanceAdmin(keys::dave::address()),
            )],
            false,
        ),
        (
            vec![Box::new(
                rofl::policy::AllowedEndorsement::ProviderInstanceCreator(keys::erin::address()),
            )],
            true,
        ),
        (
            vec![Box::new(
                rofl::policy::AllowedEndorsement::ProviderInstanceCreator(keys::charlie::address()),
            )],
            false,
        ),
        (
            vec![Box::new(rofl::policy::AllowedEndorsement::Provider(
                keys::bob::address(),
            ))],
            false,
        ),
        (
            vec![Box::new(rofl::policy::AllowedEndorsement::Provider(
                keys::charlie::address(),
            ))],
            false,
        ),
        (
            vec![Box::new(rofl::policy::AllowedEndorsement::And(vec![
                Box::new(rofl::policy::AllowedEndorsement::Provider(
                    keys::alice::address(),
                )),
                Box::new(rofl::policy::AllowedEndorsement::Node(
                    keys::charlie::pk_ed25519().into(),
                )),
            ]))],
            false,
        ),
    ];

    for (idx, tc) in tcs.iter().enumerate() {
        let result = Evaluator::verify(&ctx, &tc.0, &ect, &metadata);
        if tc.1 {
            result.context(format!("test case {idx}")).unwrap();
        } else {
            result.unwrap_err();
        }
    }
}
