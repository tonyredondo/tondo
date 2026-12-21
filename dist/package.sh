#!/bin/sh
# Builds the release `tondo` for this machine, on macOS signs and notarizes
# it when the environment gives the certificate (dist/sign-macos.sh),
# checks that it compiles and runs a program, and packs it as
# dist/tondo-<target>.tar.gz:
#
#   sh dist/package.sh <target>
#
# CI does it in three steps, as the build runs code of every dependency and
# only the signing may have the keys:
#
#   sh dist/package.sh <target> build
#   sh dist/sign-macos.sh dist/tondo-<target>/bin/tondo
#   sh dist/package.sh <target> pack
set -eu
target="$1"
step="${2:-all}"
name="tondo-$target"
case "$step" in
all | build | pack) ;;
*)
    echo "package.sh: \`$step\` is no step of it: give \`build\`, \`pack\` or none" >&2
    exit 2
    ;;
esac
# Only the signing has the keys here too.
without_keys() (
    unset MACOS_CERTIFICATE MACOS_CERTIFICATE_PASSWORD APPLE_API_KEY APPLE_API_KEY_ID APPLE_API_ISSUER
    "$@"
)
if [ "$step" != pack ]; then
    without_keys cargo build --release --locked -p tondo
    rm -rf "dist/$name" "dist/$name.tar.gz"
    mkdir -p "dist/$name/bin"
    cp target/release/tondo "dist/$name/bin/"
fi
if [ "$step" = all ] && [ "$(uname -s)" = Darwin ]; then
    sh dist/sign-macos.sh "dist/$name/bin/tondo"
fi
if [ "$step" != build ]; then
    cp dist/README.md "dist/$name/"
    printf 'import std.console\n\nconsole.println("hello from tondo")\n' > "dist/$name/hello.to"
    test "$(without_keys "dist/$name/bin/tondo" run "dist/$name/hello.to")" = "hello from tondo"
    rm "dist/$name/hello.to"
    tar -C dist -czf "dist/$name.tar.gz" "$name"
fi
