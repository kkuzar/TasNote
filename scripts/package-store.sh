#!/usr/bin/env bash
# Make the sandboxed Mac App Store package dist/TasNote.pkg from dist/TasNote.app.
# Usage: scripts/package-store.sh [--validate]
# Env:   STORE_PROFILE_PATH (required)  STORE_APP_IDENTITY  STORE_INSTALLER_IDENTITY
#        --validate: ASC_KEY_ID, ASC_ISSUER_ID, and ASC_KEY_PATH or ~/.appstoreconnect/private_keys
set -euo pipefail
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"

validate=0
case "${1:-}" in
	--validate) validate=1 ;;
	"") ;;
	*) die "usage: $0 [--validate]" ;;
esac

app_identity=${STORE_APP_IDENTITY:-"3rd Party Mac Developer Application: Kuzar Kyzyrbek (B6NTZ99L69)"}
installer_identity=${STORE_INSTALLER_IDENTITY:-"3rd Party Mac Developer Installer: Kuzar Kyzyrbek (B6NTZ99L69)"}
expected_app_id=B6NTZ99L69.fi.kuzar.noterized.tasnote

[[ -n "${STORE_PROFILE_PATH:-}" && -f "${STORE_PROFILE_PATH:-}" ]] ||
	die "set STORE_PROFILE_PATH to the Mac App Store provisioning profile for fi.kuzar.noterized.tasnote (docs/release.md)"
[[ -d "$DIST/TasNote.app" ]] || die "dist/TasNote.app is missing; run scripts/build-app.sh --release first"
if [[ $validate == 1 ]]; then
	: "${ASC_KEY_ID:?set ASC_KEY_ID}" "${ASC_ISSUER_ID:?set ASC_ISSUER_ID}"
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

security cms -D -i "$STORE_PROFILE_PATH" > "$work/profile.plist"
app_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' "$work/profile.plist")
[[ "$app_id" == "$expected_app_id" ]] || die "the profile is for $app_id, expected $expected_app_id"

# A copy, so that the Developer ID app in dist/ does not change.
app="$DIST/store/TasNote.app"
rm -rf "$DIST/store" "$DIST/TasNote.pkg"
mkdir -p "$DIST/store"
ditto "$DIST/TasNote.app" "$app"
# The App Store updates the app; Sparkle is not allowed there.
rm -rf "$app/Contents/Frameworks/Sparkle.framework"
for key in SUFeedURL SUPublicEDKey SUEnableAutomaticChecks; do
	/usr/libexec/PlistBuddy -c "Delete :$key" "$app/Contents/Info.plist"
done
# An earlier notarization ticket does not belong in a store package.
rm -f "$app/Contents/CodeResources"
cp "$STORE_PROFILE_PATH" "$app/Contents/embedded.provisionprofile"
# App Store Connect rejects com.apple.quarantine on the profile.
xattr -cr "$app"

sign=(--force --sign "$app_identity" --timestamp)
sign_nested "$app" "$MACOS_DIR/helper-store.entitlements" "${sign[@]}"
codesign "${sign[@]}" --entitlements "$MACOS_DIR/tasnote-store.entitlements" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

productbuild --component "$app" /Applications --sign "$installer_identity" "$DIST/TasNote.pkg"
pkgutil --check-signature "$DIST/TasNote.pkg"
echo "Created $DIST/TasNote.pkg"

if [[ $validate == 1 ]]; then
	if [[ -n "${ASC_KEY_PATH:-}" ]]; then
		# altool finds AuthKey_<id>.p8 here. The copy is removed with $work.
		mkdir -m 700 "$work/private_keys"
		cp "$ASC_KEY_PATH" "$work/private_keys/AuthKey_$ASC_KEY_ID.p8"
		export API_PRIVATE_KEYS_DIR="$work/private_keys"
	fi
	xcrun altool --validate-app -f "$DIST/TasNote.pkg" -t macos --apiKey "$ASC_KEY_ID" --apiIssuer "$ASC_ISSUER_ID"
fi
