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

//! Resolve the leading profile selector once, before loading any configuration.
use crate::{error::GwsError, helpers::read::valid_account};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub(crate) struct Profile {
    pub dir: PathBuf,
    pub account: String,
    pub token: tokio::sync::OnceCell<String>,
}

static ACTIVE: OnceLock<Profile> = OnceLock::new();

pub(crate) fn active() -> Option<&'static Profile> {
    ACTIVE.get()
}

fn invalid() -> GwsError {
    GwsError::Validation("Unknown or unsafe profile. Use an exact profile directory name.".into())
}

fn resolve(home: &Path, name: &str) -> Result<Profile, GwsError> {
    if !home.is_absolute()
        || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(invalid());
    }
    let mut dir = home.to_owned();
    for component in [".config", "gws-fork", name] {
        dir.push(component);
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(invalid());
        }
    }
    // Case-insensitive filesystems may resolve an alias to an existing profile.
    let mut exact = false;
    for entry in fs::read_dir(dir.parent().unwrap()).map_err(|_| invalid())? {
        let entry = entry.map_err(|_| invalid())?;
        let filename = entry.file_name();
        let filename = filename.to_string_lossy();
        if filename.eq_ignore_ascii_case(name) {
            if filename != name || exact {
                return Err(invalid());
            }
            exact = true;
        }
    }
    if !exact {
        return Err(invalid());
    }
    for file in [
        "credentials.enc",
        "client_secret.json",
        ".encryption_key",
        "account_timezone",
    ] {
        match dir.join(file).symlink_metadata() {
            Ok(m) if m.is_file() => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(invalid()),
        }
    }
    match dir.join("cache").symlink_metadata() {
        Ok(m) if m.is_dir() => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        _ => return Err(invalid()),
    }
    let path = dir.join("account");
    let bad_account = || {
        GwsError::Validation(
            "Profile requires a regular account file with one email address.".into(),
        )
    };
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(bad_account());
    }
    let text = fs::read_to_string(path).map_err(|_| bad_account())?;
    let account = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if !valid_account(account) {
        return Err(bad_account());
    }
    if !crate::safety::enabled(&dir)? {
        return Err(GwsError::Validation(
            "Profile requires a standard safety-policy.".into(),
        ));
    }
    Ok(Profile {
        dir,
        account: account.into(),
        token: Default::default(),
    })
}

pub(crate) fn select(args: &mut Vec<String>) -> Result<(), GwsError> {
    let mut selectors = args
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, arg)| *arg == "--profile" || arg.starts_with("--profile="))
        // generate-skills accepts flag-shaped literal values for these options.
        .filter(|(i, _)| {
            !(args[1] == "generate-skills"
                && matches!(args[*i - 1].as_str(), "--output-dir" | "--filter"))
        });
    let Some((index, arg)) = selectors.next() else {
        if cfg!(feature = "require-profile")
            && !(args.len() == 2
                && (crate::is_help_flag(&args[1]) || crate::is_version_flag(&args[1])))
        {
            return Err(GwsError::Validation(
                "Start the command with --profile NAME.".into(),
            ));
        }
        return Ok(());
    };
    if index != 1 || selectors.next().is_some() {
        return Err(GwsError::Validation(
            "Specify --profile NAME exactly once before the command.".into(),
        ));
    }
    let (name, end) = match arg.strip_prefix("--profile=") {
        Some(name) => (name, 2),
        None => (args.get(2).ok_or_else(invalid)?.as_str(), 3),
    };
    for key in [
        "GOOGLE_WORKSPACE_CLI_CONFIG_DIR",
        "GOOGLE_WORKSPACE_CLI_TOKEN",
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_WORKSPACE_CLI_CLIENT_ID",
        "GOOGLE_WORKSPACE_CLI_CLIENT_SECRET",
    ] {
        if std::env::var_os(key).is_some() {
            return Err(GwsError::Validation(format!(
                "Unset {key} when using --profile."
            )));
        }
    }
    let profile = resolve(&dirs::home_dir().ok_or_else(invalid)?, name)?;
    ACTIVE.set(profile).map_err(|_| invalid())?;
    args.drain(1..end);
    Ok(())
}

pub(crate) fn account_arg(required: bool) -> clap::Arg {
    let arg = clap::Arg::new("account")
        .long("account")
        .value_name("EMAIL");
    match active() {
        Some(profile) => arg
            .default_value(profile.account.as_str())
            .hide_default_value(true),
        None => arg.required(required),
    }
}
