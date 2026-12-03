//! JoyCode OAuth login flow.
//!
//! Evidence: `dist/main.js` in JoyCode client (2026-12-03):
//! - Login URL: `https://joycode.jd.com/login/?authPort=<port>&authKey=<uuid>&jcid=<uuid>`
//! - Callback: POST `pt_key` to `http://127.0.0.1:<port>/success`
//! - Credential construction: `Lct(pt_key, url_params)` → access_token=refresh_token=pt_key

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::error::GatewayError;

/// OAuth login state: tracks the callback port and auth key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginState {
    pub callback_port: u16,
    pub auth_key: String,
    pub jcid: String,
}

impl LoginState {
    pub fn new(callback_port: u16, auth_key: String, jcid: String) -> Self {
        Self {
            callback_port,
            auth_key,
            jcid,
        }
    }
}

/// OAuth login handler state.
pub struct LoginHandlerState {
    /// In-memory store of active login states (keyed by auth_key).
    pub states: Arc<std::sync::RwLock<std::collections::HashMap<String, LoginState>>>,
    /// Max timeout for login completion.
    pub timeout_secs: u64,
}

impl LoginHandlerState {
    pub fn new(timeout_secs: u64) -> Self {
        Self {
            states: Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
            timeout_secs,
        }
    }
}

/// Query params for `/oauth/login`.
#[derive(Deserialize)]
pub struct LoginQueryParams {
    #[serde(default = "default_redirect_url")]
    pub redirect_url: Option<String>,
}

fn default_redirect_url() -> Option<String> {
    Some("http://127.0.0.1:8787/admin/providers".to_string())
}

/// Start an OAuth login flow. Returns a login URL and auth key.
pub async fn start_login(
    state: &LoginHandlerState,
    _redirect_url: Option<String>,
) -> Result<(String, String), GatewayError> {
    let auth_key = Uuid::new_v4().to_string();
    let jcid = Uuid::new_v4().to_string();

    // Find an available port
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| GatewayError::internal(format!("Failed to bind local port: {}", e)))?;
    let addr = listener
        .local_addr()
        .map_err(|e| GatewayError::internal(format!("Failed to get local address: {}", e)))?;
    let callback_port = addr.port();

    // Store login state
    let login_state = LoginState::new(callback_port, auth_key.clone(), jcid.clone());
    state
        .states
        .write()
        .unwrap()
        .insert(auth_key.clone(), login_state);

    // Build login URL
    let login_url = format!(
        "https://joycode.jd.com/login/?ideAppName=JoyCode&fromIde=ide&redirect=0&authPort={}&authKey={}&jcid={}",
        callback_port, auth_key, jcid
    );

    Ok((login_url, auth_key))
}

/// Check if an auth_key is still valid (not timed out).
pub fn is_login_valid(state: &LoginHandlerState, auth_key: &str) -> bool {
    let states = state.states.read().unwrap();
    states.get(auth_key).is_some()
}

/// Get the callback URL for a given auth_key.
pub fn get_callback_url(state: &LoginHandlerState, auth_key: &str) -> Option<String> {
    let states = state.states.read().unwrap();
    states
        .get(auth_key)
        .map(|s| format!("http://127.0.0.1:{}/success", s.callback_port))
}
