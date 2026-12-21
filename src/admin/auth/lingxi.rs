//! Lingxi (灵犀AI助手) web authorization flow (CN only).
//!
//! Two shapes, both stored in the single `auth_flows` slot:
//!
//! * **QR** (`kind = "lingxi-qr"`): create a QR (no login needed), the panel
//!   polls the flow; each status call polls `cardSsoStatus` once and, when the
//!   scan is confirmed, exchanges for the token chain and stores the account.
//!   The QR uuid rides in `redirect_uri`; no secret material needs encryption.
//! * **SMS** (`kind = "lingxi-sms"`): send a code, then `complete` with the
//!   phone+code; the login returns the chain.
//!
//! The catalogue is probed before storing, so a channel-less chain (SMS chains
//! are documented to sometimes lack the model channel) is rejected rather than
//! silently saved.

use chrono::Utc;

use crate::config::Region;
use crate::error::{ErrorKind, GatewayError};
use crate::providers::lingxi::login;
use crate::storage::AuthFlowRow;

use crate::admin::account::upsert_lingxi_credential;
use crate::admin::AdminState;

use super::flow::{view, FlowView};

/// The QR uuid held in a pending `lingxi-qr` flow's `redirect_uri`.
fn qr_uuid(flow: &AuthFlowRow) -> Option<String> {
    flow.redirect_uri
        .strip_prefix("qr:")
        .map(str::to_string)
        .filter(|value| !value.is_empty())
}

impl AdminState {
    /// Create a scan-to-login QR.
    pub async fn start_lingxi_qr_flow(
        &self,
        name: Option<String>,
    ) -> Result<(FlowView, String, String), GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        self.ensure_no_active_flow(now).await?;
        let challenge = login::create_qr(&self.http, &self.lingxi_auth_base).await?;
        let flow_id = uuid::Uuid::new_v4().to_string();
        // A QR usually lives ~5 min; clamp the flow to that so the panel stops
        // polling when the code is dead.
        let ttl = challenge.expire_seconds.clamp(30, 600);
        let expires_at = now + chrono::Duration::seconds(ttl);
        let requested_name = name
            .map(|value| value.trim().chars().take(64).collect::<String>())
            .filter(|value| !value.is_empty());
        let flow = AuthFlowRow {
            id: flow_id,
            kind: "lingxi-qr".into(),
            region: Region::Cn.as_str().into(),
            status: "pending".into(),
            authorize_url: challenge.qr_code_url.clone(),
            redirect_uri: format!("qr:{}", challenge.uuid),
            ticket_id: challenge.uuid.clone(),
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
        Ok((view(&flow), challenge.qr_code_base64, challenge.qr_code_url))
    }

    /// Poll a pending QR flow once; store the account when the scan confirms.
    pub async fn lingxi_qr_flow_status(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        let mut flow = self.lingxi_flow(flow_id, "lingxi-qr").await?;
        if flow.status != "pending" {
            return Ok(view(&flow));
        }
        let Some(uuid) = qr_uuid(&flow) else {
            return Err(GatewayError::internal("qr flow lost its uuid"));
        };
        let _guard = self.lingxi_flow_locks.lock(&flow.id).await;
        flow = self.lingxi_flow(flow_id, "lingxi-qr").await?;
        if flow.status != "pending" {
            return Ok(view(&flow));
        }
        match login::poll_qr(&self.http, &self.lingxi_auth_base, &uuid).await {
            Ok(None) => Ok(view(&flow)),
            Ok(Some(outcome)) => self.store_lingxi_outcome(flow, outcome).await,
            Err(error) => {
                if is_terminal(&error) {
                    let _ = self
                        .storage
                        .admin()
                        .finish_flow(&flow.id, "failed", None, Some(&error.message))
                        .await;
                    let flow = self.lingxi_flow(flow_id, "lingxi-qr").await?;
                    return Ok(view(&flow));
                }
                Err(error)
            }
        }
    }

    /// Send an SMS code; returns the created flow id (kind `lingxi-sms`).
    pub async fn start_lingxi_sms_flow(
        &self,
        phone: String,
        name: Option<String>,
    ) -> Result<FlowView, GatewayError> {
        let phone = phone.trim().to_string();
        if phone.is_empty() || phone.len() > 20 || phone.contains(char::is_whitespace) {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "enter a valid phone number",
            ));
        }
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        self.ensure_no_active_flow(now).await?;
        login::send_sms_code(&self.http, &self.lingxi_auth_base, &phone).await?;
        let flow_id = uuid::Uuid::new_v4().to_string();
        let expires_at = now
            + chrono::Duration::from_std(self.settings.flow_ttl)
                .unwrap_or_else(|_| chrono::Duration::minutes(10));
        let requested_name = name
            .map(|value| value.trim().chars().take(64).collect::<String>())
            .filter(|value| !value.is_empty());
        let flow = AuthFlowRow {
            id: flow_id,
            kind: "lingxi-sms".into(),
            region: Region::Cn.as_str().into(),
            status: "pending".into(),
            authorize_url: String::new(),
            redirect_uri: format!("phone:{phone}"),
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

    /// Complete an SMS flow with the received code.
    pub async fn complete_lingxi_sms_flow(
        &self,
        flow_id: &str,
        sms_code: &str,
    ) -> Result<FlowView, GatewayError> {
        let sms_code = sms_code.trim().to_string();
        if sms_code.is_empty() || sms_code.len() > 12 {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "enter the SMS code",
            ));
        }
        let now = Utc::now();
        self.storage.admin().expire_flows(now).await?;
        let mut flow = self.lingxi_flow(flow_id, "lingxi-sms").await?;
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
        let phone = flow
            .redirect_uri
            .strip_prefix("phone:")
            .unwrap_or("")
            .to_string();
        let _guard = self.lingxi_flow_locks.lock(&flow.id).await;
        flow = self.lingxi_flow(flow_id, "lingxi-sms").await?;
        if flow.status != "pending" {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is no longer pending",
            ));
        }
        match login::sms_login(&self.http, &self.lingxi_auth_base, &phone, &sms_code).await {
            Ok(outcome) => self.store_lingxi_outcome(flow, outcome).await,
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

    pub async fn cancel_lingxi_flow(&self, flow_id: &str) -> Result<FlowView, GatewayError> {
        self.storage.admin().expire_flows(Utc::now()).await?;
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        if !matches!(flow.kind.as_str(), "lingxi-qr" | "lingxi-sms") {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow is not a Lingxi flow",
            ));
        }
        let _ = self.storage.admin().cancel_flow(&flow.id).await?;
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        Ok(view(&flow))
    }

    /// Probe the catalogue, then persist the chain. Shared by QR and SMS.
    async fn store_lingxi_outcome(
        &self,
        flow: AuthFlowRow,
        outcome: login::LoginOutcome,
    ) -> Result<FlowView, GatewayError> {
        let credential = crate::providers::lingxi::LingxiCredential {
            access_token: outcome.access_token.clone(),
            refresh_token: outcome.refresh_token.clone(),
            access_expires_at: outcome.access_expires_at,
            refresh_expires_at: outcome.refresh_expires_at,
            account: outcome.account.clone(),
            gw_base: crate::providers::lingxi::region::GATEWAY_BASE.to_string(),
            region: Region::Cn,
        };
        // Probe before storing: a chain without the model channel is rejected.
        let key =
            crate::providers::ProviderKey::new(crate::config::ProviderKind::Lingxi, Region::Cn);
        let Some(provider) = self.registry.get(&key) else {
            return Err(GatewayError::new(
                ErrorKind::NoCapacity,
                "provider lingxi is not enabled in the configuration",
            ));
        };
        let candidate = crate::accounts::Credential::from_value(credential.to_json());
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
                        Some("Lingxi returned an empty catalogue"),
                    )
                    .await;
                return Err(GatewayError::new(
                    ErrorKind::NoCapacity,
                    "Lingxi returned an empty model catalogue for this chain",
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
        match upsert_lingxi_credential(&self.accounts, &credential, flow.requested_name.as_deref())
            .await
        {
            Ok((account, _)) => {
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

    async fn lingxi_flow(&self, flow_id: &str, kind: &str) -> Result<AuthFlowRow, GatewayError> {
        let flow = self.storage.admin().flow(flow_id).await?.ok_or_else(|| {
            GatewayError::new(ErrorKind::BadRequest, "authorization flow not found")
        })?;
        if flow.kind != kind {
            return Err(GatewayError::new(
                ErrorKind::BadRequest,
                "authorization flow has an unexpected kind",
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
