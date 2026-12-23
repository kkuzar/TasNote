#!/usr/bin/env bash
# Make dist/appcast.xml for the notarized DMG; the website serves it at SUFeedURL.
# Usage: scripts/make-appcast.sh
# Env:   SPARKLE_ED_PRIVATE_KEY  the EdDSA private key (CI); else the login keychain, account "tasnote"
#        APPCAST_PREVIOUS        optional appcast.xml from the website; its older items are kept
#        DOWNLOAD_URL_PREFIX     default https://tasnote.com/releases/
set -euo pipefail
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"

version=$(app_version)
dmg="$DIST/TasNote-$version.dmg"
[[ -f "$dmg" ]] || die "$dmg is missing; run scripts/sign-notarize.sh first"
prefix=${DOWNLOAD_URL_PREFIX:-https://tasnote.com/releases/}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$dmg" "$work/"
[[ -z "${APPCAST_PREVIOUS:-}" ]] || cp "$APPCAST_PREVIOUS" "$work/appcast.xml"

key=(--account tasnote)
[[ -z "${SPARKLE_ED_PRIVATE_KEY:-}" ]] || key=(--ed-key-file -)
printf '%s' "${SPARKLE_ED_PRIVATE_KEY:-}" |
	"$(sparkle_dir)/bin/generate_appcast" "${key[@]}" --download-url-prefix "$prefix" \
		--link https://tasnote.com --maximum-deltas 0 -o "$work/appcast.xml" "$work"

# The appcast must announce exactly this release (see butak 985801f).
xml=$(cat "$work/appcast.xml")
for want in "<sparkle:version>$version</sparkle:version>" \
	"<sparkle:shortVersionString>$version</sparkle:shortVersionString>" \
	"url=\"${prefix}TasNote-$version.dmg\"" "sparkle:edSignature="; do
	[[ "$xml" == *"$want"* ]] || die "appcast.xml has no $want"
done
cp "$work/appcast.xml" "$DIST/appcast.xml"
echo "Created $DIST/appcast.xml"
