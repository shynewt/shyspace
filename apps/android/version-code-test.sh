#!/bin/sh
# Checks version-code.sh: each later version gets a larger code, and versions it can't order fail.
set -eu
cd "$(dirname "$0")"
failures=0

expect_code() {
    actual=$(./version-code.sh "$1" 2>&1) || actual="failed: $actual"
    [ "$actual" = "$2" ] || { echo "$1: expected $2, got $actual"; failures=$((failures + 1)); }
}

expect_refused() {
    if ./version-code.sh "$1" >/dev/null 2>&1; then
        echo "$1: expected a refusal"
        failures=$((failures + 1))
    fi
}

expect_code 0.1.6 10699
expect_code 0.1.6-1 10601
expect_code 0.1.6-98 10698
expect_code 0.2.0 20099
expect_code 1.0.0 1000099
expect_code 12.34.56 12345699
# Each in order: a pre-release comes before its release, which comes before the next patch.
previous=0
for version in 0.1.5 0.1.6-1 0.1.6-2 0.1.6 0.1.7-1 0.1.7 0.2.0-1 0.2.0 1.0.0; do
    code=$(./version-code.sh "$version")
    [ "$code" -gt "$previous" ] || { echo "$version ($code) isn't above the version before it ($previous)"; failures=$((failures + 1)); }
    previous=$code
done
expect_refused ""
expect_refused v0.1.6
expect_refused 0.1
expect_refused 0.100.0
expect_refused 0.1.100
expect_refused 0.1.6-0
expect_refused 0.1.6-99
expect_refused 0.1.6-beta
expect_refused 2100.0.0

[ "$failures" -eq 0 ] || { echo "$failures version-code checks failed"; exit 1; }
echo "version-code: all checks pass"
