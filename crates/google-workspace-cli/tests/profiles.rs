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

// Windows resolves the real home via SHGetKnownFolderPath even with HOME
// and USERPROFILE set. These subprocess checks require an isolated home.
#![cfg(unix)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn profile(home: &Path, name: &str) -> PathBuf {
    let dir = home.join(".config/gws-fork").join(name);
    fs::create_dir_all(dir.join("cache")).unwrap();
    fs::write(dir.join("account"), "reader@example.invalid\n").unwrap();
    fs::write(dir.join("safety-policy"), "standard\n").unwrap();
    for (service, version) in [("tasks", "v1"), ("calendar", "v3")] {
        fs::write(dir.join(format!("cache/{service}_{version}.json")),
            serde_json::json!({"name":service,"version":version,"rootUrl":"http://127.0.0.1:0/","resources":{}}).to_string()).unwrap();
    }
    dir
}

fn cli(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_gws"));
    cmd.env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .args(args);
    cmd
}

fn run(cmd: &mut Command, success: bool) -> String {
    let output = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.success(), success, "{text}");
    assert!(!text.contains("reader@example.invalid"), "{text}");
    if success {
        String::from_utf8(output.stdout).unwrap()
    } else {
        text
    }
}

#[test]
fn profile_routes_helpers_and_refuses_overrides() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dir = profile(&home, "work");
    fs::write(
        home.join(".env"),
        "GOOGLE_WORKSPACE_CLI_TOKEN=synthetic\nGOOGLE_WORKSPACE_CLI_CONFIG_DIR=elsewhere",
    )
    .unwrap();
    let args = [
        "--profile=work",
        "tasks",
        "+open",
        "--dry-run",
        "--request-timeout-secs",
        "10",
    ];
    assert!(run(&mut cli(&home, &args), true).contains("dry_run"));
    assert!(run(
        &mut cli(&home, &["--profile", "work", "tasks", "+open", "--help"]),
        true
    )
    .contains("--account"));
    assert!(run(
        cli(&home, &args).args(["--account", "other@example.invalid"]),
        false
    )
    .contains("does not match"));
    for key in [
        "GOOGLE_WORKSPACE_CLI_TOKEN",
        "GOOGLE_WORKSPACE_CLI_CONFIG_DIR",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE",
        "GOOGLE_WORKSPACE_CLI_CLIENT_ID",
        "GOOGLE_WORKSPACE_CLI_CLIENT_SECRET",
    ] {
        assert!(run(cli(&home, &args).env(key, "synthetic"), false).contains(key));
    }
    fs::write(dir.join("credentials.json"), "{}").unwrap();
    fs::create_dir_all(home.join(".config/gcloud")).unwrap();
    fs::write(
        home.join(".config/gcloud/application_default_credentials.json"),
        "{}",
    )
    .unwrap();
    for (service, helper) in [("calendar", "+agenda"), ("tasks", "+open")] {
        let text = run(
            &mut cli(&home, &["--profile", "work", service, helper]),
            false,
        );
        assert!(text.contains("Cannot read credentials"), "{text}");
    }
    let status = run(
        &mut cli(&home, &["--profile", "work", "auth", "status"]),
        true,
    );
    assert!(status.contains("gws-fork/work/credentials.enc"), "{status}");
    assert!(status.contains(r#""storage": "none""#));
}

#[test]
fn rejects_unsafe_selection_and_incomplete_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dir = profile(&home, "work");
    for args in [
        &["--profile"][..],
        &["--profile="],
        &["--profile=WORK", "auth", "status"],
        &["--profile=unknown", "auth", "status"],
        &["--profile=../work", "auth", "status"],
        &["--profile=work", "auth", "--profile", "work", "status"],
        &["auth", "status", "--profile=work"],
    ] {
        assert!(run(&mut cli(&home, args), false).contains("profile"));
    }
    let args = ["--profile=work", "auth", "status"];
    for invalid in [
        "",
        "not-email",
        "a@b.invalid\nc@d.invalid",
        "a@b.invalid\n\n",
    ] {
        fs::write(dir.join("account"), invalid).unwrap();
        assert!(run(&mut cli(&home, &args), false).contains("account file"));
    }
    fs::write(dir.join("account"), "reader@example.invalid").unwrap();
    fs::remove_file(dir.join("safety-policy")).unwrap();
    assert!(run(
        &mut cli(
            &home,
            &["--profile=work", "workflow", "+calendar-apply", "--apply"]
        ),
        false
    )
    .contains("safety-policy"));
    fs::write(dir.join("safety-policy"), "disabled").unwrap();
    assert!(run(&mut cli(&home, &args), false).contains("safety-policy"));
}

#[test]
fn rejects_symlinked_profiles_and_bindings() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dir = profile(&home, "work");
    let root = dir.parent().unwrap();
    symlink(&dir, root.join("alias")).unwrap();
    assert!(run(
        &mut cli(&home, &["--profile=alias", "auth", "status"]),
        false
    )
    .contains("unsafe"));
    let args = ["--profile=work", "auth", "status"];
    fs::rename(dir.join("account"), dir.join("other")).unwrap();
    symlink(dir.join("other"), dir.join("account")).unwrap();
    assert!(run(&mut cli(&home, &args), false).contains("account file"));
    fs::rename(root, home.join("other")).unwrap();
    symlink(home.join("other"), root).unwrap();
    assert!(run(&mut cli(&home, &args), false).contains("unsafe"));
}

#[cfg(feature = "require-profile")]
#[test]
fn required_even_without_a_profile_root() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    for args in [
        &["auth", "status"][..],
        &["auth", "logout"],
        &["tasks", "+open"],
        &["--help", "auth"],
    ] {
        assert!(run(&mut cli(&home, args), false).contains("--profile NAME"));
    }
    for flag in ["--help", "--version", "-V", "-h", "version"] {
        run(&mut cli(&home, &[flag]), true);
    }
}

#[test]
fn status_and_logout_are_scoped_to_the_selected_profile() {
    use aes_gcm::{
        aead::{Aead, AeadCore, OsRng},
        Aes256Gcm, KeyInit,
    };
    use base64::{engine::general_purpose::STANDARD, Engine};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dir = profile(&home, "work");
    let other = profile(&home, "other");
    let key = Aes256Gcm::generate_key(&mut OsRng);
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let mut data = nonce.to_vec();
    data.extend(
        Aes256Gcm::new(&key)
            .encrypt(&nonce, br#"{"client_id":"probe"}"#.as_slice())
            .unwrap(),
    );
    fs::write(dir.join(".encryption_key"), STANDARD.encode(key)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            dir.join(".encryption_key"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    fs::write(dir.join("credentials.enc"), &data).unwrap();
    fs::write(other.join("credentials.enc"), "untouched").unwrap();
    let status = run(&mut cli(&home, &["--profile=work", "auth", "status"]), true);
    let report: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(report["encryption_valid"], true);
    assert_eq!(report["client_id"], "probe");
    assert_eq!(report["has_refresh_token"], false);
    assert_eq!(fs::read(dir.join("credentials.enc")).unwrap(), data);
    run(&mut cli(&home, &["--profile=work", "auth", "logout"]), true);
    assert!(!dir.join("credentials.enc").exists());
    assert_eq!(
        fs::read_to_string(other.join("credentials.enc")).unwrap(),
        "untouched"
    );
}

#[test]
fn raw_commands_do_not_use_adc_or_unverified_tokens() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dir = profile(&home, "work");
    let doc = serde_json::json!({"name":"drive","version":"v3","rootUrl":"http://127.0.0.1:0/",
        "resources":{"files":{"methods":{"list":{"id":"drive.files.list","httpMethod":"GET","path":"files"}}}}});
    fs::write(dir.join("cache/drive_v3.json"), doc.to_string()).unwrap();
    fs::write(home.join(".env"), "GOOGLE_WORKSPACE_CLI_TOKEN=synthetic").unwrap();
    let text = run(
        &mut cli(
            &home,
            &["--profile=work", "drive", "files", "list", "--dry-run"],
        ),
        false,
    );
    assert!(text.contains("Cannot read credentials"), "{text}");
}

#[test]
fn named_profile_requires_calendar_approval_before_authentication() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    profile(&home, "work");
    let args = [
        "--profile",
        "work",
        "workflow",
        "+calendar-apply",
        "--calendar-id",
        "primary",
        "--operations",
        r#"[{"op":"delete","id":"test1","target":"single","sendUpdates":"all"}]"#,
        "--non-interactive",
        "--apply",
    ];
    let error = run(&mut cli(&home, &args), false);
    assert!(
        error.contains("interactive approval for workflow +calendar-apply"),
        "{error}"
    );
}
