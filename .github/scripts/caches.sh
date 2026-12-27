#!/bin/sh
# The caches of cargo's builds that main keeps for every branch, and what
# fills each. Alone it lists them, each key with the system it is built on:
# tested.sh names from here those that main lacks. With a key it builds what
# the job that keeps that cache builds, and runs no test, for the job
# `caches` of ci.yml.
set -eu
case ${1:-} in
'')
    echo "test-x86_64-linux-gnu ubuntu-22.04
test-aarch64-linux-gnu ubuntu-22.04-arm
test-x86_64-macos macos-15-intel
test-aarch64-macos macos-latest
musl-x86_64-linux-musl ubuntu-latest
musl-aarch64-linux-musl ubuntu-24.04-arm
one-core ubuntu-latest"
    ;;
test-*)
    # The Nightly runs Intel's clippy.
    [ "$1" = test-x86_64-macos ] || cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace --no-run
    ;;
musl-*)
    mkdir -p ~/.cargo/registry ~/.cargo/git
    "$(dirname "$0")/image.sh" rust:alpine
    docker run --rm --pull never -v "$PWD:/work" -w /work -e CARGO_INCREMENTAL=0 \
        -v "$HOME/.cargo/registry:/usr/local/cargo/registry" -v "$HOME/.cargo/git:/usr/local/cargo/git" \
        rust:alpine sh -c "apk add --no-cache musl-dev zlib-dev zlib-static git curl tar &&
            (rustup show active-toolchain || rustup toolchain install) && cargo test --workspace --no-run"
    # What the container wrote as root, for the cache to clean and keep.
    sudo chown -R "$(id -u):$(id -g)" target ~/.cargo
    ;;
one-core)
    cargo test -p tondo --test observe --test mcp --test live --test runbooks --no-run
    ;;
*)
    echo "caches.sh: no job keeps a cache \`$1\`" >&2
    exit 2
    ;;
esac
