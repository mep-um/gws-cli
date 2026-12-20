// Copyright 2026 Google LLC
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Authentication and Credential Management
//!
//! Handles obtaining OAuth 2.0 access tokens and Service Account tokens.
//! Supports local user flow (via a loopback server) and Application Default Credentials,
//! with token caching to minimize repeated authentication overhead.

use std::path::PathBuf;

use anyhow::Context;
use serde::Deserialize;

use crate::credential_store;

const PROXY_ENV_VARS: &[&str] = &[
    "http_proxy",
    "HTTP_PROXY",
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
];

/// Response from Google's token endpoint
#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    token_type: String,
}

fn refresh_request(
    client: &reqwest::Client,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> reqwest::RequestBuilder {
    let params = [
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];

    client
        .post("https://oauth2.googleapis.com/token")
        .form(&params)
}

/// Obtain one user token without opening token storage or maintaining saved keys.
pub(crate) async fn read_only_token<F, Fut>(
    client: &reqwest::Client,
    non_interactive: bool,
    timing: crate::helpers::read::Timing,
    send: F,
) -> Result<String, crate::error::GwsError>
where
    F: FnOnce(reqwest::RequestBuilder) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, &'static str>>,
{
    use crate::error::GwsError;
    if let Ok(token) = std::env::var("GOOGLE_WORKSPACE_CLI_TOKEN") {
        if !token.is_empty() {
            return Ok(token);
        }
    }
    let file = std::env::var("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE").ok();
    let dir = crate::auth_commands::config_dir();
    let creds = timing
        .timed(
            "credentials",
            load_credentials(
                file.as_deref(),
                &dir.join("credentials.enc"),
                &dir.join("credentials.json"),
                LoadMode::ReadOnly { non_interactive },
            ),
        )
        .await
        .map_err(|err| {
            let message = if let Some(reason) = err.downcast_ref::<credential_store::PreviewError>()
            {
                reason.to_string()
            } else if err.is::<serde_json::Error>()
                || err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::InvalidData)
            {
                "Invalid credentials. Check the user credential file format.".into()
            } else {
                "Cannot read credentials. Check the selected profile and file permissions.".into()
            };
            GwsError::Auth(format!("Workspace read blocked. {message}"))
        })?;
    let Credential::AuthorizedUser(secret) = creds else {
        return Err(GwsError::Auth(
            "Workspace read blocked. Use user credentials instead of a service account.".into(),
        ));
    };
    let response = timing.timed(
        "refresh",
        send(refresh_request(
            client,
            &secret.client_id,
            &secret.client_secret,
            &secret.refresh_token,
        )),
    )
    .await
    .map_err(|reason| GwsError::Auth(match reason {
        "request failed" | "request timed out" | "rate limited" | "service unavailable" =>
            "Workspace read blocked. Token refresh unavailable. Check connectivity and retry.",
        "malformed response" => "Workspace read blocked. Invalid token refresh response.",
        _ => "Workspace read blocked. Token refresh failed. Check the selected sign-in and authorization.",
    }.into()))?;
    serde_json::from_value::<TokenResponse>(response)
        .ok()
        .filter(|response| {
            response.expires_in > 0
                && response.token_type.eq_ignore_ascii_case("bearer")
                && !response.access_token.trim().is_empty()
        })
        .map(|response| response.access_token)
        .ok_or_else(|| {
            GwsError::Auth("Workspace read blocked. Invalid token refresh response.".into())
        })
}

/// Refresh an access token using reqwest (supports HTTP proxy via environment variables).
/// This is used as a fallback when yup-oauth2's hyper-based client fails due to proxy issues.
async fn refresh_token_with_reqwest(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> anyhow::Result<String> {
    let client = crate::client::shared_client().map_err(anyhow::Error::from)?;
    let response = refresh_request(&client, client_id, client_secret, refresh_token)
        .send()
        .await
        .context("Failed to send token refresh request")?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response_text_or_placeholder(response.text().await);
        anyhow::bail!("Token refresh failed with status {}: {}", status, body);
    }

    let token_response: TokenResponse = response
        .json()
        .await
        .context("Failed to parse token response")?;

    Ok(token_response.access_token)
}

/// Returns the project ID to be used for quota and billing (sets the `x-goog-user-project` header).
///
/// Priority:
/// 1. `GOOGLE_WORKSPACE_PROJECT_ID` environment variable.
/// 2. `project_id` from the OAuth client configuration (`client_secret.json`).
/// 3. `quota_project_id` from Application Default Credentials (ADC).
pub fn get_quota_project() -> Option<String> {
    // 1. Explicit environment variable (highest priority)
    if let Ok(project_id) = std::env::var("GOOGLE_WORKSPACE_PROJECT_ID") {
        if !project_id.is_empty() {
            return Some(project_id);
        }
    }

    // 2. Project ID from the OAuth client configuration (set via `gws auth setup`)
    if let Ok(config) = crate::oauth_config::load_client_config() {
        if !config.project_id.is_empty() {
            return Some(config.project_id);
        }
    }

    if crate::profile::active().is_some() {
        return None;
    }

    // 3. Fallback to Application Default Credentials (ADC)
    let path = std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
        .ok()
        .map(PathBuf::from)
        .or_else(adc_well_known_path)?;
    let content = std::fs::read_to_string(path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    json.get("quota_project_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Returns the well-known Application Default Credentials path:
/// `~/.config/gcloud/application_default_credentials.json`.
///
/// Note: `dirs::config_dir()` returns `~/Library/Application Support` on macOS, which is
/// wrong for gcloud. The Google Cloud SDK always uses `~/.config/gcloud` regardless of OS.
fn adc_well_known_path() -> Option<PathBuf> {
    dirs::home_dir().map(|d| {
        d.join(".config")
            .join("gcloud")
            .join("application_default_credentials.json")
    })
}

/// Types of credentials we support
#[derive(Debug)]
enum Credential {
    AuthorizedUser(yup_oauth2::authorized_user::AuthorizedUserSecret),
    ServiceAccount(yup_oauth2::ServiceAccountKey),
}

/// Fetches access tokens for a fixed set of scopes.
///
/// Long-running helpers use this trait so they can request a fresh token before
/// each API call instead of holding a single token string until it expires.
#[async_trait::async_trait]
pub trait AccessTokenProvider: Send + Sync {
    async fn access_token(&self) -> anyhow::Result<String>;
}

/// A token provider backed by [`get_token`].
///
/// This keeps the scope list in one place so call sites can ask for a fresh
/// token whenever they need to make another request.
#[derive(Debug, Clone)]
pub struct ScopedTokenProvider {
    scopes: Vec<String>,
}

impl ScopedTokenProvider {
    pub fn new(scopes: &[&str]) -> Self {
        Self {
            scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
        }
    }
}

#[async_trait::async_trait]
impl AccessTokenProvider for ScopedTokenProvider {
    async fn access_token(&self) -> anyhow::Result<String> {
        if let Some(profile) = crate::profile::active() {
            return Ok(crate::helpers::read::renew_profile_token(profile).await?);
        }
        let scopes: Vec<&str> = self.scopes.iter().map(String::as_str).collect();
        get_token(&scopes).await
    }
}

pub fn token_provider(scopes: &[&str]) -> ScopedTokenProvider {
    ScopedTokenProvider::new(scopes)
}

/// A fake [`AccessTokenProvider`] for tests that returns tokens from a queue.
#[cfg(test)]
pub struct FakeTokenProvider {
    tokens: std::sync::Arc<tokio::sync::Mutex<std::collections::VecDeque<String>>>,
}

#[cfg(test)]
impl FakeTokenProvider {
    pub fn new(tokens: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            tokens: std::sync::Arc::new(tokio::sync::Mutex::new(
                tokens.into_iter().map(|t| t.to_string()).collect(),
            )),
        }
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl AccessTokenProvider for FakeTokenProvider {
    async fn access_token(&self) -> anyhow::Result<String> {
        self.tokens
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no test token remaining"))
    }
}

/// Builds an OAuth2 authenticator and returns an access token.
///
/// Tries credentials in order:
/// 0. `GOOGLE_WORKSPACE_CLI_TOKEN` env var (raw access token, highest priority)
/// 1. `GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE` env var (plaintext JSON, can be User or Service Account)
/// 2. Encrypted credentials at `~/.config/gws/credentials.enc`
/// 3. Plaintext credentials at `~/.config/gws/credentials.json` (User only)
/// 4. Application Default Credentials (ADC):
///    - `GOOGLE_APPLICATION_CREDENTIALS` env var (path to a JSON credentials file), then
///    - Well-known ADC path: `~/.config/gcloud/application_default_credentials.json`
///      (populated by `gcloud auth application-default login`)
pub async fn get_token(scopes: &[&str]) -> anyhow::Result<String> {
    if let Some(profile) = crate::profile::active() {
        return Ok(crate::helpers::read::profile_token(&profile.account).await?);
    }
    // 0. Direct token from env var (highest priority, bypasses all credential loading)
    if let Ok(token) = std::env::var("GOOGLE_WORKSPACE_CLI_TOKEN") {
        if !token.is_empty() {
            return Ok(token);
        }
    }

    let creds_file = std::env::var("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE").ok();
    let config_dir = crate::auth_commands::config_dir();
    let enc_path = credential_store::encrypted_credentials_path();
    let default_path = config_dir.join("credentials.json");
    let token_cache = config_dir.join("token_cache.json");

    let creds = load_credentials_inner(creds_file.as_deref(), &enc_path, &default_path).await?;
    get_token_inner(scopes, creds, &token_cache).await
}

/// Check if HTTP proxy environment variables are set
pub(crate) fn has_proxy_env() -> bool {
    PROXY_ENV_VARS
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

pub(crate) fn response_text_or_placeholder<E>(result: Result<String, E>) -> String {
    result.unwrap_or_else(|_| "(could not read error response body)".to_string())
}

async fn get_token_inner(
    scopes: &[&str],
    creds: Credential,
    token_cache_path: &std::path::Path,
) -> anyhow::Result<String> {
    match creds {
        Credential::AuthorizedUser(ref secret) => {
            // If proxy env vars are set, use reqwest directly (it supports proxy)
            // This avoids waiting for yup-oauth2's hyper client to timeout
            if has_proxy_env() {
                return refresh_token_with_reqwest(
                    &secret.client_id,
                    &secret.client_secret,
                    &secret.refresh_token,
                )
                .await;
            }

            // No proxy - use yup-oauth2 (faster, has token caching)
            let auth = yup_oauth2::AuthorizedUserAuthenticator::builder(secret.clone())
                .with_storage(Box::new(crate::token_storage::EncryptedTokenStorage::new(
                    token_cache_path.to_path_buf(),
                )))
                .build()
                .await
                .context("Failed to build authorized user authenticator")?;

            let token = auth.token(scopes).await.context("Failed to get token")?;
            Ok(token
                .token()
                .ok_or_else(|| anyhow::anyhow!("Token response contained no access token"))?
                .to_string())
        }
        Credential::ServiceAccount(key) => {
            let tc_filename = token_cache_path
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| "token_cache.json".to_string());
            let sa_cache = token_cache_path.with_file_name(format!("sa_{tc_filename}"));
            let builder = yup_oauth2::ServiceAccountAuthenticator::builder(key).with_storage(
                Box::new(crate::token_storage::EncryptedTokenStorage::new(sa_cache)),
            );

            let auth = builder
                .build()
                .await
                .context("Failed to build service account authenticator")?;

            let token = auth.token(scopes).await.context("Failed to get token")?;
            Ok(token
                .token()
                .ok_or_else(|| anyhow::anyhow!("Token response contained no access token"))?
                .to_string())
        }
    }
}

/// Parse a plaintext JSON credential file into a [`Credential`].
///
/// Determines the credential type from the `"type"` field:
/// - `"service_account"` → [`Credential::ServiceAccount`]
/// - anything else (including `"authorized_user"`) → [`Credential::AuthorizedUser`]
///
/// Uses the already-parsed `serde_json::Value` to avoid a second string parse.
async fn parse_credential_file(
    path: &std::path::Path,
    content: &str,
) -> anyhow::Result<Credential> {
    let json: serde_json::Value = serde_json::from_str(content)
        .with_context(|| format!("Failed to parse credentials JSON at {}", path.display()))?;

    if json.get("type").and_then(|v| v.as_str()) == Some("service_account") {
        let key = yup_oauth2::parse_service_account_key(content).with_context(|| {
            format!(
                "Failed to parse service account key from {}",
                path.display()
            )
        })?;
        return Ok(Credential::ServiceAccount(key));
    }

    // Deserialize from the Value we already have — avoids a second string parse.
    let secret: yup_oauth2::authorized_user::AuthorizedUserSecret = serde_json::from_value(json)
        .with_context(|| {
            format!(
                "Failed to parse authorized user credentials from {}",
                path.display()
            )
        })?;
    Ok(Credential::AuthorizedUser(secret))
}

async fn load_credentials_inner(
    env_file: Option<&str>,
    enc_path: &std::path::Path,
    default_path: &std::path::Path,
) -> anyhow::Result<Credential> {
    load_credentials(env_file, enc_path, default_path, LoadMode::Normal).await
}

enum LoadMode {
    Normal,
    ReadOnly { non_interactive: bool },
}

async fn load_credentials(
    env_file: Option<&str>,
    enc_path: &std::path::Path,
    default_path: &std::path::Path,
    mode: LoadMode,
) -> anyhow::Result<Credential> {
    // 1. Explicit env var — plaintext file (User or Service Account)
    if let Some(path) = env_file {
        let p = PathBuf::from(path);
        if p.exists() {
            let content = tokio::fs::read_to_string(&p)
                .await
                .with_context(|| format!("Failed to read credentials from {path}"))?;
            return parse_credential_file(&p, &content).await;
        }
        anyhow::bail!(
            "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE points to {path}, but file does not exist"
        );
    }

    // Only a missing entry permits fallback. Following symlinks here would
    // mistake a broken link for an absent credential and could switch accounts.
    let encrypted_error = || {
        anyhow::anyhow!(
            "Could not load encrypted credentials. Check file permissions and access to the \
         original encryption key, or set GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE explicitly."
        )
    };
    match enc_path.symlink_metadata() {
        Ok(_) => {
            if let LoadMode::ReadOnly { non_interactive } = mode {
                let content = credential_store::preview_for_tasks(enc_path, non_interactive)?;
                return parse_credential_file(enc_path, &content).await;
            }
            let loaded = credential_store::load_encrypted_from_path(enc_path)
                .map_err(|_| encrypted_error())?;
            let credential = parse_credential_file(enc_path, &loaded.content)
                .await
                .map_err(|_| encrypted_error())?;
            loaded.finish(enc_path);
            return Ok(credential);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(encrypted_error()),
    }

    if crate::profile::active().is_some() {
        anyhow::bail!("Selected profile requires encrypted credentials.");
    }

    // 3. Plaintext credentials at default path (AuthorizedUser)
    if default_path.exists() {
        return Ok(Credential::AuthorizedUser(
            yup_oauth2::read_authorized_user_secret(default_path)
                .await
                .with_context(|| {
                    format!("Failed to read credentials from {}", default_path.display())
                })?,
        ));
    }

    // 4a. GOOGLE_APPLICATION_CREDENTIALS env var (explicit path — hard error if missing)
    if let Ok(adc_env) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS") {
        let adc_path = PathBuf::from(&adc_env);
        if adc_path.exists() {
            let content = tokio::fs::read_to_string(&adc_path)
                .await
                .with_context(|| format!("Failed to read ADC from {adc_env}"))?;
            return parse_credential_file(&adc_path, &content).await;
        }
        anyhow::bail!(
            "GOOGLE_APPLICATION_CREDENTIALS points to {adc_env}, but file does not exist"
        );
    }

    // 4b. Well-known ADC path: ~/.config/gcloud/application_default_credentials.json
    // (populated by `gcloud auth application-default login`). Silent if absent.
    if let Some(well_known) = adc_well_known_path() {
        if well_known.exists() {
            let content = tokio::fs::read_to_string(&well_known)
                .await
                .with_context(|| format!("Failed to read ADC from {}", well_known.display()))?;
            return parse_credential_file(&well_known, &content).await;
        }
    }

    anyhow::bail!(
        "No credentials found. Run `gws auth setup` to configure, \
         `gws auth login` to authenticate, or set GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE.\n\
         Tip: Application Default Credentials (ADC) are also supported — run \
         `gcloud auth application-default login` or set GOOGLE_APPLICATION_CREDENTIALS."
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    /// RAII guard that saves the current value of an environment variable and
    /// restores it when dropped. This ensures cleanup even if a test panics.
    pub(crate) struct EnvVarGuard {
        name: String,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        /// Save the current value of `name`, then set it to `value`.
        pub(crate) fn set(name: &str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let original = std::env::var_os(name);
            std::env::set_var(name, value);
            Self {
                name: name.to_string(),
                original,
            }
        }

        /// Save the current value of `name`, then remove it.
        pub(crate) fn remove(name: &str) -> Self {
            let original = std::env::var_os(name);
            std::env::remove_var(name);
            Self {
                name: name.to_string(),
                original,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(v) => std::env::set_var(&self.name, v),
                None => std::env::remove_var(&self.name),
            }
        }
    }

    fn clear_proxy_env() -> Vec<EnvVarGuard> {
        PROXY_ENV_VARS
            .iter()
            .map(|key| EnvVarGuard::remove(key))
            .collect()
    }

    #[test]
    #[serial_test::serial]
    fn has_proxy_env_returns_false_when_unset() {
        let _guards = clear_proxy_env();
        assert!(!has_proxy_env());
    }

    #[test]
    #[serial_test::serial]
    fn has_proxy_env_returns_true_when_set() {
        let mut guards = clear_proxy_env();
        guards.push(EnvVarGuard::set(
            "HTTPS_PROXY",
            "http://proxy.internal:8080",
        ));
        assert!(has_proxy_env());
    }

    #[test]
    fn response_text_or_placeholder_returns_body() {
        let body = response_text_or_placeholder(Result::<String, ()>::Ok("error body".to_string()));
        assert_eq!(body, "error body");
    }

    #[test]
    fn response_text_or_placeholder_returns_placeholder_on_error() {
        let body = response_text_or_placeholder(Result::<String, ()>::Err(()));
        assert_eq!(body, "(could not read error response body)");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_no_options() {
        // Isolate from host ADC: override HOME so adc_well_known_path()
        // resolves to a non-existent directory, and clear the env var.
        let tmp = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set("HOME", tmp.path());
        let _adc_guard = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");

        let err = load_credentials_inner(
            None,
            &PathBuf::from("/does/not/exist1"),
            &PathBuf::from("/does/not/exist2"),
        )
        .await;

        assert!(err.is_err());
        assert!(err
            .unwrap_err()
            .to_string()
            .contains("No credentials found"));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_adc_env_var_authorized_user() {
        let mut file = NamedTempFile::new().unwrap();
        let json = r#"{
            "client_id": "adc_id",
            "client_secret": "adc_secret",
            "refresh_token": "adc_refresh",
            "type": "authorized_user"
        }"#;
        file.write_all(json.as_bytes()).unwrap();

        let _adc_guard = EnvVarGuard::set(
            "GOOGLE_APPLICATION_CREDENTIALS",
            file.path().to_str().unwrap(),
        );

        let res = load_credentials_inner(
            None,
            &PathBuf::from("/missing/enc"),
            &PathBuf::from("/missing/plain"),
        )
        .await;

        match res.unwrap() {
            Credential::AuthorizedUser(secret) => {
                assert_eq!(secret.client_id, "adc_id");
                assert_eq!(secret.refresh_token, "adc_refresh");
            }
            _ => panic!("Expected AuthorizedUser from ADC"),
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_adc_env_var_service_account() {
        let mut file = NamedTempFile::new().unwrap();
        let json = r#"{
            "type": "service_account",
            "project_id": "test-project",
            "private_key_id": "adc-key-id",
            "private_key": "-----BEGIN PRIVATE KEY-----\nMIIEvwIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\n",
            "client_email": "adc-sa@test-project.iam.gserviceaccount.com",
            "client_id": "456",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token"
        }"#;
        file.write_all(json.as_bytes()).unwrap();

        let _adc_guard = EnvVarGuard::set(
            "GOOGLE_APPLICATION_CREDENTIALS",
            file.path().to_str().unwrap(),
        );

        let res = load_credentials_inner(
            None,
            &PathBuf::from("/missing/enc"),
            &PathBuf::from("/missing/plain"),
        )
        .await;

        match res.unwrap() {
            Credential::ServiceAccount(key) => {
                assert_eq!(
                    key.client_email,
                    "adc-sa@test-project.iam.gserviceaccount.com"
                );
            }
            _ => panic!("Expected ServiceAccount from ADC"),
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_adc_env_var_missing_file() {
        let _adc_guard = EnvVarGuard::set("GOOGLE_APPLICATION_CREDENTIALS", "/does/not/exist.json");

        // When GOOGLE_APPLICATION_CREDENTIALS points to a missing file, we error immediately
        // rather than falling through — the user explicitly asked for this file.
        let err = load_credentials_inner(
            None,
            &PathBuf::from("/missing/enc"),
            &PathBuf::from("/missing/plain"),
        )
        .await;

        assert!(err.is_err());
        let msg = err.unwrap_err().to_string();
        assert!(
            msg.contains("does not exist"),
            "Should hard-error when GOOGLE_APPLICATION_CREDENTIALS points to missing file, got: {msg}"
        );
    }

    #[tokio::test]
    async fn test_load_credentials_env_file_missing() {
        let err = load_credentials_inner(
            Some("/does/not/exist"),
            &PathBuf::from("/also/missing"),
            &PathBuf::from("/still/missing"),
        )
        .await;
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("does not exist"));
    }

    #[tokio::test]
    async fn test_load_credentials_env_file_authorized_user() {
        let mut file = NamedTempFile::new().unwrap();
        let json = r#"{
            "client_id": "test_id",
            "client_secret": "test_secret",
            "refresh_token": "test_refresh",
            "type": "authorized_user"
        }"#;
        file.write_all(json.as_bytes()).unwrap();

        let res = load_credentials_inner(
            Some(file.path().to_str().unwrap()),
            &PathBuf::from("/also/missing"),
            &PathBuf::from("/still/missing"),
        )
        .await
        .unwrap();

        match res {
            Credential::AuthorizedUser(secret) => {
                assert_eq!(secret.client_id, "test_id");
                assert_eq!(secret.refresh_token, "test_refresh");
            }
            _ => panic!("Expected AuthorizedUser"),
        }
    }

    #[tokio::test]
    async fn test_load_credentials_env_file_service_account() {
        let mut file = NamedTempFile::new().unwrap();
        let json = r#"{
            "type": "service_account",
            "project_id": "test",
            "private_key_id": "test-key-id",
            "private_key": "-----BEGIN PRIVATE KEY-----\nMIIEvwIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\n",
            "client_email": "test@test.iam.gserviceaccount.com",
            "client_id": "123",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token"
        }"#;
        file.write_all(json.as_bytes()).unwrap();

        let res = load_credentials_inner(
            Some(file.path().to_str().unwrap()),
            &PathBuf::from("/also/missing"),
            &PathBuf::from("/still/missing"),
        )
        .await
        .unwrap();

        match res {
            Credential::ServiceAccount(key) => {
                assert_eq!(key.client_email, "test@test.iam.gserviceaccount.com");
            }
            _ => panic!("Expected ServiceAccount"),
        }
    }

    #[tokio::test]
    async fn test_load_credentials_default_path_authorized_user() {
        let mut file = NamedTempFile::new().unwrap();
        let json = r#"{
            "client_id": "default_id",
            "client_secret": "default_secret",
            "refresh_token": "default_refresh",
            "type": "authorized_user"
        }"#;
        file.write_all(json.as_bytes()).unwrap();

        let res = load_credentials_inner(None, &PathBuf::from("/also/missing"), file.path())
            .await
            .unwrap();

        match res {
            Credential::AuthorizedUser(secret) => {
                assert_eq!(secret.client_id, "default_id");
            }
            _ => panic!("Expected AuthorizedUser"),
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_get_token_from_env_var() {
        let _token_guard = EnvVarGuard::set("GOOGLE_WORKSPACE_CLI_TOKEN", "my-test-token");

        let result = get_token(&["https://www.googleapis.com/auth/drive"]).await;

        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "my-test-token");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_scoped_token_provider_uses_get_token() {
        let _token_guard = EnvVarGuard::set("GOOGLE_WORKSPACE_CLI_TOKEN", "provider-token");
        let provider = token_provider(&["https://www.googleapis.com/auth/drive"]);

        let first = provider.access_token().await.unwrap();
        let second = provider.access_token().await.unwrap();

        assert_eq!(first, "provider-token");
        assert_eq!(second, "provider-token");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_encrypted_file() {
        // Simulate an encrypted credentials file
        let json = r#"{
            "client_id": "enc_test_id",
            "client_secret": "enc_test_secret",
            "refresh_token": "enc_test_refresh",
            "type": "authorized_user"
        }"#;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let enc_path = dir.join("credentials.enc");

        credential_store::write_test_credentials(&enc_path, json.as_bytes());

        let res = load_credentials_inner(None, &enc_path, &PathBuf::from("/does/not/exist"))
            .await
            .unwrap();

        match res {
            Credential::AuthorizedUser(secret) => {
                assert_eq!(secret.client_id, "enc_test_id");
                assert_eq!(secret.client_secret, "enc_test_secret");
                assert_eq!(secret.refresh_token, "enc_test_refresh");
            }
            _ => panic!("Expected AuthorizedUser from encrypted credentials"),
        }
    }

    #[tokio::test]
    async fn test_load_credentials_encrypted_takes_priority_over_default() {
        // Encrypted credentials should be loaded before the default plaintext path
        let enc_json = r#"{
            "client_id": "encrypted_id",
            "client_secret": "encrypted_secret",
            "refresh_token": "encrypted_refresh",
            "type": "authorized_user"
        }"#;
        let plain_json = r#"{
            "client_id": "plaintext_id",
            "client_secret": "plaintext_secret",
            "refresh_token": "plaintext_refresh",
            "type": "authorized_user"
        }"#;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let enc_path = dir.join("credentials.enc");
        let plain_path = dir.join("credentials.json");

        credential_store::write_test_credentials(&enc_path, enc_json.as_bytes());
        std::fs::write(&plain_path, plain_json).unwrap();

        let res = load_credentials_inner(None, &enc_path, &plain_path)
            .await
            .unwrap();

        match res {
            Credential::AuthorizedUser(secret) => {
                assert_eq!(
                    secret.client_id, "encrypted_id",
                    "Encrypted credentials should take priority over plaintext"
                );
            }
            _ => panic!("Expected AuthorizedUser"),
        }
    }

    const FALLBACK: &str = r#"{
        "client_id": "fallback_id",
        "client_secret": "fallback_secret",
        "refresh_token": "fallback_refresh",
        "type": "authorized_user"
    }"#;

    async fn assert_encrypted_error(enc: &std::path::Path, plain: &std::path::Path) {
        let result = load_credentials_inner(None, enc, plain).await;
        let Err(err) = result else {
            panic!("must not use fallback credentials")
        };
        let message = format!("{err:#}");
        assert!(message.contains("encrypted credentials"));
        assert!(message.contains("key"));
        assert!(!message.contains("logout"));
        assert!(!message.contains("No credentials found"));
        assert!(!message.contains("private-marker"));
        assert!(!message.contains(&enc.display().to_string()));
        assert_eq!(err.chain().count(), 1);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_corrupt_encrypted_preserves_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let _home = EnvVarGuard::set("HOME", &dir);
        let _adc = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");
        let enc = dir.join("credentials.enc");
        let plain = dir.join("credentials.json");
        let key = dir.join(".encryption_key");
        credential_store::write_test_credentials(&enc, FALLBACK.as_bytes());
        let original_key = std::fs::read(&key).unwrap();
        let mut data = std::fs::read(&enc).unwrap();
        data[12] ^= 1;
        std::fs::write(&enc, &data).unwrap();
        let user_cache = dir.join("token_cache.json");
        let service_cache = dir.join("sa_token_cache.json");
        std::fs::write(&user_cache, b"user cache").unwrap();
        std::fs::write(&service_cache, b"service cache").unwrap();

        assert_encrypted_error(&enc, &plain).await;
        assert_eq!(std::fs::read(&key).unwrap(), original_key);
        std::fs::write(&key, b"invalid key").unwrap();
        assert_encrypted_error(&enc, &plain).await;
        assert_eq!(std::fs::read(&key).unwrap(), b"invalid key");
        std::fs::remove_file(&key).unwrap();
        assert_encrypted_error(&enc, &plain).await;
        assert!(!key.exists());
        assert_eq!(std::fs::read(&enc).unwrap(), data);
        assert_eq!(std::fs::read(&user_cache).unwrap(), b"user cache");
        assert_eq!(std::fs::read(&service_cache).unwrap(), b"service cache");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_corrupt_encrypted_blocks_fallbacks() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let _home = EnvVarGuard::set("HOME", &dir);
        let _adc = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");
        let enc = dir.join("credentials.enc");
        let plain = dir.join("credentials.json");
        std::fs::write(&enc, b"bad").unwrap();
        std::fs::write(&plain, FALLBACK).unwrap();
        assert_encrypted_error(&enc, &plain).await;
        let explicit = load_credentials_inner(plain.to_str(), &enc, &plain)
            .await
            .unwrap();
        assert!(
            matches!(explicit, Credential::AuthorizedUser(user) if user.client_id == "fallback_id")
        );
        let missing = dir.join("missing.json");
        {
            let _adc = EnvVarGuard::set("GOOGLE_APPLICATION_CREDENTIALS", &plain);
            assert_encrypted_error(&enc, &missing).await;
        }
        #[cfg(unix)]
        {
            let adc = adc_well_known_path().unwrap();
            assert!(adc.starts_with(&dir));
            std::fs::create_dir_all(adc.parent().unwrap()).unwrap();
            std::fs::write(&adc, FALLBACK).unwrap();
            assert_encrypted_error(&enc, &missing).await;
            std::fs::remove_file(&enc).unwrap();
            assert!(load_credentials_inner(None, &enc, &missing).await.is_ok());
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_unreadable_encrypted_entry() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let plain = dir.join("credentials.json");
        let enc = dir.join("credentials.enc");
        std::fs::write(&plain, FALLBACK).unwrap();
        std::fs::create_dir(&enc).unwrap();
        assert_encrypted_error(&enc, &plain).await;
        #[cfg(unix)]
        {
            // A regular file as parent makes inspection fail with ENOTDIR.
            assert_encrypted_error(&plain.join("credentials.enc"), &plain).await;
            let link = dir.join("broken");
            std::os::unix::fs::symlink(dir.join("missing"), &link).unwrap();
            assert_encrypted_error(&link, &plain).await;
            assert!(link.is_symlink());
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_load_credentials_invalid_encrypted_content() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let enc = dir.join("credentials.enc");
        let plain = dir.join("credentials.json");
        std::fs::write(&plain, FALLBACK).unwrap();
        for content in [
            b"\xff".as_slice(),
            b"private-marker",
            br#"{"client_id":"private-marker"}"#,
        ] {
            credential_store::write_test_credentials(&enc, content);
            let data = std::fs::read(&enc).unwrap();
            assert_encrypted_error(&enc, &plain).await;
            assert_eq!(std::fs::read(&enc).unwrap(), data);
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_get_token_env_var_empty_falls_through() {
        // An empty token should not short-circuit — it should be ignored
        // and fall through to normal credential loading.
        // Isolate from host ADC so the well-known path doesn't match.
        let tmp = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set("HOME", tmp.path());
        let _adc_guard = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");
        let _token_guard = EnvVarGuard::set("GOOGLE_WORKSPACE_CLI_TOKEN", "");

        let result = load_credentials_inner(
            None,
            &PathBuf::from("/does/not/exist1"),
            &PathBuf::from("/does/not/exist2"),
        )
        .await;

        // Should fall through to normal credential loading, which fails
        // because we pointed at non-existent paths
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("No credentials found"));
    }

    #[test]
    #[serial_test::serial]
    fn test_get_quota_project_priority_env_var() {
        let _env_guard = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "priority-env");
        let _adc_guard = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");
        let _config_guard = EnvVarGuard::remove("GOOGLE_WORKSPACE_CLI_CONFIG_DIR");
        let _home_guard = EnvVarGuard::set("HOME", "/missing/home");

        assert_eq!(get_quota_project(), Some("priority-env".to_string()));
    }

    #[test]
    #[serial_test::serial]
    fn test_get_quota_project_priority_config() {
        let tmp = tempfile::tempdir().unwrap();
        let _config_guard = EnvVarGuard::set(
            "GOOGLE_WORKSPACE_CLI_CONFIG_DIR",
            tmp.path().to_str().unwrap(),
        );
        let _env_guard = EnvVarGuard::remove("GOOGLE_WORKSPACE_PROJECT_ID");
        let _adc_guard = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");
        let _home_guard = EnvVarGuard::set("HOME", "/missing/home");

        // Save a client config with a project ID
        crate::oauth_config::save_client_config("id", "secret", "config-project").unwrap();

        assert_eq!(get_quota_project(), Some("config-project".to_string()));
    }

    #[test]
    #[serial_test::serial]
    fn test_get_quota_project_priority_adc_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let adc_dir = tmp.path().join(".config").join("gcloud");
        std::fs::create_dir_all(&adc_dir).unwrap();
        std::fs::write(
            adc_dir.join("application_default_credentials.json"),
            r#"{"quota_project_id": "adc-project"}"#,
        )
        .unwrap();

        let _home_guard = EnvVarGuard::set("HOME", tmp.path());
        let _env_guard = EnvVarGuard::remove("GOOGLE_WORKSPACE_PROJECT_ID");
        let _config_guard = EnvVarGuard::remove("GOOGLE_WORKSPACE_CLI_CONFIG_DIR");
        let _adc_guard = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");

        assert_eq!(get_quota_project(), Some("adc-project".to_string()));
    }

    #[test]
    #[serial_test::serial]
    fn test_get_quota_project_reads_adc() {
        let tmp = tempfile::tempdir().unwrap();
        let adc_dir = tmp.path().join(".config").join("gcloud");
        std::fs::create_dir_all(&adc_dir).unwrap();
        std::fs::write(
            adc_dir.join("application_default_credentials.json"),
            r#"{"quota_project_id": "my-project-123"}"#,
        )
        .unwrap();

        let _home_guard = EnvVarGuard::set("HOME", tmp.path());
        let _adc_guard = EnvVarGuard::remove("GOOGLE_APPLICATION_CREDENTIALS");
        // Isolate from local environment
        let _env_guard = EnvVarGuard::remove("GOOGLE_WORKSPACE_PROJECT_ID");
        let _config_guard = EnvVarGuard::remove("GOOGLE_WORKSPACE_CLI_CONFIG_DIR");

        assert_eq!(get_quota_project(), Some("my-project-123".to_string()));
    }
}
