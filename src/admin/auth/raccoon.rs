//! Raccoon (SenseTime 小浣熊) browser authorization flow (CN only).
//!
//! The authorize page redirects the browser to a custom scheme
//! (`office-raccoon://auth/callback?code=…`), so the operator copies the
//! address-bar link back into the panel and the gateway exchanges the code for
//! the session JWT. Same paste shape as CodeArts/TRAE/JoyCode.
//!
//! On completion the catalogue is probed (read-only) and the account's bound
//! device is learned before storing — a bad/expired code never reaches the DB.

use chrono::Utc;

use crate::config::Region;
use crate::error::{ErrorKind, GatewayError};
use crate::providers::raccoon::login;
use crate::storage::AuthFlowRow;

use crate::admin::account::upsert_raccoon_credential;
use crate::admin::AdminState;

use super::flow::{view, FlowView};

impl AdminState {
    pub async fn start_raccoon_flow(&self, name: Option<String>) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        self.ensure_no_active_flow(now).await?;
        let flow_id = uuid::Uuid::new_v4().to_string();
        let expires_at = now
            + chrono::Duration::from_std(self.settings.flow_ttl)
                .unwrap_or_else(|_| chrono::Duration::minutes(10));
        let requested_name = name
            .map(|value| value.trim().chars().take(64).collect::<String>())
            .filter(|value| !value.is_empty());
        // No secret material: the callback carries only a one-shot code, which
        // the exchange consumes; nothing needs to survive between requests.
        let flow = AuthFlowRow {
            id: flow_id,
            kind: "raccoon".into(),
            region: Region::Cn.as_str().into(),
            status: "pending".into(),
            authorize_url: login::authorize_url(),
            redirect_uri: "office-raccoon://auth/callback".into(),
            ticket_id: String::new(),
            secrets_encrypted: String::new(),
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

    pub async fn complete_raccoon_flow(
        &self,
        flow_id: &str,
        raw_url: &str,
    ) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        let mut flow = self.raccoon_flow(flow_id).await?;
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

        let _guard = self.raccoon_flow_locks.lock(&flow.id).await;
        flow = self.raccoon_flow(flow_id).await?;
        if flow.status != "pending" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is no longer pending",
            ));
        }
        let code = match login::code_from_callback(raw_url) {
            Ok(code) => code,
            Err(error) => return Err(error),
        };
        let outcome = match login::exchange(&self.http, &self.raccoon_auth_base, &code).await {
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
        // Keep the rotation pair: the desktop exchange returns refresh_token,
        // and storing it is what lets the account renew itself instead of
        // needing a manual re-import every ~2 h.
        let mut credential =
            match crate::providers::raccoon::RaccoonCredential::from_value(&serde_json::json!({
                "access_token": outcome.access_token,
                "refresh_token": outcome.refresh_token,
            })) {
                Ok(credential) => credential,
                Err(error) => {
                    let _ = self
                        .storage
                        .admin()
                        .finish_flow(&flow.id, "failed", None, Some(&error.message))
                        .await;
                    return Err(error);
                }
            };

        // Probe the catalogue (read-only) before storing anything.
        let key =
            crate::providers::ProviderKey::new(crate::config::ProviderKind::Raccoon, Region::Cn);
        let Some(provider) = self.registry.get(&key) else {
            return Err(GatewayError::new(
                ErrorKind::NoCapacity,
                "provider raccoon is not enabled in the configuration",
            ));
        };
        let candidate = crate::accounts::Credential::from_value(serde_json::json!({
            "access_token": credential.access_token,
            "uid": credential.uid,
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
                        Some("Raccoon returned an empty catalogue"),
                    )
                    .await;
                return Err(GatewayError::new(
                    ErrorKind::NoCapacity,
                    "Raccoon returned an empty model catalogue for this token",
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
        // Learn the bound device so later chats reuse the account's real
        // identity instead of a synthesized one (code 200109 risk). Point the
        // probe at the same host as the rest of this deployment.
        let http = crate::providers::raccoon::RaccoonHttp::with_base(
            self.http.clone(),
            self.raccoon_auth_base.clone(),
        );
        if let Ok(value) = http.visit(&credential).await {
            let (device, session) = crate::providers::raccoon::credential::trusted_device(&value);
            credential = credential.with_device(device, session);
        }

        match upsert_raccoon_credential(&self.accounts, &credential, flow.requested_name.as_deref())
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

    pub async fn raccoon_flow_status(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.raccoon_flow(flow_id).await?;
        Ok(view(&flow))
    }

    pub async fn cancel_raccoon_flow(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.raccoon_flow(flow_id).await?;
        let _ = self.storage.admin().cancel_flow(&flow.id).await?;
        let flow = self.raccoon_flow(flow_id).await?;
        Ok(view(&flow))
    }

    async fn raccoon_flow(&self, flow_id: &str) -> Result<AuthFlowRow, GatewayError> {
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        if flow.kind != "raccoon" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is not a Raccoon flow",
            ));
        }
        Ok(flow)
    }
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
    fn the_authorize_url_is_the_desktop_page() {
        assert!(login::authorize_url().starts_with("https://xiaohuanxiong.com/authorize"));
    }
}
