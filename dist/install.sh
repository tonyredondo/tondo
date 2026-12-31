#!/bin/sh
# Installs `tondo` from this repository and sets it up for the coding
# agents and the editors of this machine: builds it, or without Rust
# downloads the latest verified canonical build of main that passed CI, puts
# it in a directory of programs, and runs `tondo setup`, which checks it,
# gives Claude Code and Codex the Tondo skill and `tondo mcp`, and installs
# the Tondo extension in VS Code, Cursor, VSCodium and Windsurf. Running it again
# updates all of it.
#
#   sh dist/install.sh [<bin dir>]
#
# The directory is by default Cargo's, ~/.cargo/bin, or without Rust
# ~/.local/bin.
set -eu
cd "$(dirname "$0")/.."
say() { printf 'tondo install: %s\n' "$*"; }
fail() {
    printf 'tondo install: %s\n' "$*" >&2
    exit 1
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if command -v cargo >/dev/null; then
    command -v cc >/dev/null || fail "a C compiler is missing, which Rust links tondo with: install gcc or clang (on macOS, xcode-select --install) and run this again"
    say "building tondo; the first build takes a few minutes"
    cargo build --release --locked -p tondo
    built=target/release/tondo
    bin="${1:-${CARGO_HOME:-$HOME/.cargo}/bin}"
elif command -v gh >/dev/null; then
    case "$(uname -s) $(uname -m)" in
    "Linux x86_64") target=x86_64-linux ;;
    "Linux aarch64" | "Linux arm64") target=aarch64-linux ;;
    "Darwin arm64") target=aarch64-macos ;;
    "Darwin x86_64") target=x86_64-macos ;;
    *) fail "tondo is not built for $(uname -s) on $(uname -m)" ;;
    esac
    case $target in
    # The builds for glibc need 2.34; those for musl run anywhere.
    *-linux)
        libc=$(ldd --version 2>&1 | head -1)
        case $libc in
        *[Mm][Uu][Ss][Ll]*) target=$target-musl ;;
        *)
            version=${libc##* }
            if [ "$(printf '%s\n2.34\n' "$version" | sort -V | head -1)" = 2.34 ]; then
                target=$target-gnu
            else
                say "glibc $version is older than 2.34: taking the build for musl"
                target=$target-musl
            fi
            ;;
        esac
        ;;
    esac
    repository=tonyredondo/tondo
    trusted=$(gh api -X GET "repos/$repository/actions/workflows/ci.yml/runs" \
        -f branch=main -f event=push -f status=success -f per_page=20 \
        --jq '.workflow_runs | map(select(.event == "push" and .head_branch == "main"
            and .head_repository.full_name == "tonyredondo/tondo" and .status == "completed"
            and .conclusion == "success")) | .[0] | select(. != null) | "\(.id) \(.head_sha)"') ||
        fail "gh cannot list the builds of tondo: sign in with \`gh auth login\` and run this again"
    case $trusted in
    *' '*) run=${trusted%% *}; commit=${trusted#* } ;;
    *) fail "gh found no successful canonical push to main: run this again after CI passes" ;;
    esac
    case $run in '' | *[!0-9]*) fail "gh returned an invalid build of tondo" ;; esac
    case $commit in '' | *[!0-9a-f]*) fail "gh returned an invalid commit for the build of tondo" ;; esac
    [ "${#commit}" = 40 ] || fail "gh returned an invalid commit for the build of tondo"
    say "downloading the latest verified build of main for $target"
    gh run download "$run" -R "$repository" -n "tondo-$target" -D "$work" ||
        fail "gh cannot download the build: sign in with \`gh auth login\` and run this again"
    artifact="$work/tondo-$target.tar.gz"
    [ -f "$artifact" ] || fail "the downloaded build has no pack for $target"
    if [ ! -f "$artifact.commit" ] || ! recorded=$(cat "$artifact.commit") || [ "$recorded" != "$commit" ]; then
        fail "the downloaded build is not bound to its source commit"
    fi
    if [ ! -f "$artifact.sha256" ] || ! expected=$(cat "$artifact.sha256"); then
        fail "the downloaded build has no SHA-256 digest"
    fi
    if command -v sha256sum >/dev/null; then
        actual=$(sha256sum "$artifact")
    elif command -v shasum >/dev/null; then
        actual=$(shasum -a 256 "$artifact")
    else
        fail "SHA-256 verification needs sha256sum or shasum"
    fi
    actual=${actual%% *}
    [ "$actual" = "$expected" ] || fail "the downloaded build does not match its SHA-256 digest"
    tar -xzf "$artifact" -C "$work"
    built="$work/tondo-$target/bin/tondo"
    bin="${1:-$HOME/.local/bin}"
else
    fail "tondo needs Rust to be built, from rustup (https://rustup.rs), or GitHub's gh (https://cli.github.com) to download a build: install either, open a new shell and run this again"
fi
mkdir -p "$bin"
# Replaced whole, so that a `tondo mcp` running from it goes on.
cp "$built" "$bin/tondo.new"
mv "$bin/tondo.new" "$bin/tondo"
tondo="$bin/tondo"
say "installed $tondo"
# The editors' extension: `tondo setup` downloads CI's with gh; without
# gh, npm makes it from this checkout.
if ! command -v gh >/dev/null && command -v npm >/dev/null; then
    say "making the VS Code extension with npm"
    if (cd editors/vscode && npm ci --silent && npm run -s package -- -o "$work/tondo.vsix") >"$work/npm.log" 2>&1; then
        "$tondo" setup --vsix "$work/tondo.vsix"
        exit
    fi
    tail -n 5 "$work/npm.log" >&2
    say "npm cannot make the VS Code extension; tondo setup says how to get it"
fi
"$tondo" setup
