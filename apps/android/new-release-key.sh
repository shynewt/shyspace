#!/bin/sh
# Makes the release signing key at the path given, asking for its password, then writes its
# certificate's SHA-256 to release-cert.sha256. Runs in the build image (make release-keystore).
# Every release must be signed with this key, or phones refuse to update: back it up with its
# password before anything else.
set -eu
keystore=$1
[ ! -e "$keystore" ] || { echo "$keystore already exists; a second key would split the releases" >&2; exit 1; }
if [ -s release-cert.sha256 ]; then
    echo "releases already have a key (release-cert.sha256): restore it from your backup instead." >&2
    echo "A new key means no phone can update; delete release-cert.sha256 only to start over on purpose." >&2
    exit 1
fi

ask_hidden() {
    printf '%s' "$1" >&2
    [ ! -t 0 ] || stty -echo
    IFS= read -r answer
    [ ! -t 0 ] || { stty echo; echo >&2; }
    printf '%s' "$answer"
}
KEYSTORE_PASSWORD=$(ask_hidden "The key's password (at least 12 characters): ")
again=$(ask_hidden "Again: ")
[ "$KEYSTORE_PASSWORD" = "$again" ] || { echo "the two passwords differ" >&2; exit 1; }
[ "${#KEYSTORE_PASSWORD}" -ge 12 ] || { echo "the password is shorter than 12 characters" >&2; exit 1; }
export KEYSTORE_PASSWORD

keytool -genkeypair -keystore "$keystore" -storetype PKCS12 -storepass:env KEYSTORE_PASSWORD -alias shyspace \
    -keyalg RSA -keysize 4096 -validity 36500 -dname "CN=shyspace"
chmod 600 "$keystore"

fingerprint=$(keytool -list -v -keystore "$keystore" -storepass:env KEYSTORE_PASSWORD -alias shyspace \
    | sed -n 's/^[[:space:]]*SHA256: //p' | tr -d ':' | tr 'A-F' 'a-f')
[ "${#fingerprint}" -eq 64 ] || { echo "couldn't read the certificate's SHA-256" >&2; exit 1; }
echo "$fingerprint" > release-cert.sha256
echo "The certificate's SHA-256, now in apps/android/release-cert.sha256 (commit it): $fingerprint"
