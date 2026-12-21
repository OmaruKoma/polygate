//! Loomy (讯飞) browser authorization flow (CN only).
//!
//! Three hops (see `crate::providers::loomy::login`): create the login request,
//! the operator signs in and pastes the `loomy-desktop://auth/callback` link,
//! the gateway exchanges the code for website cookies and then mints the model
//! session from those cookies. The session is what the provider already
//! consumes, so nothing downstream changes.
//!
//! One flow at a time; the pasted link's `state`/`request_id` bind it.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::config::Region;
use crate::error::{ErrorKind, GatewayError};
use crate::providers::loomy::login::{self, LoginSecrets};
use crate::storage::AuthFlowRow;

use crate::admin::account::persist_loomy_session;
use crate::admin::AdminState;

use super::flow::{flow_aad, view, FlowView};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LoomyFlowSecrets {
    code_verifier: String,
    state: String,
    request_id: String,
}

impl From<&LoginSecrets> for LoomyFlowSecrets {
    fn from(secrets: &LoginSecrets) -> Self {
        Self {
            code_verifier: secrets.code_verifier.clone(),
            state: secrets.state.clone(),
            request_id: secrets.request_id.clone(),
        }
    }
}

impl From<&LoomyFlowSecrets> for LoginSecrets {
    fn from(secrets: &LoomyFlowSecrets) -> Self {
        Self {
            code_verifier: secrets.code_verifier.clone(),
            state: secrets.state.clone(),
            request_id: secrets.request_id.clone(),
        }
    }
}

impl Drop for LoomyFlowSecrets {
    fn drop(&mut self) {
        self.code_verifier.zeroize();
        self.state.zeroize();
        self.request_id.zeroize();
    }
}

impl AdminState {
    pub async fn start_loomy_flow(&self, name: Option<String>) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        self.ensure_no_active_flow(now).await?;
        let start = login::begin(&self.http, &self.loomy_auth_base).await?;
        let flow_id = uuid::Uuid::new_v4().to_string();
        let secrets = LoomyFlowSecrets::from(&start.secrets);
        let encoded = serde_json::to_vec(&secrets)
            .map_err(|_| GatewayError::internal("cannot encode authorization secrets"))?;
        let encrypted = self
            .secret_box
            .encrypt_with_aad(&flow_aad(&flow_id), &encoded)
            .map_err(|_| GatewayError::internal("cannot protect authorization secrets"))?;
        let expires_at = now
            + chrono::Duration::from_std(self.settings.flow_ttl)
                .unwrap_or_else(|_| chrono::Duration::minutes(10));
        let requested_name = name
            .map(|value| value.trim().chars().take(64).collect::<String>())
            .filter(|value| !value.is_empty());
        let flow = AuthFlowRow {
            id: flow_id,
            kind: "loomy".into(),
            region: Region::Cn.as_str().into(),
            status: "pending".into(),
            authorize_url: start.authorize_url,
            redirect_uri: "loomy-desktop://auth/callback".into(),
            ticket_id: secrets.request_id.clone(),
            secrets_encrypted: encrypted,
            requested_name,
            account_id: None,
            error: None,
            created_at: now,
            expires_at,
            completed_at: None,
        };
        if let Err(error) = self.storage.admin().create_flow(&flow).await {
            if self.storage.admin().active_flow(now).await?.is_some() {
                return Err(GatewayError::new(
                    ErrorKind::BadRequest,
                    "another authorization is already in progress",
                ));
            }
            return Err(error);
        }
        Ok(view(&flow))
    }

    pub async fn complete_loomy_flow(
        &self,
        flow_id: &str,
        raw_url: &str,
    ) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        let mut flow = self.loomy_flow(flow_id).await?;
        if flow.status != "pending" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is no longer pending",
            ));
        }
        if flow.expires_at <= now {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow has expired; start a new login",
            ));
        }
        let _guard = self.loomy_flow_locks.lock(&flow.id).await;
        flow = self.loomy_flow(flow_id).await?;
        if flow.status != "pending" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is no longer pending",
            ));
        }
        let secrets = match decrypt_secrets(self, &flow) {
            Ok(secrets) => secrets,
            Err(error) => {
                let _ = self
                    .storage
                    .admin()
                    .finish_flow(&flow.id, "failed", None, Some(&error.message))
                    .await;
                return Err(error);
            }
        };
        let code = match login::parse_callback(raw_url, &secrets.state, &secrets.request_id) {
            Ok(code) => code,
            Err(error) => return Err(error),
        };
        let login_secrets = LoginSecrets::from(&secrets);
        let outcome =
            match login::exchange(&self.http, &self.loomy_auth_base, &login_secrets, &code).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    if is_terminal(&error) {
                        let _ = self
                            .storage
                            .admin()
                            .finish_flow(&flow.id, "failed", None, Some(&error.message))
                            .await;
                    }
                    return Err(error);
                }
            };
        // Probe the catalogue before storing (read-only).
        let key =
            crate::providers::ProviderKey::new(crate::config::ProviderKind::Loomy, Region::Cn);
        let Some(provider) = self.registry.get(&key) else {
            return Err(GatewayError::new(
                ErrorKind::NoCapacity,
                "provider loomy is not enabled in the configuration",
            ));
        };
        let candidate = crate::accounts::Credential::from_value(serde_json::json!({
            "session": outcome.session,
            "userid": outcome.userid,
        }));
        match provider.list_models(&candidate).await {
            Ok(models) if !models.is_empty() => {}
            Ok(_) => {
                let _ = self
                    .storage
                    .admin()
                    .finish_flow(
                        &flow.id,
                        "failed",
                        None,
                        Some("Loomy returned an empty catalogue"),
                    )
                    .await;
                return Err(GatewayError::new(
                    ErrorKind::NoCapacity,
                    "Loomy returned an empty model catalogue for this session",
                ));
            }
            Err(error) => {
                if is_terminal(&error) {
                    let _ = self
                        .storage
                        .admin()
                        .finish_flow(&flow.id, "failed", None, Some(&error.message))
                        .await;
                }
                return Err(error);
            }
        }
        let expires_at = now.timestamp() + crate::providers::loomy::region::SESSION_TTL_SECONDS;
        let userid = if outcome.userid.is_empty() {
            None
        } else {
            Some(outcome.userid.clone())
        };
        match persist_loomy_session(
            self,
            outcome.session.clone(),
            userid,
            expires_at,
            flow.requested_name.as_deref(),
        )
        .await
        {
            Ok(account) => {
                self.storage
                    .admin()
                    .finish_flow(&flow.id, "succeeded", Some(&account.id), None)
                    .await?;
                Ok(FlowView {
                    flow_id: flow.id,
                    status: "succeeded".into(),
                    region: flow.region,
                    authorize_url: flow.authorize_url,
                    created_at: flow.created_at,
                    expires_at: flow.expires_at,
                    account_id: Some(account.id),
                    error: None,
                })
            }
            Err(error) => {
                let _ = self
                    .storage
                    .admin()
                    .finish_flow(&flow.id, "failed", None, Some(&error.message))
                    .await;
                Err(error)
            }
        }
    }

    pub async fn loomy_flow_status(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.loomy_flow(flow_id).await?;
        Ok(view(&flow))
    }

    pub async fn cancel_loomy_flow(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.loomy_flow(flow_id).await?;
        let _ = self.storage.admin().cancel_flow(&flow.id).await?;
        let flow = self.loomy_flow(flow_id).await?;
        Ok(view(&flow))
    }

    async fn loomy_flow(&self, flow_id: &str) -> Result<AuthFlowRow, GatewayError> {
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        if flow.kind != "loomy" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is not a Loomy flow",
            ));
        }
        Ok(flow)
    }
}

fn decrypt_secrets(
    state: &AdminState,
    flow: &AuthFlowRow,
) -> Result<LoomyFlowSecrets, GatewayError> {
    let mut plaintext = state
        .secret_box
        .decrypt_with_aad(&flow_aad(&flow.id), &flow.secrets_encrypted)
        .map_err(|_| GatewayError::internal("stored authorization secrets cannot be opened"))?;
    let parsed = serde_json::from_slice::<LoomyFlowSecrets>(&plaintext)
        .map_err(|_| GatewayError::internal("stored authorization secrets are invalid"));
    plaintext.zeroize();
    parsed
}

fn is_terminal(error: &GatewayError) -> bool {
    !matches!(
        error.kind,
        ErrorKind::Timeout
            | ErrorKind::Transport
            | ErrorKind::UpstreamServer
            | ErrorKind::RateLimited
            | ErrorKind::NoCapacity
    )
}
