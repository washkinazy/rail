set positional-arguments

fedora := env("RAIL_FEDORA", "45")
cache_dir := "target/podman/" + fedora
build_dir := if env("GITHUB_ACTIONS", "") == "true" { "target" } else { cache_dir + "/build" }

build: (_container "cargo" "build" "--release" "--locked")

debug: (_container "cargo" "build" "--locked")

run *args: debug
    exec "./{{build_dir}}/debug/rail" "$@"

install: build
    #!/usr/bin/env bash
    set -euo pipefail
    bin_dir=${RAIL_BIN_DIR:-$HOME/.local/bin}
    unit_dir=${RAIL_UNIT_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user}
    install -d -- "$bin_dir" "$unit_dir"
    binary=$(mktemp -- "$bin_dir/.rail.XXXXXX")
    service=
    trap 'rm -f -- "$binary" "$service"' EXIT
    service=$(mktemp -- "$unit_dir/.rail.service.XXXXXX")
    install -m755 -- "{{build_dir}}/release/rail" "$binary"
    unit=$(<packaging/rail.service)
    if [[ "$bin_dir" != "$HOME/.local/bin" ]]; then
        # Pass custom paths as an argument so systemd accepts unusual filenames.
        IFS= read -r -d '' absolute_bin_dir < <(realpath -z -- "$bin_dir")
        executable=$absolute_bin_dir/rail
        executable=${executable//\\/\\\\}
        executable=${executable//\"/\\\"}
        executable=${executable//%/%%}
        executable=${executable//$'\n'/\\n}
        executable=${executable//$'\r'/\\r}
        exec_line="ExecStart=:/usr/bin/sh -c 'exec \"\$@\"' rail \"$executable\" daemon"
        unit=${unit/ExecStart=%h\/.local\/bin\/rail daemon/"$exec_line"}
    fi
    printf '%s\n' "$unit" > "$service"
    chmod -- 644 "$service"
    mv -fT -- "$binary" "$bin_dir/rail"
    mv -fT -- "$service" "$unit_dir/rail.service"

uninstall:
    rm -f -- "${RAIL_BIN_DIR:-$HOME/.local/bin}/rail" \
        "${RAIL_UNIT_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user}/rail.service"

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
    if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
        CARGO_TARGET_DIR="$PWD/{{build_dir}}" exec "$@"
    fi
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
