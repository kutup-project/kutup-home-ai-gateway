#!/bin/sh
# Builds kutup-ai-gateway in Docker and puts what an installation needs into OUT_DIR:
#
#   kutup-ai-gateway            the gateway, statically linked (musl), for this machine's architecture
#   web/                        the admin UI
#   config.example.toml         the example configuration
#   kutup-ai-gateway.service    the systemd unit
#   LICENSE, THIRD-PARTY-LICENSES.txt, README.md
#
# Usage: scripts/build-dist.sh SOURCE_DIR OUT_DIR
# Needs only Docker: the Dockerfile's dist stage builds it, from the same layers as the image.
# The release workflow and install.sh both build this way. BUILD_FLAGS: more flags for
# docker build (the release workflow's layer cache).
set -eu

src=$(cd "$1" && pwd)
out=$2

mkdir -p "$out"
rm -rf "$out/web"
# shellcheck disable=SC2086 # BUILD_FLAGS is a list of flags
DOCKER_BUILDKIT=1 docker build ${BUILD_FLAGS:-} --target dist --output "type=local,dest=$out" "$src"
"$out/kutup-ai-gateway" --version
