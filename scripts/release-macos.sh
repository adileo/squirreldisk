#!/usr/bin/env bash
# Builds the macOS release files from the release binaries (release.yml):
#
#   SquirrelDisk-macOS.dmg             the download: signed, notarized, stapled
#   SquirrelDisk-macOS-app.zip         the same app, installed whole by the
#                                      in-app updater from 2.7.0 on
#   squirreldisk-<arch>-apple-darwin   the bare executables, signed: the in-app
#                                      updater of every version before 2.7.0
#                                      installs these, so keep publishing them
#
# Usage: scripts/release-macos.sh <universal binary> <aarch64 binary> <x86_64 binary>
#
# Signing takes the Developer ID certificate from MACOS_CERT_P12 (base64) and
# MACOS_CERT_PASSWORD, or SIGN_IDENTITY when it is already in a keychain.
# Notarization needs APPLE_API_KEY (the .p8), APPLE_API_KEY_ID and
# APPLE_API_ISSUER. Without them the app is signed ad hoc and not notarized,
# as before 2.7.0, unless REQUIRE_SIGNING=true, which makes that an error.
set -euo pipefail

UNIVERSAL="$1" ARM="$2" INTEL="$3"
BUNDLE_ID=com.squirreldisk.app
TEAM_ID=36V573BD55
TMP="${RUNNER_TEMP:-$(mktemp -d)}"

rm -rf dist
scripts/bundle-macos.sh "$UNIVERSAL" dist >/dev/null
APP=dist/SquirrelDisk.app
cp "$ARM" squirreldisk-aarch64-apple-darwin
cp "$INTEL" squirreldisk-x86_64-apple-darwin
RAW=(squirreldisk-aarch64-apple-darwin squirreldisk-x86_64-apple-darwin)

# --- the signing identity --------------------------------------------------
if [ -z "${SIGN_IDENTITY:-}" ] && [ -n "${MACOS_CERT_P12:-}" ]; then
    KC="$TMP/squirreldisk-signing.keychain-db"
    KC_PASS="$(openssl rand -hex 24)"
    security create-keychain -p "$KC_PASS" "$KC"
    security set-keychain-settings -lut 21600 "$KC"
    security unlock-keychain -p "$KC_PASS" "$KC"
    printf '%s' "$MACOS_CERT_P12" | base64 --decode > "$TMP/cert.p12"
    security import "$TMP/cert.p12" -k "$KC" -P "$MACOS_CERT_PASSWORD" -T /usr/bin/codesign >/dev/null
    rm -f "$TMP/cert.p12"
    # Apple's intermediate, in case the runner lacks it
    curl -fsSL https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer -o "$TMP/DeveloperIDG2CA.cer"
    security import "$TMP/DeveloperIDG2CA.cer" -k "$KC" >/dev/null 2>&1 || true
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KC_PASS" "$KC" >/dev/null
    # shellcheck disable=SC2046
    security list-keychains -d user -s "$KC" $(security list-keychains -d user | tr -d '"')
    SIGN_IDENTITY="$(security find-identity -v -p codesigning "$KC" | awk -F'"' '/Developer ID Application/ {print $2; exit}')"
    if [ -z "$SIGN_IDENTITY" ]; then
        # say what the secret did hold (names and hashes only: nothing secret)
        echo "no Developer ID Application identity in MACOS_CERT_P12" >&2
        echo "identities found, valid or not:" >&2
        security find-identity -p codesigning "$KC" >&2 || true
        echo "certificates found:" >&2
        security find-certificate -a -Z "$KC" 2>/dev/null | grep -E 'SHA-1|"labl"' >&2 || true
        echo "private keys found: $(security dump-keychain "$KC" 2>/dev/null | grep -c 'class: 0x00000010' || true)" >&2
        exit 1
    fi
fi

if [ -z "${SIGN_IDENTITY:-}" ]; then
    if [ "${REQUIRE_SIGNING:-false}" = true ]; then
        echo "REQUIRE_SIGNING: the MACOS_CERT_P12 / MACOS_CERT_PASSWORD secrets are missing" >&2
        exit 1
    fi
    echo "::warning::no signing certificate: signing ad hoc, not notarizing"
    codesign --force --deep -s - "$APP"
    python3 -m venv "$TMP/venv" && "$TMP/venv/bin/pip" install --quiet dmgbuild
    "$TMP/venv/bin/dmgbuild" -s packaging/macos/dmg-settings.py -D app="$APP" SquirrelDisk SquirrelDisk-macOS.dmg
    exit 0
fi
echo "signing as: $SIGN_IDENTITY"

# --- sign --------------------------------------------------------------------
sign() { codesign --force --options runtime --timestamp -s "$SIGN_IDENTITY" "$@"; }
sign "$APP"
# the bare executables carry the bundle's identifier, so that permissions
# such as Full Disk Access match the app when an old updater installs them
sign --identifier "$BUNDLE_ID" "${RAW[@]}"

check() {
    local info
    codesign --verify --strict --verbose=1 "$1"
    info="$(codesign -dv "$1" 2>&1)"
    grep -qx "TeamIdentifier=$TEAM_ID" <<<"$info" || { echo "$1: wrong team" >&2; exit 1; }
    grep -qx "Identifier=$BUNDLE_ID" <<<"$info" || { echo "$1: wrong identifier" >&2; exit 1; }
    grep -q 'flags=.*runtime' <<<"$info" || { echo "$1: no hardened runtime" >&2; exit 1; }
}
codesign --verify --deep --strict "$APP"
check "$APP"
for f in "${RAW[@]}"; do check "$f"; done

# the signed executables still start (hardened runtime)
"$APP/Contents/MacOS/SquirrelDisk" --version
case "$(uname -m)" in arm64) ./squirreldisk-aarch64-apple-darwin --version ;; *) ./squirreldisk-x86_64-apple-darwin --version ;; esac

# --- notarize ----------------------------------------------------------------
if [ -z "${APPLE_API_KEY:-}" ]; then
    if [ "${REQUIRE_SIGNING:-false}" = true ]; then
        echo "REQUIRE_SIGNING: the APPLE_API_KEY / APPLE_API_KEY_ID / APPLE_API_ISSUER secrets are missing" >&2
        exit 1
    fi
    echo "::warning::no notarization key: the app is signed but not notarized"
    NOTARIZE=false
else
    NOTARIZE=true
    KEY="$TMP/AuthKey.p8"
    printf '%s\n' "$APPLE_API_KEY" > "$KEY"
fi

notarize() {
    local out id status
    out="$(xcrun notarytool submit "$1" --key "$KEY" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER" \
        --wait --timeout 45m --output-format json)" || true
    echo "$out"
    id="$(jq -r '.id // empty' <<<"$out" 2>/dev/null || true)"
    status="$(jq -r '.status // empty' <<<"$out" 2>/dev/null || true)"
    if [ "$status" != Accepted ]; then
        echo "notarization of $1 failed: ${status:-no answer}" >&2
        [ -n "$id" ] && xcrun notarytool log "$id" --key "$KEY" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER" || true
        exit 1
    fi
}

if [ "$NOTARIZE" = true ]; then
    # the app and the bare executables, in one submission
    mkdir -p "$TMP/notarize"
    cp -R "$APP" "${RAW[@]}" "$TMP/notarize/"
    ditto -c -k --keepParent "$TMP/notarize" "$TMP/notarize.zip"
    notarize "$TMP/notarize.zip"
    xcrun stapler staple "$APP"
    xcrun stapler validate "$APP"
    spctl --assess --type execute --verbose=2 "$APP"
fi

# --- the updater's zip and the DMG --------------------------------------------
ditto -c -k --keepParent "$APP" SquirrelDisk-macOS-app.zip

python3 -m venv "$TMP/venv" && "$TMP/venv/bin/pip" install --quiet dmgbuild
"$TMP/venv/bin/dmgbuild" -s packaging/macos/dmg-settings.py -D app="$APP" SquirrelDisk SquirrelDisk-macOS.dmg
codesign --force --timestamp -s "$SIGN_IDENTITY" SquirrelDisk-macOS.dmg
if [ "$NOTARIZE" = true ]; then
    notarize SquirrelDisk-macOS.dmg
    xcrun stapler staple SquirrelDisk-macOS.dmg
    xcrun stapler validate SquirrelDisk-macOS.dmg
    spctl --assess --type open --context context:primary-signature --verbose=2 SquirrelDisk-macOS.dmg
    rm -f "$KEY"
fi
