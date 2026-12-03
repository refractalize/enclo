#!/usr/bin/env bash
set -euo pipefail

PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${PROJECT_DIR}/target/release"
BIN_DIR="${HOME}/.local/bin"
PLATFORM="$(uname)"

if [[ $# -ne 0 ]]; then
    echo "Usage: $0 (installs prebuilt target/release binaries)" >&2
    exit 2
fi

BINARIES=(
    enclo
    enclo-secret-store-pass
    enclo-secret-store-aws-vault
    enclo-secret-store-github
    enclo-secret-store-codex
    enclo-secrets
    enclo-container-client
    enclo-web
    enclo-tunnel
    enclo-aws-credentials
)
LINUX_BINARIES=()
case "$PLATFORM" in
    Linux) ;;
    Darwin)
        BINARIES+=(enclo-secret-store-keychain enclo-secret-approve-macos)
        LINUX_BINARIES+=(enclo-container-client enclo-web enclo-tunnel enclo-aws-credentials)
        ;;
    *) echo "Unsupported host platform: $PLATFORM" >&2; exit 1 ;;
esac

# Validate all artifacts before changing any installed files.
ARTIFACTS=("${BINARIES[@]}")
for binary in "${LINUX_BINARIES[@]}"; do
    ARTIFACTS+=("linux/${binary}")
done
for binary in "${ARTIFACTS[@]}"; do
    if [[ ! -x "${TARGET_DIR}/${binary}" ]]; then
        echo "Missing release binary: ${TARGET_DIR}/${binary}" >&2
        echo "Run mise run build in your build environment first." >&2
        exit 1
    fi
done

mkdir -p "${BIN_DIR}"
for binary in "${BINARIES[@]}"; do
    install -m755 "${TARGET_DIR}/${binary}" "${BIN_DIR}/${binary}"
    echo "installed: ${BIN_DIR}/${binary}"
done

# The SSH backend starts supervisors on demand; no host daemon is installed.
if [[ "$PLATFORM" == "Darwin" ]]; then
    mkdir -p "${BIN_DIR}/linux"
    for binary in "${LINUX_BINARIES[@]}"; do
        install -m755 "${TARGET_DIR}/linux/${binary}" "${BIN_DIR}/linux/${binary}"
        echo "installed: ${BIN_DIR}/linux/${binary}"
    done
fi

echo "Installed SSH backend binaries. Existing legacy daemon registrations are not modified."
echo "See docs/migrate-ssh-profiles.md before upgrading an installation with an active legacy daemon."
