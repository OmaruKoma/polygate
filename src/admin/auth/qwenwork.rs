//! QwenWork browser authorization flow (CN only).
//!
//! QwenWork signs in with a public-client PKCE flow whose redirect is a
//! loopback URL (`http://127.0.0.1:<port>/oauth/callback`). The gateway runs on
//! a different machine than the operator's browser, so the flow is completed by
//! pasting the address bar back into the panel
//! (`POST /admin/api/auth/qwenwork/{flow_id}/complete`), exactly like CodeArts.
//!
//! One flow at a time is a global admin constraint; the pasted callback's
//! `state` is compared against the flow's stored value to bind it.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::config::Region;
use crate::error::{ErrorKind, GatewayError};
use crate::providers::qwenwork::login::{self, LoginSecrets};
use crate::storage::AuthFlowRow;

use crate::admin::account::persist_qwenwork_session;
use crate::admin::AdminState;

use super::flow::{flow_aad, view, FlowView};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QwenworkFlowSecrets {
    code_verifier: String,
    redirect_uri: String,
    state: String,
}

impl From<LoginSecrets> for QwenworkFlowSecrets {
    fn from(secrets: LoginSecrets) -> Self {
        Self {
            code_verifier: secrets.code_verifier.clone(),
            redirect_uri: secrets.redirect_uri.clone(),
            state: secrets.state.clone(),
        }
    }
}

impl From<&QwenworkFlowSecrets> for LoginSecrets {
    fn from(secrets: &QwenworkFlowSecrets) -> Self {
        Self {
            code_verifier: secrets.code_verifier.clone(),
            redirect_uri: secrets.redirect_uri.clone(),
            state: secrets.state.clone(),
        }
    }
}

impl Drop for QwenworkFlowSecrets {
    fn drop(&mut self) {
        self.code_verifier.zeroize();
        self.state.zeroize();
    }
}

impl AdminState {
    pub async fn start_qwenwork_flow(
        &self,
        name: Option<String>,
    ) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        self.ensure_no_active_flow(now).await?;
        let port = url::Url::parse(&self.settings.redirect_url)
            .ok()
            .and_then(|url| url.port_or_known_default())
            .unwrap_or(8787);
        let start = self.qwenwork_auth.begin(port);
        let flow_id = uuid::Uuid::new_v4().to_string();
        let secrets = QwenworkFlowSecrets::from(start.secrets);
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
            kind: "qwenwork".into(),
            region: Region::Cn.as_str().into(),
            status: "pending".into(),
            authorize_url: start.authorize_url,
            redirect_uri: secrets.redirect_uri.clone(),
            ticket_id: secrets.state.clone(),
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

    /// Complete a pending flow from the callback URL the browser ended on.
    /// Token values never enter the returned view.
    pub async fn complete_qwenwork_flow(
        &self,
        flow_id: &str,
        raw_url: &str,
    ) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        let mut flow = self.qwenwork_flow(flow_id).await?;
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

        let _guard = self.qwenwork_flow_locks.lock(&flow.id).await;
        flow = self.qwenwork_flow(flow_id).await?;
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
        let (code, pasted_state) = match login::code_from_callback(raw_url) {
            Ok(parsed) => parsed,
            Err(error) => return Err(error),
        };
        // Bind the pasted callback to this flow: the authorize response echoes
        // the `state` we generated. A mismatch means another login's callback.
        if let Some(state) = pasted_state {
            if state != secrets.state {
                return Err(GatewayError::new(
                    ErrorKind::BadRequest,
                    "the pasted callback does not belong to this login; start a new one",
                ));
            }
        }
        let login_secrets = LoginSecrets::from(&secrets);
        match self.qwenwork_auth.exchange(&code, &login_secrets).await {
            Ok(outcome) => {
                let access_token = outcome.access_token.clone();
                let refresh_token = outcome.refresh_token.clone();
                let expires_at = outcome.expires_at;
                let account = match persist_qwenwork_session(
                    self,
                    access_token,
                    refresh_token,
                    expires_at,
                    flow.requested_name.as_deref(),
                )
                .await
                {
                    Ok(account) => account,
                    Err(error) => {
                        let _ = self
                            .storage
                            .admin()
                            .finish_flow(&flow.id, "failed", None, Some(&error.message))
                            .await;
                        return Err(error);
                    }
                };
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
                if is_terminal(&error) {
                    let _ = self
                        .storage
                        .admin()
                        .finish_flow(&flow.id, "failed", None, Some(&error.message))
                        .await;
                }
                Err(error)
            }
        }
    }

    pub async fn qwenwork_flow_status(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.qwenwork_flow(flow_id).await?;
        Ok(view(&flow))
    }

    pub async fn cancel_qwenwork_flow(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.qwenwork_flow(flow_id).await?;
        let _ = self.storage.admin().cancel_flow(&flow.id).await?;
        let flow = self.qwenwork_flow(flow_id).await?;
        Ok(view(&flow))
    }

    async fn qwenwork_flow(&self, flow_id: &str) -> Result<AuthFlowRow, GatewayError> {
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        if flow.kind != "qwenwork" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is not a QwenWork flow",
            ));
        }
        Ok(flow)
    }
}

fn decrypt_secrets(
    state: &AdminState,
    flow: &AuthFlowRow,
) -> Result<QwenworkFlowSecrets, GatewayError> {
    let mut plaintext = state
        .secret_box
        .decrypt_with_aad(&flow_aad(&flow.id), &flow.secrets_encrypted)
        .map_err(|_| GatewayError::internal("stored authorization secrets cannot be opened"))?;
    let parsed = serde_json::from_slice::<QwenworkFlowSecrets>(&plaintext)
        .map_err(|_| GatewayError::internal("stored authorization secrets are invalid"));
    plaintext.zeroize();
    parsed
}

/// Keep the flow pending for conditions a retry can recover from.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_round_trip_through_the_flow_shape() {
        let client =
            crate::providers::qwenwork::login::QwenworkAuthClient::new(reqwest::Client::new());
        let start = client.begin(8787);
        let stored = QwenworkFlowSecrets::from(start.secrets);
        let back = LoginSecrets::from(&stored);
        assert_eq!(back.redirect_uri, "http://127.0.0.1:8787/oauth/callback");
        assert!(!back.code_verifier.is_empty());
        assert!(back.state.len() >= 8);
    }
}
