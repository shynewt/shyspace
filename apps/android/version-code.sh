#!/bin/sh
# Prints the Android versionCode for an app version: 0.1.6, or 0.1.6-2 for its second
# pre-release. Android installs an update only over a lower code, so each later version must
# get a larger one: MAJOR·1000000 + MINOR·10000 + PATCH·100, plus the pre-release number,
# or 99 for the release itself. Refuses what it can't order that way.
set -eu
version=${1:-}
case $version in
    *[!0-9.-]* | "" | -* | *--* | *-*-*) echo "can't make a version code from '$version'" >&2; exit 1 ;;
esac
release=${version%%-*}
prerelease=99
[ "$release" = "$version" ] || prerelease=${version#*-}
old_ifs=$IFS
IFS=.
set -- $release
IFS=$old_ifs
[ $# -eq 3 ] && [ -n "$1" ] && [ -n "$2" ] && [ -n "$3" ] && [ -n "$prerelease" ] \
    || { echo "'$version' isn't MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-N" >&2; exit 1; }
major=$1 minor=$2 patch=$3
[ "$minor" -lt 100 ] && [ "$patch" -lt 100 ] && [ "$prerelease" -ge 1 ] && [ "$prerelease" -le 99 ] \
    && { [ "$prerelease" -lt 99 ] || [ "$release" = "$version" ]; } && [ "$major" -lt 2100 ] \
    || { echo "'$version' is out of range: minor and patch below 100, pre-release 1 to 98, major below 2100" >&2; exit 1; }
echo $((major * 1000000 + minor * 10000 + patch * 100 + prerelease))
