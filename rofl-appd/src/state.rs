use oasis_runtime_sdk::{
    core::common::crypto::hash::Hash, crypto::signature::Signer, modules, types::transaction,
};
use rofl_app_core::{client::SubmitTxOpts, prelude::*};

use crate::services::{kms::KmsService, metadata::MetadataService};

/// Shared state available to all API handlers.
pub(crate) struct AppState {
    /// ROFL app environment.
    pub env: Arc<dyn Env>,
    /// Key management service.
    pub kms: Arc<dyn KmsService>,
    /// App provided instance metadata service.
    pub metadata: Arc<dyn MetadataService>,
    /// Transaction endpoint configuration.
    #[cfg(feature = "tx")]
    pub tx: crate::routes::tx::Config,
}

/// ROFL app environment.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait Env: Send + Sync {
    /// ROFL app identifier of the running application.
    fn app_id(&self) -> AppId;

    /// ROFL app configuration.
    async fn app_cfg(&self) -> Result<modules::rofl::types::AppConfig>;

    /// Transaction signer.
    fn signer(&self) -> Arc<dyn Signer>;

    /// Sign a given transaction, submit it and wait for block inclusion.
    ///
    /// Returns the call result and the transaction hash.
    async fn sign_and_submit_tx(
        &self,
        signer: Arc<dyn Signer>,
        tx: transaction::Transaction,
        opts: SubmitTxOpts,
    ) -> Result<(transaction::CallResult, Hash)>;

    /// Securely query the on-chain paratime state.
    async fn query(&self, method: &str, args: Vec<u8>) -> Result<Vec<u8>>;
}

pub(crate) struct EnvImpl<A: App> {
    env: Environment<A>,
}

impl<A: App> EnvImpl<A> {
    pub fn new(env: Environment<A>) -> Self {
        Self { env }
    }
}

#[async_trait]
impl<A: App> Env for EnvImpl<A> {
    fn app_id(&self) -> AppId {
        A::id()
    }

    async fn app_cfg(&self) -> Result<modules::rofl::types::AppConfig> {
        self.env.client().app_cfg().await
    }

    fn signer(&self) -> Arc<dyn Signer> {
        self.env.signer()
    }

    async fn sign_and_submit_tx(
        &self,
        signer: Arc<dyn Signer>,
        tx: transaction::Transaction,
        opts: SubmitTxOpts,
    ) -> Result<(transaction::CallResult, Hash)> {
        self.env
            .client()
            .multi_sign_and_submit_tx_opts(&[signer], tx, opts)
            .await
    }

    async fn query(&self, method: &str, args: Vec<u8>) -> Result<Vec<u8>> {
        let args: cbor::Value = cbor::from_slice(&args)?;
        let round = self.env.client().latest_round().await?;
        let result: cbor::Value = self.env.client().query(round, method, args).await?;
        Ok(cbor::to_vec(result))
    }
}
