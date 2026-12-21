//! Account views and the CodeArts authorization -> account persistence path.

use serde_json::{json, Value};

use crate::account_service::{AccountService, AccountUpdate, CreateAccount};
use crate::accounts::Account;
use crate::config::{ProviderKind, Region};
use crate::error::GatewayError;
use crate::providers::codearts::login::LoginOutcome;
use crate::providers::qoder::credential::QoderCredential;

use super::AdminState;

/// Persist a successful browser authorization.
///
/// Identity is `codearts:<region>:<principal_id>`; re-authorizing the same
/// upstream user rotates that row's credential instead of creating a copy.
/// New accounts and their encrypted credential are written in one transaction.
pub async fn persist_codearts_login(
    state: &AdminState,
    region: Region,
    outcome: LoginOutcome,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let LoginOutcome {
        credential,
        principal_id,
        name,
        metadata,
        ..
    } = outcome;
    let external_id = format!("codearts:{}:{principal_id}", region.as_str());
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>());

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Codearts, region, &external_id)
        .await?
    {
        let status = state.accounts.credentials().status(&existing.id).await?;
        match status.and_then(|status| status.revision) {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &credential, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &credential)
                    .await?;
            }
        }
        let mut merged = existing.metadata.as_object().cloned().unwrap_or_default();
        if let Some(extra) = metadata.as_object() {
            for (key, value) in extra {
                merged.insert(key.clone(), value.clone());
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name.unwrap_or_else(|| existing.name.clone())),
                    metadata: Some(Value::Object(merged)),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Codearts,
        region,
        requested_name.unwrap_or(name),
        Some(credential.to_json().clone()),
    );
    request.provider = format!("codearts-{}", region.as_str());
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Persist a successful Qoder device authorization.
///
/// Identity is `qoder:<region>:<uid>`; re-authorizing the same upstream user
/// rotates that row's credential instead of creating a copy. The token JSON is
/// only written through `CredentialService` (SecretBox + revision CAS).
pub async fn persist_qoder_login(
    state: &AdminState,
    region: Region,
    credential: QoderCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let external_id = format!("qoder:{}:{}", region.as_str(), credential.uid);
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| credential.name_hint());
    let metadata = json!({
        "uid": credential.uid,
        "nickname": credential.nickname,
        "realm": region.as_str(),
        "domain": credential.domain,
        "user_type": credential.user_type,
        "organization_id": credential.organization_id,
        "organization_name": credential.organization_name,
        "auth_source": credential.auth_source,
    });

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Qoder, region, &external_id)
        .await?
    {
        let secret = credential_json(&credential);
        let status = state.accounts.credentials().status(&existing.id).await?;
        match status.and_then(|status| status.revision) {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Qoder,
        region,
        requested_name,
        Some(credential.to_json()),
    );
    request.provider = format!("qoder-{}", region.as_str());
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

fn credential_json(credential: &QoderCredential) -> crate::accounts::Credential {
    crate::accounts::Credential::from_value(credential.to_json())
}

/// Persist a successful WorkBuddy device authorization.
///
/// Identity is `workbuddy:<region>:<uid>`; re-authorizing the same upstream user
/// rotates that row's credential instead of creating a copy. Only normalized
/// fields are written (no device fingerprint, no desktop PII).
pub async fn persist_workbuddy_login(
    state: &AdminState,
    region: Region,
    credential: crate::providers::workbuddy::credential::WorkbuddyCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let external_id = format!("workbuddy:{}:{}", region.as_str(), credential.uid);
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| credential.name_hint());
    let metadata = json!({
        "uid": credential.uid,
        "enterprise_id": credential.enterprise_id,
        "realm": region.as_str(),
        "domain": credential.domain,
        "auth_source": "oauth",
    });
    let secret = crate::accounts::Credential::from_value(credential.to_json());

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Workbuddy, region, &external_id)
        .await?
    {
        let status = state.accounts.credentials().status(&existing.id).await?;
        match status.and_then(|status| status.revision) {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Workbuddy,
        region,
        requested_name,
        Some(credential.to_json()),
    );
    request.provider = format!("workbuddy-{}", region.as_str());
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Import a TRAE session: the operator pastes the short-lived `Cloud-IDE-JWT`
/// (the `Authorization` value from the running client) plus the device id.
/// The live chat gateway authenticates on this session token, not on the
/// refresh token that `ExchangeToken` returns, so this path stores it directly.
pub async fn persist_trae_session(
    state: &AdminState,
    region: Region,
    session_token: &str,
    uid: &str,
    machine_id: &str,
    device_id: &str,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let token = session_token.trim();
    let uid = uid.trim();
    if token.is_empty() || uid.is_empty() {
        return Err(GatewayError::bad_request(
            "TRAE session import needs both the session token and the user id",
        ));
    }
    let credential = crate::providers::trae::credential::TraeCredential {
        access_token: token.to_string(),
        refresh_token: String::new(),
        uid: uid.to_string(),
        domain: region_suffix(region).to_string(),
        api_host: String::new(),
        machine_id: machine_id.trim().to_string(),
        device_id: device_id.trim().to_string(),
        device_private_key: String::new(),
        device_public_key: String::new(),
        enterprise_id: String::new(),
        nickname: String::new(),
        expires_at: 0,
        region,
    };
    persist_trae_login(state, region, credential, requested_name).await
}

fn region_suffix(region: Region) -> &'static str {
    match region {
        Region::Cn => "trae.cn",
        Region::Intl => "trae.ai",
    }
}

pub async fn persist_trae_login(
    state: &AdminState,
    region: Region,
    credential: crate::providers::trae::credential::TraeCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let external_id = format!("trae:{}:{}", region.as_str(), credential.uid);
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| credential.name_hint());
    let metadata = json!({
        "uid": credential.uid,
        "enterprise_id": credential.enterprise_id,
        "nickname": credential.nickname,
        "realm": region.as_str(),
        "domain": credential.domain,
        "auth_source": "oauth",
    });
    let secret = crate::accounts::Credential::from_value(credential.to_json());

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Trae, region, &external_id)
        .await?
    {
        let status = state.accounts.credentials().status(&existing.id).await?;
        match status.and_then(|status| status.revision) {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Trae,
        region,
        requested_name,
        Some(credential.to_json()),
    );
    request.provider = format!("trae-{}", region.as_str());
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Non-secret account view used by every admin endpoint.
pub async fn view(state: &AdminState, account: &Account) -> Value {
    let credential = state
        .accounts
        .credentials()
        .status(&account.id)
        .await
        .ok()
        .flatten();
    let quota = state
        .storage
        .quota()
        .latest_for_account(&account.id)
        .await
        .ok()
        .flatten();
    let last_checkin = state
        .checkin
        .history(&account.id, 1)
        .await
        .ok()
        .and_then(|mut runs| runs.drain(..).next())
        .map(|run| {
            json!({
                "business_date": run.business_date,
                "status": run.status.as_str(),
                "summary": run.summary,
                "completed_at": run.completed_at,
                "error_category": run.error_category.map(|value| value.as_str()),
            })
        });

    json!({
        "id": account.id,
        "provider": account.provider,
        "kind": account.kind.as_str(),
        "region": account.region.as_str(),
        "name": account.name,
        "external_id": account.external_id,
        "enabled": account.enabled,
        "weight": account.weight,
        "max_concurrency": account.max_concurrency,
        "quota_group": account.quota_group,
        "auth_status": account.auth_status.as_str(),
        "auth_checked_at": account.auth_checked_at,
        "last_error": account.last_error,
        "credential": {
            "present": credential.as_ref().map(|value| value.present).unwrap_or(false),
            "revision": credential.as_ref().and_then(|value| value.revision),
            "updated_at": credential.as_ref().and_then(|value| value.updated_at),
            "encryption_version": credential.as_ref().and_then(|value| value.encryption_version.clone()),
        },
        "quota": quota,
        "last_checkin": last_checkin,
        "created_at": account.created_at,
        "updated_at": account.updated_at,
        "metadata": account.metadata,
    })
}

/// Persist an imported Loomy session.
///
/// Loomy has no OAuth: the operator copies the 14-day login session out of the
/// desktop client (or its `auth-session.json`) and imports it here. Nothing but
/// the session, the user id and an advisory expiry is stored — no phone number,
/// no password, no device identity.
///
/// Identity is `loomy:cn:<userid>` when the operator supplies one, so a renewed
/// session rotates that row's credential. Without a user id the identity falls
/// back to a short hash of the session, which means a *new* session imports as
/// a separate account.
pub async fn persist_loomy_session(
    state: &AdminState,
    session: String,
    userid: Option<String>,
    expires_at: i64,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let region = Region::Cn;
    let userid = userid
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let external_id = match &userid {
        Some(uid) => format!("loomy:cn:{uid}"),
        None => format!("loomy:cn:session-{}", session_fingerprint(&session)),
    };
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| match &userid {
            Some(uid) => format!("Loomy {uid}"),
            None => "Loomy session".to_string(),
        });
    let metadata = json!({
        "userid": userid.clone().unwrap_or_default(),
        "realm": region.as_str(),
        "auth_source": "session-import",
        "expires_at": expires_at,
    });
    let secret = crate::accounts::Credential::from_value(json!({
        "session": session,
        "userid": userid.clone().unwrap_or_default(),
        "expires_at": expires_at,
    }));

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Loomy, region, &external_id)
        .await?
    {
        let status = state.accounts.credentials().status(&existing.id).await?;
        match status.and_then(|status| status.revision) {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Loomy,
        region,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "loomy-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Persist a successful OfficeAce authorization.
///
/// Identity is `officeace:cn:<account_id>`; when the control plane does not
/// report one, a fingerprint of the app key keeps re-authorizations on the same
/// row instead of creating a duplicate.
pub async fn persist_officeace_login(
    state: &AdminState,
    credential: Value,
    account_id: &str,
    nickname: &str,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let region = Region::Cn;
    let account_id = account_id.trim();
    let app_key = credential
        .get("model_app_key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let external_id = if account_id.is_empty() {
        format!("officeace:cn:app-{}", session_fingerprint(app_key))
    } else {
        format!("officeace:cn:{account_id}")
    };
    let nickname = nickname.trim();
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            if nickname.is_empty() {
                "OfficeAce account".to_string()
            } else {
                format!("OfficeAce {nickname}")
            }
        });
    let metadata = json!({
        "account_id": account_id,
        "principal_id": credential.get("principal_id").cloned().unwrap_or(Value::Null),
        "user_name": credential.get("user_name").cloned().unwrap_or(Value::Null),
        "realm": region.as_str(),
        "auth_source": "oauth",
    });
    let secret = crate::accounts::Credential::from_value(credential);

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Officeace, region, &external_id)
        .await?
    {
        let status = state.accounts.credentials().status(&existing.id).await?;
        match status.and_then(|status| status.revision) {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Officeace,
        region,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "officeace-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Persist an imported Doubao login (cookies + the desktop's device identity).
///
/// Doubao has no OAuth and no refresh token: the operator copies the cookie
/// jar and the device values out of their own logged-in client. The device
/// identity is stored because the upstream treats an unknown device as a risk
/// signal (measured: `710022004 rate limited`), and this gateway never invents
/// one.
///
/// Identity is `doubao:cn:<hash of sessionid>`: a re-imported login with the
/// same session rotates that row instead of creating a duplicate.
pub async fn persist_doubao_session(
    state: &AdminState,
    cookies: String,
    device_id: String,
    web_id: String,
    fp: String,
    ms_token: Option<String>,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let session = crate::accounts::Credential::from_value(json!({
        "cookies": cookies.clone(),
        "device_id": device_id.clone(),
        "web_id": web_id.clone(),
        "fp": fp.clone(),
        "ms_token": ms_token.clone().unwrap_or_default(),
    }));
    let parsed = crate::providers::doubao::DoubaoCredential::from_credential(&session)?;
    if let Some(missing) = parsed.missing_identity() {
        return Err(GatewayError::bad_request(format!(
            "Doubao import requires `{missing}`; copy it from the desktop client's \
             request parameters instead of letting the gateway invent one"
        )));
    }
    let external_id = format!("doubao:cn:{}", session_fingerprint(parsed.sessionid()));
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            format!(
                "Doubao {}",
                parsed.device_id.chars().take(8).collect::<String>()
            )
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "cookie-import",
        "device_id": parsed.device_id,
    });
    let secret = session;

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Doubao, Region::Cn, &external_id)
        .await?
    {
        match state
            .accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Doubao,
        Region::Cn,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "doubao-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Stable, non-reversible fingerprint used only for an account identity.
fn session_fingerprint(session: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(session.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Persist an imported TeleAgent login (`<tenant>:<JWT>` + device identity).
///
/// TeleAgent has no OAuth and no refresh token: the operator decrypts the
/// desktop `token.json` and copies `device-meta.json`. Identity is the tenant
/// plus the JWT signature tail, so re-importing a fresh token for the same
/// login rotates the row instead of creating a duplicate.
pub async fn persist_teleagent_session(
    state: &AdminState,
    token: String,
    device_id: String,
    install_id: String,
    app_version: Option<String>,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let secret = crate::accounts::Credential::from_value(json!({
        "token": token,
        "device_id": device_id,
        "install_id": install_id,
        "app_version": app_version.unwrap_or_default(),
    }));
    let parsed = crate::providers::teleagent::TeleagentCredential::from_credential(&secret)?;
    let tenant = parsed
        .token
        .split_once(':')
        .map(|(tenant, _)| tenant.to_string())
        .unwrap_or_default();
    let external_id = format!("teleagent:cn:{}", parsed.fingerprint());
    let expires_at = parsed.token_expiry();
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let tail = parsed.fingerprint();
            let tail: String = tail
                .chars()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("TeleAgent {tail}")
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "token-import",
        "tenant": tenant,
        "device_id": parsed.device_id,
        "install_id": parsed.install_id,
        "expires_at": expires_at,
    });

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Teleagent, Region::Cn, &external_id)
        .await?
    {
        match state
            .accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Teleagent,
        Region::Cn,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "teleagent-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Persist an imported QwenWork OAuth pair (`auth-v2.dat` after DPAPI unlock).
///
/// Identity is the refresh token hash: it survives access-token rotation, so
/// re-importing a refreshed pair updates the same account. The provider also
/// refreshes in memory when an access token expires, but only an import makes
/// the new pair durable.
pub async fn persist_qwenwork_session(
    state: &AdminState,
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let secret = crate::accounts::Credential::from_value(json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "expires_at": expires_at,
    }));
    let parsed = crate::providers::qwenwork::QwenworkCredential::from_credential(&secret)?;
    let expires_at = if expires_at > 0 {
        expires_at
    } else {
        parsed.jwt_expiry().unwrap_or(0)
    };
    let external_id = format!("qwenwork:cn:{}", parsed.identity_fingerprint());
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let tail = parsed.identity_fingerprint();
            let tail: String = tail
                .chars()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("QwenWork {tail}")
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "oauth-import",
        "expires_at": expires_at,
    });

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Qwenwork, Region::Cn, &external_id)
        .await?
    {
        match state
            .accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Qwenwork,
        Region::Cn,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "qwenwork-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

pub async fn persist_joycode_session(
    state: &AdminState,
    pt_key: String,
    tenant: Option<String>,
    login_type: Option<String>,
    app_version: Option<String>,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let secret = crate::accounts::Credential::from_value(json!({
        "pt_key": pt_key,
        "tenant": tenant.unwrap_or_default(),
        "login_type": login_type.unwrap_or_default(),
        "app_version": app_version.unwrap_or_default(),
    }));
    let parsed = crate::providers::joycode::JoycodeCredential::from_credential(&secret)?;
    let external_id = format!("joycode:cn:{}", parsed.fingerprint());
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let tail = parsed
                .fingerprint()
                .split_once(':')
                .map(|(_, tail)| tail.to_string())
                .unwrap_or_default();
            format!("JoyCode {tail}")
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "pt-key-import",
        "tenant": parsed.tenant,
        "login_type": parsed.login_type,
    });

    if let Some(existing) = state
        .accounts
        .find_by_external(ProviderKind::Joycode, Region::Cn, &external_id)
        .await?
    {
        match state
            .accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                state
                    .accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                state
                    .accounts
                    .credentials()
                    .save(&existing.id, &secret)
                    .await?;
            }
        }
        let updated = state
            .accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        state
            .accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Joycode,
        Region::Cn,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "joycode-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = state.accounts.create(request).await?;
    state
        .accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Upsert the Lingxi account outside the admin surface, so the CLI can import
/// an access/refresh chain against the same database without a running server.
///
/// The chain is single-chain: re-importing the same seed (matched by the
/// access+refresh fingerprint) rotates that row's credential instead of creating
/// a copy, so a re-seed after a desktop re-login updates the stored pair.
pub async fn upsert_lingxi_credential(
    accounts: &AccountService,
    credential: &crate::providers::lingxi::LingxiCredential,
    requested_name: Option<&str>,
) -> Result<(Account, String), GatewayError> {
    let external_id = format!("lingxi:cn:{}", credential.fingerprint());
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let label = if credential.account.is_empty() {
                "lingxi".to_string()
            } else {
                credential.account.clone()
            };
            format!("Lingxi {label}")
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "seed-import",
    });

    if let Some(existing) = accounts
        .find_by_external(ProviderKind::Lingxi, Region::Cn, &external_id)
        .await?
    {
        let secret = crate::accounts::Credential::from_value(credential.to_json());
        match accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                accounts.credentials().save(&existing.id, &secret).await?;
            }
        }
        let updated = accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok((updated, "not probed".to_string()));
    }

    let mut request = CreateAccount::new(
        ProviderKind::Lingxi,
        Region::Cn,
        requested_name,
        Some(credential.to_json()),
    );
    request.provider = "lingxi-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = accounts.create(request).await?;
    accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok((account, "not probed".to_string()))
}

/// Upsert a DuMate account outside the admin surface. The bearer is single
/// (valid ~24 h measured 2026-12-17); re-importing the same token updates that row instead of
/// creating a copy. A different bearer (a re-minted token) creates a new row
/// keyed by its fingerprint.
pub async fn upsert_dumate_credential(
    accounts: &AccountService,
    credential: &crate::providers::dumate::DumateCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let external_id = format!("dumate:cn:{}", credential.account_id);
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let label = if credential.account_id.is_empty() {
                credential.fingerprint()
            } else {
                credential.account_id.clone()
            };
            format!("DuMate {label}")
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "bearer-import",
    });

    let secret = crate::accounts::Credential::from_value(credential.to_json());
    if let Some(existing) = accounts
        .find_by_external(ProviderKind::Dumate, Region::Cn, &external_id)
        .await?
    {
        match accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                accounts.credentials().save(&existing.id, &secret).await?;
            }
        }
        let updated = accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Dumate,
        Region::Cn,
        requested_name,
        Some(credential.to_json()),
    );
    request.provider = "dumate-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = accounts.create(request).await?;
    accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Upsert a Raccoon account outside the admin surface. Identity is
/// `raccoon:cn:<uid>` when the JWT carries one, so re-importing a rotated token
/// updates that row instead of creating a duplicate (a duplicate would be run as
/// two accounts — doubling usage and skirting the per-account throttle). Without
/// a uid the identity falls back to a short token fingerprint.
pub async fn upsert_raccoon_credential(
    accounts: &AccountService,
    credential: &crate::providers::raccoon::RaccoonCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let external_id = if credential.uid.trim().is_empty() {
        format!(
            "raccoon:cn:token-{}",
            session_fingerprint(&credential.access_token)
        )
    } else {
        format!("raccoon:cn:{}", credential.uid)
    };
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let label = if credential.uid.trim().is_empty() {
                session_fingerprint(&credential.access_token)
            } else {
                credential.uid.clone()
            };
            format!("Raccoon {label}")
        });
    let metadata = json!({
        "uid": credential.uid.clone(),
        "realm": "cn",
        "auth_source": "session-import",
        "expires_at": credential.expires_at,
        "refresh_expires_at": credential.refresh_expires_at,
        "session_capped": credential.session_capped,
        "renewable": credential.can_refresh(),
        "device_id": credential.device_id,
    });
    let secret = crate::accounts::Credential::from_value(credential.to_json());

    if let Some(existing) = accounts
        .find_by_external(ProviderKind::Raccoon, Region::Cn, &external_id)
        .await?
    {
        match accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                accounts.credentials().save(&existing.id, &secret).await?;
            }
        }
        let updated = accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Raccoon,
        Region::Cn,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "raccoon-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = accounts.create(request).await?;
    accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Upsert a TeleAgent account outside the admin surface (CLI import). Identity
/// is `teleagent:cn:<tenant>:<sig-tail>` so re-importing a rotated token updates
/// the row in place. Mirrors `upsert_raccoon_credential` for the CLI path.
pub async fn upsert_teleagent_credential(
    accounts: &AccountService,
    credential: &crate::providers::teleagent::TeleagentCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    use crate::config::{ProviderKind, Region};
    let external_id = format!("teleagent:cn:{}", credential.fingerprint());
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            let tail: String = credential
                .fingerprint()
                .chars()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("TeleAgent {tail}")
        });
    let tenant = credential
        .token
        .split_once(':')
        .map(|(tenant, _)| tenant.to_string())
        .unwrap_or_default();
    let metadata = json!({
        "realm": "cn",
        "auth_source": "token-import",
        "tenant": tenant,
        "device_id": credential.device_id,
        "install_id": credential.install_id,
        "expires_at": credential.token_expiry(),
    });
    let secret = crate::accounts::Credential::from_value(credential.to_json());

    if let Some(existing) = accounts
        .find_by_external(ProviderKind::Teleagent, Region::Cn, &external_id)
        .await?
    {
        match accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                accounts.credentials().save(&existing.id, &secret).await?;
            }
        }
        let updated = accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Teleagent,
        Region::Cn,
        requested_name,
        Some(secret.to_json().clone()),
    );
    request.provider = "teleagent-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = accounts.create(request).await?;
    accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}

/// Upsert a Comate account outside the admin surface. The license is the
/// identity: re-importing the same license updates that row instead of
/// creating a duplicate.
pub async fn upsert_comate_credential(
    accounts: &AccountService,
    credential: &crate::providers::comate::ComateCredential,
    requested_name: Option<&str>,
) -> Result<Account, GatewayError> {
    let external_id = format!("comate:cn:{}", credential.fingerprint());
    let requested_name = requested_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect::<String>())
        .unwrap_or_else(|| {
            if credential.username.is_empty() {
                format!("Comate {}", credential.fingerprint())
            } else {
                format!("Comate {}", credential.username)
            }
        });
    let metadata = json!({
        "realm": "cn",
        "auth_source": "license-import",
    });

    let secret = crate::accounts::Credential::from_value(credential.to_json());
    if let Some(existing) = accounts
        .find_by_external(ProviderKind::Comate, Region::Cn, &external_id)
        .await?
    {
        match accounts
            .credentials()
            .status(&existing.id)
            .await?
            .and_then(|status| status.revision)
        {
            Some(revision) => {
                accounts
                    .credentials()
                    .update(&existing.id, &secret, revision)
                    .await?;
            }
            None => {
                accounts.credentials().save(&existing.id, &secret).await?;
            }
        }
        let updated = accounts
            .update(
                &existing.id,
                AccountUpdate {
                    name: Some(requested_name),
                    metadata: Some(metadata),
                    ..AccountUpdate::default()
                },
            )
            .await?;
        accounts
            .record_auth_status(&existing.id, crate::accounts::AuthStatus::Valid, None)
            .await?;
        return Ok(updated);
    }

    let mut request = CreateAccount::new(
        ProviderKind::Comate,
        Region::Cn,
        requested_name,
        Some(credential.to_json()),
    );
    request.provider = "comate-cn".to_string();
    request.external_id = Some(external_id);
    request.metadata = metadata;
    let account = accounts.create(request).await?;
    accounts
        .record_auth_status(&account.id, crate::accounts::AuthStatus::Valid, None)
        .await?;
    Ok(account)
}
