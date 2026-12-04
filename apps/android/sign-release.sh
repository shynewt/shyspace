#!/bin/sh
# Signs the unsigned release APK with /keys/android-release.p12 as shyspace-VERSION-android.apk,
# beside a .sha256, and fails unless it's signed with the certificate in release-cert.sha256: a
# release signed with any other key couldn't update the phones. Runs in the build image
# (make sign-release). The password comes from ANDROID_KEYSTORE_PASSWORD when set, else apksigner
# asks for it.
set -eu
version=$1
build_tools=$2
outputs=app/build/outputs/apk/release
unsigned=$outputs/app-release-unsigned.apk
signed=$outputs/shyspace-$version-android.apk
# The signed APK takes its release name only once its certificate is checked.
unchecked=$outputs/unchecked-$version.apk
keystore=/keys/android-release.p12

expected=$(cat release-cert.sha256 2>/dev/null || true)
case $expected in
    "" | *[!0-9a-f]*) echo "release-cert.sha256 holds no certificate SHA-256: make the key first (make release-keystore)" >&2; exit 1 ;;
esac
[ "${#expected}" -eq 64 ] || { echo "release-cert.sha256 isn't a SHA-256 (64 hex digits)" >&2; exit 1; }
[ -r "$keystore" ] || { echo "no signing key at KEYSTORE" >&2; exit 1; }
[ -r "$unsigned" ] || { echo "no $unsigned: build it first (make release)" >&2; exit 1; }
trap 'rm -f "$unchecked"' EXIT
set --
[ -z "${ANDROID_KEYSTORE_PASSWORD:-}" ] || set -- --ks-pass env:ANDROID_KEYSTORE_PASSWORD

rm -f "$signed" "$signed.sha256"
# No v4 signature: it's a separate file only streamed installs over adb use.
"$build_tools/apksigner" sign --ks "$keystore" --ks-key-alias shyspace "$@" --v4-signing-enabled false \
    --out "$unchecked" "$unsigned"
"$build_tools/zipalign" -c -P 16 4 "$unchecked"

# One line per signer and signing scheme; all must name the one certificate.
actual=$("$build_tools/apksigner" verify --print-certs "$unchecked" \
    | sed -n 's/.*certificate SHA-256 digest: //p' | sort -u)
[ "$actual" = "$expected" ] \
    || { echo "signed with certificate $actual, but releases use $expected (release-cert.sha256)" >&2; exit 1; }
mv "$unchecked" "$signed"
(cd "$outputs" && sha256sum "${signed##*/}" > "${signed##*/}.sha256")
echo "$signed, signed with $actual"
