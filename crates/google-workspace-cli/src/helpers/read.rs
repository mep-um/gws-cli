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

//! Shared, invocation-scoped transport for Workspace reads.
use crate::{auth, client, error::GwsError};
use clap::ArgMatches;
use reqwest::{Client, RequestBuilder};
use serde_json::Value;
use std::future::Future;

pub(super) mod batch;

/// Choose the target by operation, independently of subscriber filters.
#[derive(Clone, Copy)]
pub(crate) enum Timing {
    Tasks,
    Workspace,
}

impl Timing {
    pub(crate) async fn timed<F: Future>(self, stage: &'static str, operation: F) -> F::Output {
        let start = std::time::Instant::now();
        let result = operation.await;
        self.log(stage, start.elapsed());
        result
    }

    pub(crate) fn log(self, stage: &'static str, elapsed: std::time::Duration) {
        match self {
            Self::Tasks => {
                tracing::debug!(target: "gws::tasks::timing", "tasks_timing stage={} elapsed_ms={}", stage, elapsed.as_millis())
            }
            Self::Workspace => {
                tracing::debug!(target: "gws::read::timing", "read_timing stage={} elapsed_ms={}", stage, elapsed.as_millis())
            }
        }
    }
}

pub(super) async fn timed<F: Future>(stage: &'static str, operation: F) -> F::Output {
    Timing::Workspace.timed(stage, operation).await
}

pub(super) const USERINFO: &str = "https://openidconnect.googleapis.com/v1/userinfo";
pub(super) const RATE_LIMITED: &str = "rate limited";
pub(super) const REJECTED: &str = "access token rejected";
pub(super) const TIMEOUT: &str = "request timed out";
pub(super) const MALFORMED: &str = "malformed response";

#[derive(Debug, thiserror::Error)]
#[error("Incomplete Workspace read")]
pub(super) struct IncompleteRead(pub(super) Value);

pub(crate) fn incomplete_report(error: &GwsError) -> Option<(&Value, i32)> {
    let GwsError::Other(cause) = error else {
        return None;
    };
    cause
        .downcast_ref::<IncompleteRead>()
        .map(|report| (&report.0, GwsError::EXIT_CODE_API))
}

pub(crate) fn request_timeout(args: &ArgMatches) -> Option<std::time::Duration> {
    args.get_one::<u32>("request-timeout-secs")
        .map(|&seconds| std::time::Duration::from_secs(seconds.into()))
}

pub(super) fn read_client(timeout: Option<std::time::Duration>) -> Result<Client, GwsError> {
    let mut builder = client::client_builder().redirect(reqwest::redirect::Policy::none());
    if let Some(limit) = timeout {
        builder = builder.timeout(limit);
    }
    builder.build().map_err(|_| {
        GwsError::Auth("Workspace read blocked. Cannot initialize HTTP client.".into())
    })
}

pub(crate) fn valid_account(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b))
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub(super) type Response = Result<Value, &'static str>;

// Tests inspect the actual request builders, without configurable endpoint overrides.
pub(super) trait Transport: Sync {
    fn send(&self, request: RequestBuilder, retry: bool) -> impl Future<Output = Response> + Send;
    fn batch(&self, request: RequestBuilder) -> impl Future<Output = batch::Envelope> + Send;
}

pub(super) struct Google;

impl Transport for Google {
    async fn batch(&self, request: RequestBuilder) -> batch::Envelope {
        // One send here. The reader owns the shared envelope and part budget.
        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                batch::Failure::Retry(TIMEOUT, None)
            } else if e.is_connect() {
                batch::Failure::Retry("request failed", None)
            } else {
                batch::Failure::Stop("request failed")
            }
        })?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            return Err(batch::Failure::Retry("batch rate limited", after));
        }
        batch::check_envelope_status(response.status().as_u16())?;
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .ok_or(MALFORMED)?
            .to_owned();
        Ok((
            content_type,
            response
                .bytes()
                .await
                .map_err(|e| if e.is_timeout() { TIMEOUT } else { MALFORMED })?
                .to_vec(),
        ))
    }

    async fn send(&self, request: RequestBuilder, retry: bool) -> Response {
        let response = if retry {
            // A malformed authorization header can leave an unusable builder.
            let request = request.try_clone().ok_or("invalid request")?;
            client::send_with_retry(|| request.try_clone().expect("cloneable GET")).await
        } else {
            request.send().await
        }
        .map_err(|e| {
            if e.is_timeout() {
                "request timed out"
            } else {
                "request failed"
            }
        })?;
        check_status(response.status().as_u16())?;
        response.json().await.map_err(|e| {
            if e.is_timeout() {
                "request timed out"
            } else {
                MALFORMED
            }
        })
    }
}

pub(super) fn check_status(status: u16) -> Result<(), &'static str> {
    match status {
        200 => Ok(()),
        401 => Err(REJECTED),
        403 => Err("access denied"),
        404 => Err("resource not found"),
        410 => Err("resource gone"),
        429 => Err(RATE_LIMITED),
        500..=599 => Err("service unavailable"),
        _ => Err("unexpected HTTP status"),
    }
}

pub(super) async fn verified_token(
    client: &Client,
    transport: &impl Transport,
    account: &str,
    non_interactive: bool,
) -> Result<String, GwsError> {
    verified_token_with_timing(
        client,
        transport,
        account,
        non_interactive,
        Timing::Workspace,
    )
    .await
}

pub(super) async fn verified_token_with_timing(
    client: &Client,
    transport: &impl Transport,
    account: &str,
    non_interactive: bool,
    timing: Timing,
) -> Result<String, GwsError> {
    if !valid_account(account) {
        return Err(GwsError::Validation(
            "Provide a valid --account email.".into(),
        ));
    }
    let acquire = || acquire_verified_token(client, transport, account, non_interactive, timing);
    if let Some(profile) = crate::profile::active() {
        if !account.eq_ignore_ascii_case(&profile.account) {
            return Err(GwsError::Auth(
                "Account does not match the selected profile.".into(),
            ));
        }
        return profile.token.get_or_try_init(acquire).await.cloned();
    }
    acquire().await
}

async fn acquire_verified_token(
    client: &Client,
    transport: &impl Transport,
    account: &str,
    non_interactive: bool,
    timing: Timing,
) -> Result<String, GwsError> {
    let token = auth::read_only_token(client, non_interactive, timing, |request| async {
        transport.send(request, false).await
    })
    .await?;
    verify_identity(client, transport, account, &token, timing).await?;
    Ok(token)
}

// Long-running subscriptions must be able to refresh beyond the first token's lifetime.
pub(crate) async fn renew_profile_token(
    profile: &crate::profile::Profile,
) -> Result<String, GwsError> {
    acquire_verified_token(
        &read_client(None)?,
        &Google,
        &profile.account,
        false,
        Timing::Workspace,
    )
    .await
}

pub(crate) async fn profile_token(account: &str) -> Result<String, GwsError> {
    verified_token(&read_client(None)?, &Google, account, false).await
}

pub(crate) async fn verify_login(token: &str, account: &str) -> Result<(), GwsError> {
    verify_identity(
        &read_client(None)?,
        &Google,
        account,
        token,
        Timing::Workspace,
    )
    .await
}

async fn verify_identity(
    client: &Client,
    transport: &impl Transport,
    account: &str,
    token: &str,
    timing: Timing,
) -> Result<(), GwsError> {
    if !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(GwsError::Auth(
            "Workspace read blocked. Invalid access token.".into(),
        ));
    }
    let identity = timing
        .timed(
            "userinfo",
            transport.send(client.get(USERINFO).bearer_auth(token), true),
        )
        .await
        .map_err(|reason| {
            GwsError::Auth(
            match reason {
                REJECTED => {
                    "Workspace read blocked. UserInfo rejected the access token. Check the sign-in."
                }
                "request failed" | "request timed out" | "service unavailable" | RATE_LIMITED => {
                    "Workspace read blocked. UserInfo unavailable. Check connectivity and retry."
                }
                _ => "Workspace read blocked. Cannot verify identity. Check the email scope.",
            }
            .into(),
        )
        })?;
    let Some(email) = identity["email"]
        .as_str()
        .filter(|email| valid_account(email) && identity["email_verified"] == true)
    else {
        return Err(GwsError::Auth(
            "Workspace read blocked. Verified email missing. Check the email scope.".into(),
        ));
    };
    if !email.eq_ignore_ascii_case(account) {
        return Err(GwsError::Auth(
            "Workspace read blocked. Verified email does not match --account.".into(),
        ));
    }
    Ok(())
}

pub(super) struct Session<'a, T> {
    pub(super) client: &'a Client,
    transport: &'a T,
    token: &'a str,
    quota_project: Option<&'a str>,
    pub(super) stop_reason: Option<&'static str>,
    pub(super) batch_error: Option<&'static str>,
}

impl<T: Transport> Session<'_, T> {
    pub(super) fn new<'a>(
        client: &'a Client,
        transport: &'a T,
        token: &'a str,
        quota_project: Option<&'a str>,
    ) -> Session<'a, T> {
        Session {
            client,
            transport,
            token,
            quota_project,
            stop_reason: None,
            batch_error: None,
        }
    }

    /// A rejected token must stop subsequent reads, including other services.
    pub(super) async fn get(&mut self, request: RequestBuilder) -> Response {
        if let Some(reason) = self.stop_reason {
            return Err(reason);
        }
        let response = self.transport.send(self.authorize(request), true).await;
        if matches!(response, Err(REJECTED)) {
            self.stop_reason = Some(REJECTED);
        }
        response
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        let mut request = request.bearer_auth(self.token);
        if let Some(project) = self.quota_project {
            request = request.header("x-goog-user-project", project);
        }
        request
    }
}
