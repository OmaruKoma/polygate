//! TRAE authorization and token exchange.
//!
//! Evidence: the 3.4.38 CN desktop client (reverse engineered 2026-12-21 from
//! its `product.json`, `main.js` and a signed-in session log):
//! * authorize URL: `client_id=ono9krqynydwx5`, `auth_from=trae`,
//!   `plugin_version=<tronBuildVersion>`, `auth_type=local`, PKCE
//!   (`code_verifier` = 48 random bytes base64url, challenge = S256), plus
//!   `doubao_passport=1`, `loginScope=toc`, `channel_name=common` and the
//!   `x_*` device query;
//! * callback: the page calls `GetPCAuthCode` and redirects to
//!   `http://127.0.0.1:<port>/authorize` carrying `authCodeInfo` (JSON with
//!   `AuthCode`) and `loginTraceID`. Older callbacks carried `refreshToken`.
//! * exchange: `POST {oauth_base}/trae/api/v3/oauth/ExchangeToken` with
//!   `{ClientID, AuthCode, CodeVerifier, DeviceInfo, IDEVersion}` where
//!   `DeviceInfo` carries the device identity and the P-256 `DevicePublicKey`.
//!   Refresh uses the same body with `RefreshToken` and a `DeviceProof`
//!   (ES256 over `POST\n<path>\n<ClientID>\n<RefreshToken>\n<ts>\n<nonce>`)
//!   signed by the key whose public half was bound at login.
//!
//! Device identity: when the operator supplies machine/device ids they are used
//! verbatim and persisted with the credential; when they are omitted the flow
//! generates a fresh hex32 pair per login (the TRAE-only exception in
//! AGENTS.md §2). The device keypair is generated per login and stored with
//! the credential, exactly like the desktop client stores it per device: the
//! refresh token is bound to it upstream, so it cannot be regenerated later.
//!
//! International login is not implemented: there is no verified International
//! authorization host. A credential imported with an International `apiHost`
//! can still be refreshed through it (with the legacy unsigned path when no
//! device key is stored).

use std::time::Duration;

use chrono::Utc;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use reqwest::header::{HeaderValue, ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};

use crate::config::Region;
use crate::error::GatewayError;

use super::credential::TraeCredential;
use super::error::{classify_http_status, classify_transport};
use super::region::{self, OAUTH_EXCHANGE_PATH, OAUTH_EXCHANGE_PATH_V3, OAUTH_USER_INFO_PATH};

pub const LOGIN_HOST: &str = "https://www.trae.cn";
pub const LOGIN_PATH: &str = "/authorization";
/// Public OAuth client id used by TRAE's 3.4.x desktop client. It is not a
/// secret and is required by `ExchangeToken`; it is not a device identifier.
pub const CLIENT_ID: &str = "ono9krqynydwx5";
/// Client id of the pre-3.4 client; kept only so refresh tokens issued by the
/// legacy flow can still be exchanged (`/cloudide/.../ExchangeToken`).
pub const LEGACY_CLIENT_ID: &str = "en1oxy7wnw8j9n";
pub const LOGIN_VERSION: &str = "1";
/// `tronBuildVersion` of the 3.4.38 CN client (2026-12-21).
pub const PLUGIN_VERSION: &str = "2.3.119685";
pub const IDE_VERSION: &str = "3.4.38";
/// Query uses the desktop client's platform labels; the inference headers in
/// `http.rs` keep their own values.
const X_DEVICE_TYPE: &str = "windows";
const X_OS_VERSION: &str = "Windows 11 Pro";
const X_DEVICE_BRAND: &str = "PC";
const X_APP_TYPE: &str = "stable";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 256 * 1024;
const CLIENT_UA: &str = concat!("polygate/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraeAuthStart {
    pub auth_url: String,
    /// The value the callback echoes back (`loginTraceID`). A fresh UUID per
    /// login, exactly like the 3.4.x client (`randomUUID()`), used to bind a
    /// pasted callback to this attempt.
    pub login_trace_id: String,
    /// The machine/device pair actually used. Either the caller-supplied values
    /// or a freshly generated hex32 pair; must be persisted with the credential.
    pub machine_id: String,
    pub device_id: String,
    /// PKCE verifier. Sent with the code to `ExchangeToken`; never leaves the
    /// server except in that request body and the encrypted flow secrets.
    pub code_verifier: String,
    /// P-256 device keypair (PKCS#8 PEM private key + SPKI PEM public key).
    /// The public half is bound to the refresh token at exchange time and the
    /// private half signs every later refresh (`DeviceProof`).
    pub device_private_key: String,
    pub device_public_key: String,
}

/// Per-login secrets the callback exchange needs besides the callback URL:
/// the device identity sent in `DeviceInfo`, the PKCE verifier, and the
/// device keypair whose private half signs later refreshes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraeDeviceMaterial {
    pub machine_id: String,
    pub device_id: String,
    pub code_verifier: String,
    pub device_private_key: String,
    pub device_public_key: String,
}

impl TraeDeviceMaterial {
    pub fn new(
        machine_id: impl Into<String>,
        device_id: impl Into<String>,
        code_verifier: impl Into<String>,
        device_private_key: impl Into<String>,
        device_public_key: impl Into<String>,
    ) -> Self {
        Self {
            machine_id: machine_id.into(),
            device_id: device_id.into(),
            code_verifier: code_verifier.into(),
            device_private_key: device_private_key.into(),
            device_public_key: device_public_key.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraeCallbackInfo {
    /// New callbacks carry `authCodeInfo` ({AuthCode, ...}).
    pub auth_code: String,
    /// Legacy callbacks carry a `refreshToken` directly.
    pub refresh_token: String,
    pub uid: String,
    pub nickname: String,
    pub enterprise_id: String,
    pub expires_at: i64,
    pub login_trace_id: String,
    pub host: String,
}

impl TraeCallbackInfo {
    pub fn is_code_callback(&self) -> bool {
        !self.auth_code.is_empty()
    }
}

#[derive(Clone)]
pub struct TraeAuthClient {
    client: reqwest::Client,
    base_override: Option<String>,
}

impl std::fmt::Debug for TraeAuthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraeAuthClient")
            .field("base_override", &self.base_override)
            .finish_non_exhaustive()
    }
}

impl TraeAuthClient {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base_override: None,
        }
    }

    /// Tests only: point ExchangeToken / GetUserInfo at one mock server.
    pub fn with_base(client: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            client,
            base_override: Some(base.into().trim_end_matches('/').to_string()),
        }
    }

    /// Build the official login URL. No network call is made.
    pub fn start(
        &self,
        region: Region,
        machine_id: &str,
        device_id: &str,
        callback_url: &str,
    ) -> Result<TraeAuthStart, GatewayError> {
        if region != Region::Cn {
            return Err(GatewayError::unsupported(
                "TRAE International login has no verified authorization host",
            ));
        }
        if !machine_id.trim().is_empty() && !is_opaque(machine_id) {
            return Err(GatewayError::bad_request(
                "TRAE machineId must be an opaque id (letters/digits/dash/underscore)",
            ));
        }
        if !device_id.trim().is_empty() && !is_opaque(device_id) {
            return Err(GatewayError::bad_request(
                "TRAE deviceId must be an opaque id (letters/digits/dash/underscore)",
            ));
        }
        let callback_url = callback_url.trim();
        let parsed = url::Url::parse(callback_url).map_err(|_| {
            GatewayError::bad_request("TRAE login callback URL is not a valid absolute URL")
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(GatewayError::bad_request(
                "TRAE login callback URL must be http(s)",
            ));
        }
        let callback_host = callback_host(callback_url).ok_or_else(|| {
            GatewayError::bad_request(
                "TRAE login callback URL must use a loopback host (127.0.0.1:<port>/authorize)",
            )
        })?;
        // A blank id means "let the gateway pick one". The reference generates a
        // fresh hex32 per login; the pair only rides inference headers, so this
        // keeps the login unattended without the operator typing anything.
        let (machine_id, device_id) = if machine_id.trim().is_empty() || device_id.trim().is_empty()
        {
            let (generated_machine, generated_device) = new_machine_identity();
            let machine = if machine_id.trim().is_empty() {
                generated_machine
            } else {
                machine_id.trim().to_string()
            };
            let device = if device_id.trim().is_empty() {
                generated_device
            } else {
                device_id.trim().to_string()
            };
            (machine, device)
        } else {
            (machine_id.trim().to_string(), device_id.trim().to_string())
        };
        let code_verifier = new_code_verifier();
        let code_challenge = code_challenge(&code_verifier);
        // The 3.4.x client uses a random UUID per login, not a derived trace.
        let trace_id = uuid::Uuid::new_v4().to_string();
        let (device_private_key, device_public_key) = new_device_key_pair()?;
        let public_key = device_public_key.clone();
        let mut url = build_login_url(
            &callback_host,
            &machine_id,
            &device_id,
            &trace_id,
            &code_challenge,
        );
        let machine = encode(&machine_id);
        let device = encode(&device_id);
        url.push_str(&format!(
            "&x_device_id={device}&x_machine_id={machine}\
             &x_device_brand={}&x_device_type={X_DEVICE_TYPE}\
             &x_os_version={}&x_env=&x_app_version={IDE_VERSION}\
             &x_app_type={X_APP_TYPE}&code_challenge={code_challenge}\
             &code_challenge_method=S256&doubao_passport=1&loginScope=toc\
             &channel_name=common",
            encode(X_DEVICE_BRAND),
            encode(X_OS_VERSION),
        ));
        Ok(TraeAuthStart {
            auth_url: url,
            login_trace_id: trace_id,
            machine_id,
            device_id,
            code_verifier,
            device_private_key,
            device_public_key: public_key,
        })
    }

    /// Complete the flow from the copied callback URL: parse → ExchangeToken
    /// (PKCE auth code, or legacy refresh token) → GetUserInfo when the callback
    /// carried no uid.
    pub async fn complete(
        &self,
        region: Region,
        raw_url: &str,
        material: &TraeDeviceMaterial,
    ) -> Result<TraeCredential, GatewayError> {
        let info = parse_callback_url(raw_url)?;
        let base = self.oauth_base(region, "")?;
        let domain = region::realm(region).default_domain.to_string();
        let skeleton = TraeCredential {
            access_token: String::new(),
            refresh_token: info.refresh_token.clone(),
            uid: info.uid.clone(),
            domain,
            api_host: String::new(),
            machine_id: material.machine_id.trim().to_string(),
            device_id: material.device_id.trim().to_string(),
            enterprise_id: info.enterprise_id.clone(),
            nickname: info.nickname.clone(),
            expires_at: 0,
            region,
            device_private_key: material.device_private_key.trim().to_string(),
            device_public_key: material.device_public_key.trim().to_string(),
        };
        let exchanged = if info.is_code_callback() {
            exchange_auth_code(
                &self.client,
                &base,
                &info.auth_code,
                &material.code_verifier,
                &device_info(&skeleton),
            )
            .await?
        } else {
            refresh_exchange(&self.client, &base, &skeleton).await?
        };
        let mut credential = skeleton.merge_refreshed(&exchanged, Utc::now().timestamp())?;
        if credential.uid.is_empty() {
            let (uid, nickname) =
                get_user_info(&self.client, &base, &credential.access_token).await?;
            credential.uid = uid;
            if credential.nickname.is_empty() {
                credential.nickname = nickname;
            }
        }
        if credential.uid.is_empty() {
            return Err(GatewayError::auth_invalid(
                "TRAE returned no user id for this credential",
            ));
        }
        Ok(credential)
    }

    fn oauth_base(&self, region: Region, api_host: &str) -> Result<String, GatewayError> {
        if let Some(base) = self.base_override.as_deref() {
            return Ok(base.to_string());
        }
        resolve_oauth_base(region, api_host)
    }
}

/// Use the credential's validated `apiHost` when present, otherwise the realm's
/// documented OAuth host. An International credential with neither has no
/// verified endpoint and is refused instead of guessing CN's.
pub fn resolve_oauth_base(region: Region, api_host: &str) -> Result<String, GatewayError> {
    let host = api_host.trim().trim_end_matches('/');
    if !host.is_empty() {
        return Ok(host.to_string());
    }
    let base = region::realm(region).oauth_base;
    if base.is_empty() {
        return Err(GatewayError::unsupported(
            "TRAE International token exchange host is not verified; \
             import the credential's apiHost or refresh it manually",
        ));
    }
    Ok(base.to_string())
}

/// `(machine_id + device_id)[-16:]` from the legacy (pre-3.4) client. Kept for
/// the old callback format, whose `loginTraceID` was derived this way.
pub fn login_trace_id(machine_id: &str, device_id: &str) -> String {
    let combined = format!("{}{}", machine_id.trim(), device_id.trim());
    let take = combined.len().saturating_sub(16);
    combined[take..].to_string()
}

/// Fresh hex32 machine/device pair. Stored with the credential so refresh and
/// inference stay consistent.
pub fn new_machine_identity() -> (String, String) {
    use rand::RngCore;
    let mut machine = [0u8; 16];
    let mut device = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut machine);
    rand::thread_rng().fill_bytes(&mut device);
    (hex::encode(machine), hex::encode(device))
}

/// PKCE verifier: 48 random bytes base64url (the client's `randomBytes(48)`).
pub fn new_code_verifier() -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 48];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// S256 code challenge.
pub fn code_challenge(verifier: &str) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use sha2::Digest;
    let digest = sha2::Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// A fresh P-256 device keypair as PKCS#8 PEM private key + SPKI PEM public
/// key. The public half rides `DeviceInfo`, the private half signs refreshes.
pub fn new_device_key_pair() -> Result<(String, String), GatewayError> {
    let signing_key = SigningKey::random(&mut rand::thread_rng());
    let private_pem = signing_key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|_| GatewayError::internal("cannot encode TRAE device key"))?
        .to_string();
    let public_pem = signing_key
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|_| GatewayError::internal("cannot encode TRAE device public key"))?;
    Ok((private_pem, public_pem))
}

/// ES256 `DeviceProof` over the exact client signing input:
/// `POST\n<path>\n<ClientID>\n<RefreshToken>\n<timestamp>\n<nonce>`, where the
/// nonce is 16 random bytes as hex. Returns `{Signature, Timestamp, Nonce}`.
pub fn device_proof(
    private_key_pem: &str,
    client_id: &str,
    refresh_token: &str,
) -> Result<Value, GatewayError> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use rand::RngCore;
    let key = SigningKey::from_pkcs8_pem(private_key_pem.trim()).map_err(|_| {
        GatewayError::new(
            crate::error::ErrorKind::AuthInvalid,
            "stored TRAE device key cannot be parsed; re-authorize the account",
        )
    })?;
    let timestamp = Utc::now().timestamp();
    let mut nonce_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = hex::encode(nonce_bytes);
    let signing_input = format!(
        "POST\n{}\n{}\n{}\n{}\n{}",
        OAUTH_EXCHANGE_PATH_V3, client_id, refresh_token, timestamp, nonce
    );
    let signature: Signature = key.sign(signing_input.as_bytes());
    // Node's `crypto.sign` (what the desktop client calls) emits an ASN.1 DER
    // signature, not the fixed-size raw form.
    let encoded = STANDARD.encode(signature.to_der().as_bytes());
    Ok(json!({
        "Signature": encoded,
        "Timestamp": timestamp,
        "Nonce": nonce,
    }))
}

/// Build the official authorization URL prefix (everything up to and including
/// `device_id=`). The `x_*` device block and PKCE parameters are appended by
/// [`TraeAuthClient::start`], matching the 3.4.x client's query order.
pub fn build_login_url(
    callback_url: &str,
    machine_id: &str,
    device_id: &str,
    trace_id: &str,
    code_challenge: &str,
) -> String {
    let callback = encode(callback_url);
    format!(
        "{LOGIN_HOST}{LOGIN_PATH}?login_version={LOGIN_VERSION}\
         &auth_from=trae\
         &login_channel=native_ide\
         &plugin_version={PLUGIN_VERSION}\
         &auth_type=local\
         &client_id={CLIENT_ID}\
         &redirect=0\
         &login_trace_id={trace_id}\
         &auth_callback_url={callback}\
         &machine_id={}\
         &device_id={}\
         &x_device_id={}\
         &x_machine_id={}\
         &code_challenge={code_challenge}&code_challenge_method=S256",
        encode(machine_id.trim()),
        encode(device_id.trim()),
        encode(device_id.trim()),
        encode(machine_id.trim()),
    )
}

/// The callback must be a loopback `/authorize` URL, exactly what TRAE's own
/// client binds (`http://127.0.0.1:<port>/authorize`). Returns the normalized
/// URL (trailing slash removed) that is sent as `auth_callback_url`.
pub fn callback_host(callback_url: &str) -> Option<String> {
    let parsed = url::Url::parse(callback_url).ok()?;
    if parsed.scheme() != "http" || parsed.host_str() != Some("127.0.0.1") {
        return None;
    }
    if parsed.path() != "/authorize" {
        return None;
    }
    let port = parsed.port()?;
    Some(format!("http://127.0.0.1:{port}/authorize"))
}

fn device_info(credential: &TraeCredential) -> Value {
    json!({
        "DeviceID": credential.device_id.trim(),
        "MachineID": credential.machine_id.trim(),
        "PlatformCode": "IDE_PC",
        "DeviceType": "PC",
        "DeviceName": "PolyGate",
        "DeviceModel": "",
        "ClientVersion": IDE_VERSION,
        "DevicePublicKey": credential.device_public_key.trim(),
        "DeviceBrand": "",
        "DeviceCPU": "",
        "OSInfo": X_DEVICE_TYPE,
        "OSVersion": X_OS_VERSION,
    })
}

/// First exchange: `AuthCode` + PKCE `CodeVerifier` + `DeviceInfo`.
pub async fn exchange_auth_code(
    client: &reqwest::Client,
    base: &str,
    auth_code: &str,
    code_verifier: &str,
    device_info: &Value,
) -> Result<Value, GatewayError> {
    if auth_code.trim().is_empty() {
        return Err(GatewayError::auth_invalid("TRAE auth code is empty"));
    }
    let url = format!("{}{}", base.trim_end_matches('/'), OAUTH_EXCHANGE_PATH_V3);
    let body = json!({
        "ClientID": CLIENT_ID,
        "AuthCode": auth_code,
        "CodeVerifier": code_verifier,
        "DeviceInfo": device_info,
        "IDEVersion": IDE_VERSION,
    });
    let payload = post_oauth(client, &url, &body, None).await?;
    result_object(&payload)
}

/// Exchange a refresh token for a new access token.
///
/// A credential carrying the 3.4.x device keypair refreshes on the v3 path
/// (`/trae/api/v3/oauth/ExchangeToken`) with `DeviceInfo` + ES256 `DeviceProof`.
/// Without a key (legacy imported credentials) it falls back to the unsigned
/// `/cloudide/.../ExchangeToken` body so those accounts keep working.
pub async fn refresh_exchange(
    client: &reqwest::Client,
    base: &str,
    credential: &TraeCredential,
) -> Result<Value, GatewayError> {
    let refresh_token = credential.refresh_token.as_str();
    if refresh_token.trim().is_empty() {
        return Err(GatewayError::auth_invalid("TRAE refresh token is empty"));
    }
    let base = base.trim_end_matches('/');
    if credential.has_device_key() {
        let proof = device_proof(&credential.device_private_key, CLIENT_ID, refresh_token)?;
        let url = format!("{}{}", base, OAUTH_EXCHANGE_PATH_V3);
        let body = json!({
            "ClientID": CLIENT_ID,
            "ClientSecret": "",
            "RefreshToken": refresh_token,
            "DeviceInfo": device_info(credential),
            "DeviceProof": proof,
            "IDEVersion": IDE_VERSION,
        });
        let payload = post_oauth(client, &url, &body, None).await?;
        return result_object(&payload);
    }
    // Legacy refresh tokens were minted against the old host; keep them on it.
    let legacy_base = if base == region::CN.oauth_base {
        region::LEGACY_OAUTH_BASE
    } else {
        base
    };
    let url = format!("{}{}", legacy_base, OAUTH_EXCHANGE_PATH);
    let body = json!({
        "ClientID": LEGACY_CLIENT_ID,
        "RefreshToken": refresh_token,
        "ClientSecret": "-",
        "UserID": "",
    });
    let payload = post_oauth(client, &url, &body, None).await?;
    result_object(&payload)
}

fn result_object(payload: &Value) -> Result<Value, GatewayError> {
    let result = payload
        .get("Result")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            GatewayError::upstream_server("TRAE token exchange returned no Result object")
        })?;
    if result.get("Token").and_then(Value::as_str).is_none() {
        return Err(GatewayError::auth_invalid(
            "TRAE token exchange returned no access token",
        ));
    }
    Ok(Value::Object(result.clone()))
}

pub async fn get_user_info(
    client: &reqwest::Client,
    base: &str,
    access_token: &str,
) -> Result<(String, String), GatewayError> {
    let url = format!("{}{}", base.trim_end_matches('/'), OAUTH_USER_INFO_PATH);
    let payload = post_oauth(
        client,
        &url,
        &json!({"ReqSource": "IDE", "IDEVersion": IDE_VERSION, "GetUIDFusionInfo": true}),
        Some(access_token),
    )
    .await?;
    let result = payload
        .get("Result")
        .and_then(Value::as_object)
        .ok_or_else(|| GatewayError::upstream_server("TRAE user info returned no Result object"))?;
    Ok((
        result
            .get("UserID")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        result
            .get("ScreenName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
    ))
}

async fn post_oauth(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
    access_token: Option<&str>,
) -> Result<Value, GatewayError> {
    let mut request = client
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, CLIENT_UA)
        .json(body)
        .timeout(REQUEST_TIMEOUT);
    if let Some(token) = access_token.filter(|token| !token.is_empty()) {
        let value = HeaderValue::from_str(token)
            .map_err(|_| GatewayError::auth_invalid("TRAE token cannot be sent in a header"))?;
        request = request.header("X-Cloudide-Token", value);
    }
    let response = request
        .send()
        .await
        .map_err(|error| classify_transport(&error))?;
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| classify_transport(&error))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(GatewayError::upstream_server(
            "TRAE OAuth response exceeded the size limit",
        ));
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    if !(200..300).contains(&status) {
        // 401/403 from a token exchange means the refresh token is dead; that is
        // terminal, not an upstream outage.
        let error = if status == 401 || status == 403 {
            GatewayError::auth_invalid(
                "TRAE rejected the refresh token; authorize the account again",
            )
            .with_upstream_status(status)
        } else {
            classify_http_status(status, &body)
        };
        return Err(error);
    }
    serde_json::from_str::<Value>(&body).map_err(|_| {
        GatewayError::upstream_server("TRAE OAuth returned unparsable JSON")
            .with_upstream_status(status)
    })
}

/// Parse the URL TRAE redirects to. Only the query string is read; the call is
/// never followed. Accepts both the 3.4.x `authCodeInfo` callback and the
/// legacy `refreshToken` callback.
pub fn parse_callback_url(raw_url: &str) -> Result<TraeCallbackInfo, GatewayError> {
    let raw_url = raw_url.trim();
    if raw_url.is_empty() {
        return Err(GatewayError::bad_request("TRAE callback URL is empty"));
    }
    let url = url::Url::parse(raw_url)
        .map_err(|_| GatewayError::bad_request("TRAE callback URL is not a valid URL"))?;
    let mut refresh_token = String::new();
    let mut auth_code = String::new();
    let mut user_info = Value::Null;
    let mut user_jwt = Value::Null;
    let mut trace = String::new();
    let mut host = String::new();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "refreshToken" if refresh_token.is_empty() => refresh_token = value.into_owned(),
            "authCodeInfo" => {
                let parsed = json_param(&value);
                if let Some(code) = parsed.get("AuthCode").and_then(Value::as_str) {
                    auth_code = code.trim().to_string();
                }
            }
            "userInfo" => user_info = json_param(&value),
            "userJwt" => user_jwt = json_param(&value),
            "loginTraceID" | "login_trace_id" => trace = value.into_owned(),
            "host" => host = value.into_owned(),
            _ => {}
        }
    }
    if refresh_token.trim().is_empty() {
        refresh_token = string_at(&user_jwt, "RefreshToken");
        if refresh_token.is_empty() {
            refresh_token = string_at(&user_jwt, "Token");
        }
    }
    if auth_code.trim().is_empty() && refresh_token.trim().is_empty() {
        return Err(GatewayError::bad_request(
            "TRAE callback carries no authCodeInfo AuthCode or refreshToken",
        ));
    }
    Ok(TraeCallbackInfo {
        auth_code,
        refresh_token: refresh_token.trim().to_string(),
        uid: first_of(&user_info, &["uid", "UID", "userId", "UserID"]),
        nickname: first_of(&user_info, &["nickname", "ScreenName"]),
        enterprise_id: first_of(&user_info, &["enterpriseId", "EnterpriseID"]),
        expires_at: int_at(&user_info, "expiresAt")
            .map(normalize_epoch)
            .unwrap_or(0),
        login_trace_id: trace,
        host,
    })
}

fn json_param(raw: &str) -> Value {
    let mut text = raw.to_string();
    for _ in 0..3 {
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::String(inner)) => text = inner,
            Ok(value) => return value,
            Err(_) => {
                let decoded = percent_decode(&text);
                if decoded == text {
                    break;
                }
                text = decoded;
            }
        }
    }
    Value::Null
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn normalize_epoch(value: i64) -> i64 {
    if value > 100_000_000_000 {
        value / 1000
    } else {
        value
    }
}

fn string_at(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn first_of(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| string_at(value, key))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn int_at(value: &Value, key: &str) -> Option<i64> {
    match value.get(key)? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// A device/machine id as the client emits it: opaque, no spaces or query
/// metacharacters. Blank is handled by the caller (it means "not provided").
fn is_opaque(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::test_support::{spawn_server, Reply};
    use p256::pkcs8::DecodePublicKey;

    const MACHINE: &str = "0123456789abcdef0123456789abcdef";
    const DEVICE: &str = "fedcba9876543210fedcba9876543210";
    const CALLBACK: &str = "http://127.0.0.1:19005/authorize";

    fn callback_url() -> String {
        let info = json!({"uid": "uid-1", "nickname": "nick", "enterpriseId": "ent-1"});
        format!(
            "http://127.0.0.1:8787/oauth/callback?refreshToken=refresh-1&userInfo={}",
            encode(&info.to_string())
        )
    }

    fn code_callback_url(trace: &str) -> String {
        let code = json!({"AuthCode": "auth-code-1", "ExpireDuration": 600000});
        format!(
            "http://127.0.0.1:19005/authorize?authCodeInfo={}&loginTraceID={trace}&host=https%3A%2F%2Fapi.trae.cn&userRegion=cn",
            encode(&code.to_string())
        )
    }

    #[test]
    fn login_url_matches_the_34x_client_shape() {
        let verifier = new_code_verifier();
        let challenge = code_challenge(&verifier);
        let url = build_login_url(CALLBACK, MACHINE, DEVICE, "trace-1", &challenge);
        assert!(url.starts_with("https://www.trae.cn/authorization?"));
        assert!(url.contains("client_id=ono9krqynydwx5"));
        assert!(url.contains("auth_from=trae"));
        assert!(url.contains("plugin_version=2.3.119685"));
        assert!(url.contains("auth_type=local"));
        assert!(url.contains("redirect=0"));
        assert!(url.contains("login_trace_id=trace-1"));
        assert!(url.contains("auth_callback_url=http%3A%2F%2F127.0.0.1%3A19005%2Fauthorize"));
        assert!(url.contains(&format!("machine_id={MACHINE}")));
        assert!(url.contains(&format!("device_id={DEVICE}")));
        assert!(url.contains(&format!("x_machine_id={MACHINE}")));
        assert!(url.contains(&format!("x_device_id={DEVICE}")));
        assert!(url.contains("code_challenge="));
        assert!(url.contains("code_challenge_method=S256"));
        let _ = verifier;
    }

    #[test]
    fn start_builds_pkce_device_key_and_full_query() {
        let client = TraeAuthClient::new(reqwest::Client::new());
        let start = client
            .start(Region::Cn, MACHINE, DEVICE, CALLBACK)
            .expect("start");
        assert_eq!(start.machine_id, MACHINE);
        assert_eq!(start.device_id, DEVICE);
        assert_eq!(start.login_trace_id.len(), 36, "a UUID per login");
        assert_eq!(start.code_verifier.len(), 64, "48 bytes base64url");
        assert_eq!(
            code_challenge(&start.code_verifier),
            challenge_of(&start.auth_url)
        );
        assert!(start.auth_url.contains("doubao_passport=1"));
        assert!(start.auth_url.contains("loginScope=toc"));
        assert!(start.auth_url.contains("channel_name=common"));
        assert!(start.auth_url.contains("x_app_version=3.4.38"));
        assert!(start.auth_url.contains("x_device_type=windows"));
        assert!(start.auth_url.contains("x_os_version=Windows+11+Pro"));
        assert!(start.device_private_key.contains("PRIVATE KEY"));
        assert!(start.device_public_key.contains("PUBLIC KEY"));
        // The private key parses and its public half matches the advertised SPKI.
        let key = SigningKey::from_pkcs8_pem(start.device_private_key.trim()).expect("key");
        let derived = key
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("pem");
        assert_eq!(derived, start.device_public_key);
        assert!(
            p256::ecdsa::VerifyingKey::from_public_key_pem(start.device_public_key.trim()).is_ok()
        );
    }

    fn challenge_of(url: &str) -> String {
        url.split("code_challenge=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .expect("challenge")
            .to_string()
    }

    #[test]
    fn a_non_loopback_callback_is_rejected() {
        let client = TraeAuthClient::new(reqwest::Client::new());
        let error = client
            .start(
                Region::Cn,
                MACHINE,
                DEVICE,
                "http://127.0.0.1:8787/oauth/callback",
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::BadRequest);
        assert!(error.message.contains("loopback") || error.message.contains("authorize"));
        let error = client
            .start(
                Region::Cn,
                MACHINE,
                DEVICE,
                "http://10.0.0.5:19005/authorize",
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::BadRequest);
    }

    #[test]
    fn a_blank_identity_is_filled_by_start() {
        let client = TraeAuthClient::new(reqwest::Client::new());
        let start = client.start(Region::Cn, "", "", CALLBACK).expect("start");
        assert_eq!(start.machine_id.len(), 32);
        assert_eq!(start.device_id.len(), 32);
        assert!(start
            .auth_url
            .contains(&format!("machine_id={}", start.machine_id)));
        assert!(start
            .auth_url
            .contains(&format!("login_trace_id={}", start.login_trace_id)));
    }

    #[test]
    fn a_generated_identity_is_a_fresh_hex32_pair() {
        let (machine, device) = new_machine_identity();
        assert_eq!(machine.len(), 32);
        assert_eq!(device.len(), 32);
        assert!(machine.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(device.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(machine, device);
        let (machine2, _) = new_machine_identity();
        assert_ne!(machine, machine2, "a fresh pair is generated per login");
        // Legacy trace helper still derives the last 16 of the concatenation.
        let combined = format!("{machine}{device}");
        assert_eq!(
            login_trace_id(&machine, &device),
            combined[combined.len() - 16..].to_string()
        );
    }

    #[test]
    fn code_callback_is_parsed() {
        let info = parse_callback_url(&code_callback_url("trace-9")).unwrap();
        assert!(info.is_code_callback());
        assert_eq!(info.auth_code, "auth-code-1");
        assert_eq!(info.login_trace_id, "trace-9");
        assert_eq!(info.host, "https://api.trae.cn");
    }

    #[test]
    fn callback_parsing_accepts_encoded_json() {
        let info = parse_callback_url(&callback_url()).unwrap();
        assert!(!info.is_code_callback());
        assert_eq!(info.refresh_token, "refresh-1");
        assert_eq!(info.uid, "uid-1");
        assert_eq!(info.nickname, "nick");
        assert_eq!(info.enterprise_id, "ent-1");
    }

    #[test]
    fn callback_parsing_falls_back_to_user_jwt() {
        let jwt = json!({"Token": "access-from-jwt", "RefreshToken": "refresh-from-jwt"});
        let url = format!("http://x/cb?userJwt={}", encode(&jwt.to_string()));
        let info = parse_callback_url(&url).unwrap();
        assert_eq!(info.refresh_token, "refresh-from-jwt");
    }

    #[test]
    fn a_callback_without_any_token_is_a_bad_request() {
        let error = parse_callback_url("http://x/cb?foo=1").unwrap_err();
        assert_eq!(error.kind, ErrorKind::BadRequest);
    }

    #[test]
    fn international_login_is_unsupported() {
        let client = TraeAuthClient::new(reqwest::Client::new());
        let error = client
            .start(Region::Intl, MACHINE, DEVICE, CALLBACK)
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn device_proof_signs_the_client_input() {
        let (private_pem, public_pem) = new_device_key_pair().unwrap();
        let proof = device_proof(&private_pem, CLIENT_ID, "refresh-2").unwrap();
        assert_eq!(proof["Nonce"].as_str().unwrap().len(), 32);
        assert!(proof["Timestamp"].as_i64().unwrap() > 1_700_000_000);
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine;
        let der = STANDARD
            .decode(proof["Signature"].as_str().unwrap())
            .unwrap();
        let signature = Signature::from_der(&der).unwrap();
        let verifying = p256::ecdsa::VerifyingKey::from_public_key_pem(public_pem.trim()).unwrap();
        let input = format!(
            "POST\n{}\n{}\n{}\n{}\n{}",
            OAUTH_EXCHANGE_PATH_V3,
            CLIENT_ID,
            "refresh-2",
            proof["Timestamp"],
            proof["Nonce"].as_str().unwrap()
        );
        use p256::ecdsa::signature::Verifier;
        verifying
            .verify(input.as_bytes(), &signature)
            .expect("signature matches the advertised public key");
    }

    #[tokio::test]
    async fn completion_exchanges_auth_code_and_fills_missing_identity() {
        let server = spawn_server(|request| match request.path() {
            "/trae/api/v3/oauth/ExchangeToken" => Reply::json(
                200,
                json!({
                    "Result": {
                        "Token": "access-1",
                        "RefreshToken": "refresh-2",
                        "TokenExpireAt": 1_900_000_000_000_i64,
                        "BoundDeviceID": "dev-1",
                        "DeviceBindStatus": "BOUND"
                    }
                })
                .to_string(),
            ),
            "/cloudide/api/v3/trae/GetUserInfo" => Reply::json(
                200,
                json!({"Result": {"UserID": "uid-9", "ScreenName": "nine"}}).to_string(),
            ),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let client = TraeAuthClient::with_base(reqwest::Client::new(), &server.base_url);
        let (private_pem, public_pem) = new_device_key_pair().unwrap();
        let url = code_callback_url("trace-1");
        let material =
            TraeDeviceMaterial::new(MACHINE, DEVICE, "verifier-1", &private_pem, &public_pem);
        let credential = client.complete(Region::Cn, &url, &material).await.unwrap();
        assert_eq!(credential.access_token, "access-1");
        assert_eq!(credential.refresh_token, "refresh-2");
        assert_eq!(credential.uid, "uid-9");
        assert_eq!(credential.nickname, "nine");
        assert_eq!(credential.machine_id, MACHINE);
        assert_eq!(credential.device_id, DEVICE);
        assert_eq!(credential.expires_at, 1_900_000_000);
        assert_eq!(credential.device_public_key, public_pem.trim());
        assert_eq!(server.request_count(), 2);
        let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
        assert_eq!(body["ClientID"], CLIENT_ID);
        assert_eq!(body["AuthCode"], "auth-code-1");
        assert_eq!(body["CodeVerifier"], "verifier-1");
        assert_eq!(body["IDEVersion"], IDE_VERSION);
        assert_eq!(body["DeviceInfo"]["DeviceID"], DEVICE);
        assert_eq!(
            body["DeviceInfo"]["DevicePublicKey"]
                .as_str()
                .unwrap()
                .trim(),
            public_pem.trim()
        );
        assert!(server.requests()[1]
            .header("x-cloudide-token")
            .is_some_and(|value| value == "access-1"));
    }

    #[tokio::test]
    async fn completion_still_accepts_a_legacy_refresh_token_callback() {
        let server = spawn_server(|request| match request.path() {
            "/trae/api/v3/oauth/ExchangeToken" => Reply::json(
                200,
                json!({
                    "Result": {
                        "Token": "access-old",
                        "RefreshToken": "refresh-old",
                        "TokenExpireAt": 1_900_000_000_000_i64
                    }
                })
                .to_string(),
            ),
            _ => Reply::json(404, "{}"),
        })
        .await;
        let client = TraeAuthClient::with_base(reqwest::Client::new(), &server.base_url);
        let (private_pem, public_pem) = new_device_key_pair().unwrap();
        let material = TraeDeviceMaterial::new(MACHINE, DEVICE, "", &private_pem, &public_pem);
        let credential = client
            .complete(Region::Cn, &callback_url(), &material)
            .await
            .unwrap();
        assert_eq!(credential.access_token, "access-old");
        assert_eq!(credential.uid, "uid-1");
        let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
        assert_eq!(body["RefreshToken"], "refresh-1");
        assert_eq!(body["DeviceInfo"]["DeviceID"], DEVICE);
    }

    #[tokio::test]
    async fn a_rejected_exchange_is_terminal_and_sends_no_user_info_call() {
        let server = spawn_server(|_| Reply::json(401, "{}")).await;
        let client = TraeAuthClient::with_base(reqwest::Client::new(), &server.base_url);
        let (private_pem, public_pem) = new_device_key_pair().unwrap();
        let material =
            TraeDeviceMaterial::new(MACHINE, DEVICE, "verifier-1", &private_pem, &public_pem);
        let error = client
            .complete(Region::Cn, &code_callback_url("trace-1"), &material)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::AuthInvalid);
        assert_eq!(server.request_count(), 1);
    }
}
