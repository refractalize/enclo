#!/usr/bin/env bash
set -euo pipefail

PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${PROJECT_DIR}/target/release"
PREFIX="${HOME}/.local"
# Only enclo is a command; it finds the rest relative to itself.
BIN_DIR="${PREFIX}/bin"
LIBEXEC_DIR="${PREFIX}/libexec/enclo"
TARGETS_DIR="${PREFIX}/share/enclo/targets"
PLATFORM="$(uname)"

if [[ $# -ne 0 ]]; then
    echo "Usage: $0 (installs prebuilt target/release binaries)" >&2
    exit 2
fi

# Host helpers run by enclo and enclo-secrets.
HOST_HELPERS=(
    enclo-secret-store-pass
    enclo-secret-store-aws-vault
    enclo-secret-store-github
    enclo-secret-store-codex
    enclo-secrets
)
# Programs uploaded to SSH targets, installed per target triple.
TARGET_PROGRAMS=(enclo-container-client enclo-web enclo-tunnel enclo-aws-credentials)

# Map each target triple to the build directory that holds its programs.
declare -a TRIPLES=() TRIPLE_SOURCES=()
case "$PLATFORM" in
    Linux)
        # Native builds serve targets with this machine's architecture.
        TRIPLES+=("$(uname -m)-unknown-linux-gnu")
        TRIPLE_SOURCES+=("${TARGET_DIR}")
        ;;
    Darwin)
        HOST_HELPERS+=(enclo-secret-store-keychain enclo-secret-approve-macos)
        for dir in "${TARGET_DIR}"/targets/*-linux-*; do
            [[ -d "$dir" ]] || continue
            TRIPLES+=("$(basename "$dir")")
            TRIPLE_SOURCES+=("$dir")
        done
        if [[ ${#TRIPLES[@]} -eq 0 ]]; then
            echo "Missing Linux target builds in ${TARGET_DIR}/targets" >&2
            echo "Run mise run build in your build environment first." >&2
            exit 1
        fi
        ;;
    *) echo "Unsupported host platform: $PLATFORM" >&2; exit 1 ;;
esac

# Validate all artifacts before changing any installed files.
ARTIFACTS=("${TARGET_DIR}/enclo")
for helper in "${HOST_HELPERS[@]}"; do
    ARTIFACTS+=("${TARGET_DIR}/${helper}")
done
for i in "${!TRIPLES[@]}"; do
    for program in "${TARGET_PROGRAMS[@]}"; do
        ARTIFACTS+=("${TRIPLE_SOURCES[$i]}/${program}")
    done
done
for artifact in "${ARTIFACTS[@]}"; do
    if [[ ! -x "$artifact" ]]; then
        echo "Missing release binary: ${artifact}" >&2
        echo "Run mise run build in your build environment first." >&2
        exit 1
    fi
done

mkdir -p "${BIN_DIR}" "${LIBEXEC_DIR}"
for helper in "${HOST_HELPERS[@]}"; do
    install -m755 "${TARGET_DIR}/${helper}" "${LIBEXEC_DIR}/${helper}"
    echo "installed: ${LIBEXEC_DIR}/${helper}"
done
for i in "${!TRIPLES[@]}"; do
    dest="${TARGETS_DIR}/${TRIPLES[$i]}"
    mkdir -p "$dest"
    for program in "${TARGET_PROGRAMS[@]}"; do
        install -m755 "${TRIPLE_SOURCES[$i]}/${program}" "${dest}/${program}"
        echo "installed: ${dest}/${program}"
    done
done
# Install the command last so it never runs without its helpers.
install -m755 "${TARGET_DIR}/enclo" "${BIN_DIR}/enclo"
echo "installed: ${BIN_DIR}/enclo"

# The SSH backend starts supervisors on demand; no host daemon is installed.
echo "Installed SSH backend binaries. Existing legacy daemon registrations are not modified."
echo "See docs/migrate-ssh-profiles.md before upgrading an installation with an active legacy daemon."
