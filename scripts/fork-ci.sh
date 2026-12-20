#!/usr/bin/env bash
# Run one offline CI command on a disposable GitHub-hosted runner.
set -euo pipefail

home=$(mktemp -d "${RUNNER_TEMP:?}/gws.XXXXXXXX")
trap 'rm -rf -- "$home"' EXIT
mkdir -p "$home/.config/gws" "$home/tmp"
command_env=(
  /usr/bin/env -i "PATH=$PATH" "HOME=$home" "TMPDIR=$home/tmp"
  "CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}" "RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}"
  "RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-stable}" CARGO_NET_OFFLINE=true
  "GOOGLE_WORKSPACE_CLI_CONFIG_DIR=$home/.config/gws"
)

case "$RUNNER_OS" in
  Linux)
    # Only configure loopback as root. Drop privileges before invoking Cargo.
    sudo /usr/bin/unshare --net /bin/sh -ec '
      /usr/sbin/ip link set lo up
      exec /usr/bin/setpriv --reuid="$SUDO_UID" --regid="$SUDO_GID" --clear-groups --no-new-privs "$@"
    ' sh "${command_env[@]}" "$@"
    ;;
  macOS)
    command_env+=(SSL_CERT_FILE=/etc/ssl/cert.pem)
    /usr/bin/sandbox-exec -p '
      (version 1)
      (allow default)
      (deny network-outbound (remote ip "*:*"))
      (allow network-outbound (remote ip "localhost:*"))
      (deny mach-lookup
        (global-name "com.apple.securityd")
        (global-name "com.apple.securityd.xpc")
        (global-name "com.apple.securityd.system")
        (global-name "com.apple.security.agent"))
    ' "${command_env[@]}" "$@"
    ;;
  *) echo "Unsupported runner OS" >&2; exit 1 ;;
esac
