#!/bin/sh
# Gets images before a step uses them: image.sh [--platform <os/arch>] <image>...
# A registry refuses now and then, for seconds: each image is asked for five
# times over some two minutes, and from the second time also of Google's mirror
# of Docker Hub, if it is an official one, which has no registry in its name;
# what comes from there gets the image's own name. One that is here already for
# that platform, this machine's if none is said, is not asked for.
#
# What runs it says `docker run --pull never`: without it, `docker run` asks
# the registry by itself, once, for an image that this did not get.
set -eu
platform=
if [ "${1:-}" = --platform ]; then
  platform=$2
  shift 2
fi
[ $# -gt 0 ] || { echo "image.sh: say which image" >&2; exit 2; }
[ -n "$platform" ] || platform=$(docker version --format '{{.Server.Os}}/{{.Server.Arch}}')

# The time bounds one that neither gives nor refuses: what came of the image
# until then stays, and the next goes on from there.
pull() {
  timeout 300 docker pull --quiet --platform "$platform" "$1" > /dev/null && return
  [ $? != 124 ] || echo "image.sh: $1 did not come in five minutes" >&2
  return 1
}

get() {
  [ "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$1" 2> /dev/null)" = "$platform" ] && return
  case $1 in
    */*) mirror= ;;
    *) mirror=mirror.gcr.io/library/$1 ;;
  esac
  began=$(date +%s)
  for wait in 0 10 20 30 60; do
    # Refused each time, it ends in some two minutes; where nothing answers, in fifteen.
    [ $(($(date +%s) - began)) -lt 480 ] || break
    sleep $wait
    pull "$1" && return
    if [ $wait != 0 ] && [ -n "$mirror" ] && pull "$mirror"; then
      docker tag "$mirror" "$1"
      return
    fi
  done
  echo "image.sh: no image $1 for $platform: its registry did not give it${mirror:+, nor did $mirror}" >&2
  return 1
}

for image; do
  get "$image"
done
