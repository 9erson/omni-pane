#!/bin/bash
# Sign a PDF with real Keychain identities without touching yours.
#
# A temporary HOME gets its own Keychain search list holding one temporary
# keychain of self-signed identities. Nothing is added to the real search
# list, no trust setting changes and no prompt is shown.
# Needs PDFium: target/pdfium, or point OMNI_PDFIUM_PATH at a copy.
set -euo pipefail
cd "$(dirname "$0")/.."

test_name=pdf::signing::tests::keychain_identities_sign_the_open_pdf
binary=$(cargo test -p omni-pane --bin omni-pane --no-run 2>&1 |
  tee /dev/stderr | sed -n 's/.*Executable .*(\(.*\))$/\1/p' | tail -1)
[ -x "$binary" ]

sandbox=$(mktemp -d "${TMPDIR:-/tmp}/omni-keychain.XXXXXX")
keychain="$sandbox/test.keychain-db"
password=$(/usr/bin/openssl rand -hex 16)
real_list=$(security list-keychains -d user)
cleanup() {
  HOME="$sandbox/home" security delete-keychain "$keychain" 2>/dev/null || true
  [ "${KEEP_SANDBOX:-}" ] || rm -rf "$sandbox"
  [ "$(security list-keychains -d user)" = "$real_list" ] ||
    echo "WARNING: the Keychain search list changed" >&2
}
trap cleanup EXIT
mkdir -p "$sandbox/home/Library/Preferences"

in_sandbox() { HOME="$sandbox/home" "$@"; }
in_sandbox security create-keychain -p "$password" "$keychain"
in_sandbox security set-keychain-settings "$keychain"
in_sandbox security unlock-keychain -p "$password" "$keychain"
in_sandbox security list-keychains -d user -s "$keychain"

# The system LibreSSL writes PKCS#12 files that `security` can import.
identity() { # name, key generation arguments...
  local name=$1 base="$sandbox/$1"
  shift
  /usr/bin/openssl "$@" -out "$base.key" 2>/dev/null
  /usr/bin/openssl req -x509 -new -sha256 -key "$base.key" -days 2 \
    -subj "/CN=Omni KC $name" -out "$base.crt"
  /usr/bin/openssl pkcs12 -export -inkey "$base.key" -in "$base.crt" \
    -name "Omni KC $name" -passout "pass:$password" -out "$base.p12"
  in_sandbox security import "$base.p12" -k "$keychain" -P "$password" -A >/dev/null
}
identity RSA genrsa 2048
identity RSA1024 genrsa 1024
identity P256 ecparam -name prime256v1 -genkey -noout
identity P384 ecparam -name secp384r1 -genkey -noout
in_sandbox security set-key-partition-list -S apple-tool:,apple:,unsigned: \
  -s -k "$password" "$keychain" >/dev/null

HOME="$sandbox/home" OMNI_KEYCHAIN_SANDBOX="$sandbox" \
  "$binary" --ignored --exact "$test_name"
