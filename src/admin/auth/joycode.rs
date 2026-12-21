//! JoyCode browser authorization flow (CN only).
//!
//! JoyCode's SSO page redirects the browser to
//! `http://127.0.0.1:<port>/?pt_key=…&authKey=…`; the `pt_key` rides the query
//! string, so the operator copies the address bar back into the panel instead of
//! the gateway having to receive it in-process (it runs on another machine).
//! Same paste shape as CodeArts/TRAE.
//!
//! One flow at a time is a global admin constraint; the pasted callback's
//! `authKey` is compared against the flow's stored value to bind it.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::config::Region;
use crate::error::{ErrorKind, GatewayError};
use crate::providers::joycode::login;
use crate::storage::AuthFlowRow;

use crate::admin::account::persist_joycode_session;
use crate::admin::AdminState;

use super::flow::{flow_aad, view, FlowView};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JoycodeFlowSecrets {
    auth_key: String,
}

impl Drop for JoycodeFlowSecrets {
    fn drop(&mut self) {
        self.auth_key.zeroize();
    }
}

impl AdminState {
    pub async fn start_joycode_flow(&self, name: Option<String>) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        self.ensure_no_active_flow(now).await?;
        let start = login::begin_with_random_port();
        let flow_id = uuid::Uuid::new_v4().to_string();
        let secrets = JoycodeFlowSecrets {
            auth_key: start.secrets.auth_key.clone(),
        };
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
        let callback_uri = format!(
            "http://127.0.0.1:{}/?pt_key=<pt_key>&authKey={}",
            start.secrets.callback_port, start.secrets.auth_key
        );
        let flow = AuthFlowRow {
            id: flow_id,
            kind: "joycode".into(),
            region: Region::Cn.as_str().into(),
            status: "pending".into(),
            authorize_url: start.authorize_url,
            redirect_uri: callback_uri,
            ticket_id: start.secrets.auth_key.clone(),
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
    pub async fn complete_joycode_flow(
        &self,
        flow_id: &str,
        raw_url: &str,
    ) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        let mut flow = self.joycode_flow(flow_id).await?;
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

        let _guard = self.joycode_flow_locks.lock(&flow.id).await;
        flow = self.joycode_flow(flow_id).await?;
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
        let (pt_key, tenant, login_type) =
            match login::code_from_callback(raw_url, &secrets.auth_key) {
                Ok(parsed) => parsed,
                Err(error) => return Err(error),
            };
        // Probe the pt_key against the catalogue before storing anything.
        let key =
            crate::providers::ProviderKey::new(crate::config::ProviderKind::Joycode, Region::Cn);
        let Some(provider) = self.registry.get(&key) else {
            return Err(GatewayError::new(
                ErrorKind::NoCapacity,
                "provider joycode is not enabled in the configuration",
            ));
        };
        let candidate = crate::accounts::Credential::from_value(serde_json::json!({
            "pt_key": pt_key,
            "tenant": tenant.clone().unwrap_or_default(),
            "login_type": login_type.clone().unwrap_or_default(),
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
                        Some("JoyCode returned an empty catalogue"),
                    )
                    .await;
                return Err(GatewayError::new(
                    ErrorKind::NoCapacity,
                    "JoyCode returned an empty model catalogue for this pt_key",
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
        match persist_joycode_session(
            self,
            pt_key,
            tenant,
            login_type,
            None,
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

    pub async fn joycode_flow_status(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.joycode_flow(flow_id).await?;
        Ok(view(&flow))
    }

    pub async fn cancel_joycode_flow(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.joycode_flow(flow_id).await?;
        let _ = self.storage.admin().cancel_flow(&flow.id).await?;
        let flow = self.joycode_flow(flow_id).await?;
        Ok(view(&flow))
    }

    async fn joycode_flow(&self, flow_id: &str) -> Result<AuthFlowRow, GatewayError> {
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        if flow.kind != "joycode" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is not a JoyCode flow",
            ));
        }
        Ok(flow)
    }
}

fn decrypt_secrets(
    state: &AdminState,
    flow: &AuthFlowRow,
) -> Result<JoycodeFlowSecrets, GatewayError> {
    let mut plaintext = state
        .secret_box
        .decrypt_with_aad(&flow_aad(&flow.id), &flow.secrets_encrypted)
        .map_err(|_| GatewayError::internal("stored authorization secrets cannot be opened"))?;
    let parsed = serde_json::from_slice::<JoycodeFlowSecrets>(&plaintext)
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
    fn the_flow_secret_is_a_hex_auth_key() {
        let start = login::begin_with_random_port();
        let secrets = JoycodeFlowSecrets {
            auth_key: start.secrets.auth_key.clone(),
        };
        assert_eq!(secrets.auth_key.len(), 48);
        assert!(secrets.auth_key.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
