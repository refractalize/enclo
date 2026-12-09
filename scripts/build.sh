#!/usr/bin/env bash
set -euo pipefail

PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Keep artifacts at the path consumed by the host installer.
export CARGO_TARGET_DIR="${PROJECT_DIR}/target"
cargo build --release --workspace --manifest-path "${PROJECT_DIR}/Cargo.toml"

if [[ "$(uname)" == "Darwin" ]]; then
    echo "building enclo-secret-approve-macos..."
    swiftc -O \
        "${PROJECT_DIR}/enclo-secret-approve-macos/main.swift" \
        -framework AppKit \
        -framework LocalAuthentication \
        -o "${PROJECT_DIR}/target/release/enclo-secret-approve-macos"

    TARGETS_DIR="${PROJECT_DIR}/target/release/targets"
    mkdir -p "${TARGETS_DIR}"
    # Build Linux binaries natively inside a musl (Alpine) container.
    # rust:alpine is a musl-based image so cargo produces static binaries
    # without any cross-compilation toolchain setup. They are staged by target
    # triple; the architecture is the Podman machine's, as containers use it.
    # The memory cap keeps the build from exhausting the shared machine.
    echo "building Linux binaries..."
    podman run --rm --memory 4g \
        --volume "${PROJECT_DIR}:/workspace:z" \
        --volume "enclo-linux-build-cache:/root/.cargo/registry" \
        --volume "${TARGETS_DIR}:/output:z" \
        --workdir /workspace \
        docker.io/library/rust:alpine \
        sh -c 'CARGO_TARGET_DIR=/tmp/build cargo build --release \
                   -p enclo-container-client \
                   -p enclo-aws-credentials && \
               out="/output/$(uname -m)-unknown-linux-musl" && \
               for bin in enclo-container-client enclo-web enclo-tunnel enclo-aws-credentials; do \
                   install -Dm755 "/tmp/build/release/${bin}" "${out}/${bin}" || exit 1; \
               done'

fi
