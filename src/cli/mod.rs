//! Command line interface: `serve`, `doctor` and `config-example`.
//!
//! Configuration precedence (highest first):
//! 1. explicit `--config` / `--data-dir` arguments,
//! 2. `POLYGATE_CONFIG` and the other `POLYGATE_*` environment variables,
//! 3. `<data-dir>/config.toml`,
//! 4. built-in defaults.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tracing::info;

use crate::account_service::AccountService;
use crate::config::Config;
use crate::error::GatewayError;
use crate::runtime::Gateway;
use crate::security::SecretBox;
use crate::storage::Storage;

#[cfg(test)]
mod tests;

#[derive(Debug, Parser)]
#[command(
    name = "polygate",
    version,
    about = "Multi-provider coding agent gateway",
    arg_required_else_help = true
)]
pub struct Cli {
    /// Path to the TOML configuration file.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Data directory for the database and master key.
    #[arg(long, global = true, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Command {
    /// Start the HTTP gateway.
    Serve,
    /// Check configuration, keys, database and listen address.
    Doctor,
    /// Print a complete example configuration.
    ConfigExample,
    /// Import a Lingxi instance chain (access/refresh pair + expiries) without
    /// the admin panel. The seed is read from a file so tokens never appear in
    /// the process list. The seed must come from a desktop-client SSO login
    /// that carries the model channel; a SMS-login seed has no model channel.
    ImportLingxi {
        /// File containing the Lingxi seed (`key=value` lines).
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// Account name shown in the admin panel.
        #[arg(long)]
        name: Option<String>,
    },
    /// Import a Raccoon (商汤小浣熊) browser session (`xhx_token`) without the
    /// admin panel. Accepts the JSON written by `tools/raccoon-extract.js`
    /// (`token` / `access_token` / a whole Cookie) or a bare token file.
    ImportRaccoon {
        /// File containing the Raccoon token (`key=value` / JSON / bare token).
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// Account name shown in the admin panel.
        #[arg(long)]
        name: Option<String>,
    },
    /// Import a TeleAgent (中国电信星辰) `<tenant>:<JWT>` login token without the
    /// admin panel. Seed keys: token (required), device_id, install_id,
    /// app_version (default 3.2.0-rc.3). The token is ~7 days.
    ImportTeleagent {
        /// File containing the TeleAgent seed (`key=value` lines).
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// Account name shown in the admin panel.
        #[arg(long)]
        name: Option<String>,
    },
    /// Import a DuMate gateway bearer (`key=value` seed) without the admin
    /// panel. The token is read from a file so it never appears in the process
    /// list. The bearer is valid ~18 h; re-import after it expires.
    ImportDumate {
        /// File containing the DuMate seed (`access_token=` / `account_id=` …).
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// Account name shown in the admin panel.
        #[arg(long)]
        name: Option<String>,
    },
    /// Import a Comate license (`key=value` seed) without the admin panel.
    /// The license is the desktop login id (`baidu.comate.license`).
    ImportComate {
        /// File containing the Comate seed (`license=` / `username=` …).
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// Account name shown in the admin panel.
        #[arg(long)]
        name: Option<String>,
    },
}

/// Parse arguments and run. Returns the process exit code.
pub async fn run() -> i32 {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return if err.use_stderr() { 2 } else { 0 };
        }
    };
    match execute(cli).await {
        Ok(()) => 0,
        Err(err) => {
            err.log("cli");
            eprintln!("error: {}", err.message);
            1
        }
    }
}

/// Execute one parsed command. Separate from [`run`] so tests can drive every
/// command without spawning a process.
pub async fn execute(cli: Cli) -> Result<(), GatewayError> {
    match cli.command {
        Command::ConfigExample => {
            print!("{}", crate::config::example_config());
            Ok(())
        }
        Command::Doctor => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            let report = doctor(&config).await;
            print!("{}", report.render());
            if report.ok() {
                Ok(())
            } else {
                Err(GatewayError::config("doctor reported failing checks"))
            }
        }
        Command::ImportLingxi { seed_file, name } => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            config.prepare_dirs()?;
            let seed = std::fs::read_to_string(&seed_file).map_err(|_| {
                GatewayError::config(format!(
                    "cannot read the Lingxi seed file at {}",
                    seed_file.display()
                ))
            })?;
            let credential = crate::providers::lingxi::LingxiCredential::from_seed(&seed)?;
            let secret_box = std::sync::Arc::new(SecretBox::from_env_or_file(&config.data_dir)?);
            let storage = std::sync::Arc::new(
                Storage::open_url(&config.database.url, config.database.max_connections).await?,
            );
            let accounts = AccountService::new((*storage).clone(), secret_box);
            let (account, quota) =
                crate::admin::upsert_lingxi_credential(&accounts, &credential, name.as_deref())
                    .await?;
            println!(
                "imported {} ({}) quota: {}",
                account.name,
                account.external_id.as_deref().unwrap_or("-"),
                quota
            );
            Ok(())
        }
        Command::ImportTeleagent { seed_file, name } => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            config.prepare_dirs()?;
            let seed = std::fs::read_to_string(&seed_file).map_err(|_| {
                GatewayError::config(format!(
                    "cannot read the TeleAgent seed file at {}",
                    seed_file.display()
                ))
            })?;
            let credential = teleagent_credential_from_seed(&seed)?;
            let secret_box = std::sync::Arc::new(SecretBox::from_env_or_file(&config.data_dir)?);
            let storage = std::sync::Arc::new(
                Storage::open_url(&config.database.url, config.database.max_connections).await?,
            );
            let accounts = AccountService::new((*storage).clone(), secret_box);
            let account =
                crate::admin::upsert_teleagent_credential(&accounts, &credential, name.as_deref())
                    .await?;
            println!(
                "imported {} ({}) note: TeleAgent token lasts ~7 days, re-import after expiry",
                account.name,
                account.external_id.as_deref().unwrap_or("-"),
            );
            Ok(())
        }
        Command::ImportDumate { seed_file, name } => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            config.prepare_dirs()?;
            let seed = std::fs::read_to_string(&seed_file).map_err(|_| {
                GatewayError::config(format!(
                    "cannot read the DuMate seed file at {}",
                    seed_file.display()
                ))
            })?;
            let credential = crate::providers::dumate::DumateCredential::from_seed(&seed)?;
            let secret_box = std::sync::Arc::new(SecretBox::from_env_or_file(&config.data_dir)?);
            let storage = std::sync::Arc::new(
                Storage::open_url(&config.database.url, config.database.max_connections).await?,
            );
            let accounts = AccountService::new((*storage).clone(), secret_box);
            let account =
                crate::admin::upsert_dumate_credential(&accounts, &credential, name.as_deref())
                    .await?;
            // DuMate shares the Baidu points ledger; the console cookie is the
            // only balance source, and nothing else refreshes it automatically.
            let quota = match accounts.credentials().load(&account.id).await {
                Ok(Some(stored)) if !credential.console_cookie.is_empty() => {
                    let provider = crate::providers::dumate::DumateProvider::new(
                        "dumate-cn",
                        crate::config::Region::Cn,
                        crate::config::Verification::Verified,
                        reqwest::Client::new(),
                    );
                    match crate::providers::Provider::quota(&provider, &stored).await {
                        Ok(mut snapshot) => {
                            snapshot.account_id = account.id.clone();
                            storage.quota().save(&snapshot).await?;
                            format!(
                                "total={:?} remaining={:?} (saved)",
                                snapshot.total, snapshot.remaining
                            )
                        }
                        Err(error) => format!("probe failed: {}", error.message),
                    }
                }
                _ => "not probed (no console cookie)".to_string(),
            };
            println!(
                "imported {} ({}) quota: {} note: bearer valid ~18h, re-import after expiry",
                account.name,
                account.external_id.as_deref().unwrap_or("-"),
                quota
            );
            Ok(())
        }
        Command::ImportComate { seed_file, name } => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            config.prepare_dirs()?;
            let seed = std::fs::read_to_string(&seed_file).map_err(|_| {
                GatewayError::config(format!(
                    "cannot read the Comate seed file at {}",
                    seed_file.display()
                ))
            })?;
            let credential = crate::providers::comate::ComateCredential::from_seed(&seed)?;
            let secret_box = std::sync::Arc::new(SecretBox::from_env_or_file(&config.data_dir)?);
            let storage = std::sync::Arc::new(
                Storage::open_url(&config.database.url, config.database.max_connections).await?,
            );
            let accounts = AccountService::new((*storage).clone(), secret_box);
            // Probe the catalogue before storing so a dead license never lands.
            let provider = crate::providers::comate::ComateProvider::new(
                "comate-cn",
                crate::config::Region::Cn,
                crate::config::Verification::Experimental,
                reqwest::Client::new(),
            );
            let candidate = crate::accounts::Credential::from_value(credential.to_json());
            let models = crate::providers::Provider::list_models(&provider, &candidate).await?;
            let account =
                crate::admin::upsert_comate_credential(&accounts, &credential, name.as_deref())
                    .await?;
            println!(
                "imported {} ({}) models={} note: Ask-mode chat; tools are prompt-projected",
                account.name,
                account.external_id.as_deref().unwrap_or("-"),
                models.len()
            );
            Ok(())
        }
        Command::ImportRaccoon { seed_file, name } => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            config.prepare_dirs()?;
            let seed = std::fs::read_to_string(&seed_file).map_err(|_| {
                GatewayError::config(format!(
                    "cannot read the Raccoon seed file at {}",
                    seed_file.display()
                ))
            })?;
            let credential = raccoon_credential_from_seed(&seed)?;
            // Learn the device this session is actually bound to and persist it,
            // so chats reuse the real identity instead of a synthesized one (a
            // synthetic device is risk code 200109). Read-only probe; on failure
            // the device stays unknown and the derived fallback is used.
            let credential = {
                let http = crate::providers::raccoon::RaccoonHttp::new(reqwest::Client::new());
                match http.visit(&credential).await {
                    Ok(value) => {
                        let (device, session) =
                            crate::providers::raccoon::credential::trusted_device(&value);
                        credential.with_device(device, session)
                    }
                    Err(_) => credential,
                }
            };
            let secret_box = std::sync::Arc::new(SecretBox::from_env_or_file(&config.data_dir)?);
            let storage = std::sync::Arc::new(
                Storage::open_url(&config.database.url, config.database.max_connections).await?,
            );
            let accounts = AccountService::new((*storage).clone(), secret_box);
            let account =
                crate::admin::upsert_raccoon_credential(&accounts, &credential, name.as_deref())
                    .await?;
            // Prime the points ledger so the account list shows the balance.
            let quota = match accounts.credentials().load(&account.id).await {
                Ok(Some(stored)) => {
                    let provider = crate::providers::raccoon::RaccoonProvider::new(
                        "raccoon-cn",
                        crate::config::Region::Cn,
                        crate::config::Verification::Experimental,
                        reqwest::Client::new(),
                    );
                    match crate::providers::Provider::quota(&provider, &stored).await {
                        Ok(mut snapshot) => {
                            snapshot.account_id = account.id.clone();
                            storage.quota().save(&snapshot).await?;
                            format!("remaining={:?}", snapshot.remaining)
                        }
                        Err(error) => format!("probe failed: {}", error.message),
                    }
                }
                _ => "not probed".to_string(),
            };
            println!(
                "imported {} ({}) quota: {} note: {}",
                account.name,
                account.external_id.as_deref().unwrap_or("-"),
                quota,
                if credential.can_refresh() {
                    "desktop pair stored; it rotates itself until the IAM session ends (~30 days)"
                } else {
                    "browser JWT only; re-import when it expires (~30 days)"
                }
            );
            Ok(())
        }
        Command::Serve => {
            let config = Config::load(cli.config.as_deref(), cli.data_dir)?;
            init_logging(&config.logging.level);
            info!(version = crate::VERSION, "starting polygate");
            let gateway = Gateway::bind(config).await?;
            println!(
                "polygate {} listening on http://{}",
                crate::VERSION,
                gateway.local_addr()
            );
            gateway.serve(shutdown_signal()).await
        }
    }
}

/// Accept the extractor's JSON object, `key=value` lines, or a bare token.
/// Parse a TeleAgent seed (`key=value` lines): token (required), device_id,
/// install_id, app_version. Comments/unknown keys ignored.
fn teleagent_credential_from_seed(
    seed: &str,
) -> Result<crate::providers::teleagent::TeleagentCredential, GatewayError> {
    let mut map = serde_json::Map::new();
    for line in seed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.trim().to_string(), serde_json::json!(value.trim()));
        }
    }
    let credential = crate::accounts::Credential::from_value(serde_json::Value::Object(map));
    crate::providers::teleagent::TeleagentCredential::from_credential(&credential)
}

fn raccoon_credential_from_seed(
    seed: &str,
) -> Result<crate::providers::raccoon::RaccoonCredential, GatewayError> {
    let trimmed = seed.trim();
    if trimmed.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|_| GatewayError::config("Raccoon seed JSON is not valid"))?;
        return crate::providers::raccoon::RaccoonCredential::from_value(&value);
    }
    let mut object = serde_json::Map::new();
    let mut bare = None;
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match line.split_once('=') {
            Some((key, value)) => {
                object.insert(key.trim().to_string(), serde_json::json!(value.trim()));
            }
            None => bare = Some(line.to_string()),
        }
    }
    if object.is_empty() {
        let token = bare.unwrap_or_else(|| trimmed.to_string());
        object.insert("token".to_string(), serde_json::json!(token));
    }
    crate::providers::raccoon::RaccoonCredential::from_value(&serde_json::Value::Object(object))
}

fn init_logging(level: &str) {
    let filter = tracing_subscriber::EnvFilter::try_new(level)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

/// Resolve on Ctrl+C, or SIGTERM on Unix.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(%error, "failed to listen for ctrl-c");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::warn!(%error, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("ctrl-c received; shutting down"),
        _ = terminate => info!("SIGTERM received; shutting down"),
    }
}

// ---------------------------------------------------------------------------
// Doctor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|check| check.ok)
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for check in &self.checks {
            let status = if check.ok { "ok" } else { "FAIL" };
            out.push_str(&format!("[{status}] {}: {}\n", check.name, check.detail));
        }
        out
    }
}

fn pass(name: &'static str, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name,
        ok: true,
        detail: detail.into(),
    }
}

fn fail(name: &'static str, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name,
        ok: false,
        detail: detail.into(),
    }
}

/// Inspect the resolved configuration without serving. Never prints secret
/// values: key material is only reported as present/absent.
pub async fn doctor(config: &Config) -> DoctorReport {
    let mut checks = Vec::new();

    checks.push(pass(
        "config",
        format!(
            "loaded {} provider entries, listen {}",
            config.providers.len(),
            config.server.listen
        ),
    ));

    let keys = config.gateway_keys();
    checks.push(if keys.is_empty() {
        fail(
            "api_key",
            "no gateway API key configured; set POLYGATE_API_KEY or auth.api_keys",
        )
    } else {
        pass("api_key", format!("{} key(s) configured", keys.len()))
    });

    checks.push(master_key_check(config));
    checks.push(database_check(config).await);
    checks.push(providers_check(config));
    checks.push(listen_check(config));

    DoctorReport { checks }
}

fn master_key_check(config: &Config) -> DoctorCheck {
    let from_env = std::env::var("POLYGATE_MASTER_KEY").is_ok();
    let file = config.data_dir.join("master.key");
    if !from_env && !file.exists() {
        return pass(
            "master_key",
            "not configured yet; a new key will be generated on first serve",
        );
    }

    let source = if from_env {
        "environment"
    } else {
        "master.key file"
    };
    match SecretBox::from_env_or_file(&config.data_dir) {
        Ok(_) => pass("master_key", format!("usable ({source}, 32 bytes)")),
        Err(err) => fail("master_key", err.message),
    }
}

async fn database_check(config: &Config) -> DoctorCheck {
    match Storage::open_url(&config.database.url, config.database.max_connections).await {
        Ok(storage) => {
            storage.close().await;
            pass("database", "reachable; migrations applied; pool closed")
        }
        Err(err) => fail("database", err.message),
    }
}

fn providers_check(config: &Config) -> DoctorCheck {
    let enabled: Vec<&crate::config::ProviderConfig> =
        config.providers.iter().filter(|p| p.enabled).collect();
    if enabled.is_empty() {
        return fail("providers", "no enabled providers configured");
    }
    let summary = enabled
        .iter()
        .map(|provider| format!("{}:{}", provider.provider_id(), provider.kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    pass("providers", summary)
}

fn listen_check(config: &Config) -> DoctorCheck {
    match config.server.socket_addr() {
        Ok(addr) => match std::net::TcpListener::bind(addr) {
            Ok(listener) => {
                drop(listener);
                pass("listen", format!("{addr} is bindable"))
            }
            Err(err) => fail("listen", format!("cannot bind {addr}: {err}")),
        },
        Err(err) => fail("listen", err.message),
    }
}
