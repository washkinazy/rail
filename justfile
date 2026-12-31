set positional-arguments

fedora := env("RAIL_FEDORA", "45")
cache_dir := "target/podman/" + fedora
build_dir := cache_dir + "/build"

build: (_container "cargo" "build" "--release" "--locked")

install: build
    install -Dm755 "{{build_dir}}/release/rail" "${RAIL_BIN_DIR:-$HOME/.local/bin}/rail"

uninstall:
    rm -f -- "${RAIL_BIN_DIR:-$HOME/.local/bin}/rail"

test:
    just _container cargo test --workspace --locked
    just _container dbus-run-session -- cargo test --workspace --locked --offline tray::tests::notifier_changes_refresh_before_the_next_poll -- --exact --ignored

check: test
    #!/bin/sh
    just _container sh -ec '
        cargo fmt --all -- --check
        cargo clippy --workspace --all-targets --locked --offline -- -D warnings
        cargo build --workspace --locked --offline
        cargo doc --workspace --no-deps --locked --offline
    '

[private]
_container *args:
    #!/usr/bin/env bash
    set -euo pipefail
    fedora=${RAIL_FEDORA-45}
    case "$fedora" in
        45) pull=missing ;;
        rawhide) pull=newer ;;
        *) printf 'Unknown RAIL_FEDORA target %s. Use 45 or rawhide.\n' "$fedora" >&2; exit 2 ;;
    esac
    cache="$PWD/target/podman/$fedora"
    mkdir -p "$cache/cargo" "$cache/build"
    image=$(podman build --layers --quiet --pull="$pull" --build-arg "FEDORA_TAG=$fedora" \
        --tag "localhost/rail-dev:fedora$fedora" .)
    exec podman run --rm --userns=keep-id \
        --volume "$PWD:/workspace:ro,z" \
        --volume "$cache/cargo:/cargo:rw,z" \
        --volume "$cache/build:/build:rw,z" \
        --workdir /workspace \
        --env CARGO_HOME=/cargo \
        --env CARGO_TARGET_DIR=/build \
        "$image" "$@"
