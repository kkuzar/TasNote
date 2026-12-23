#!/usr/bin/env bash
# Sign dist/TasNote.app with Developer ID, make a DMG, notarize and staple.
# Usage: scripts/sign-notarize.sh [--skip-notarize]
# Env:   SIGN_IDENTITY  name or SHA-1; "-" = ad-hoc (only with --skip-notarize)
#        SIGN_KEYCHAIN  optional keychain that holds the identity
#        NOTARY_KEYCHAIN_PROFILE, or ASC_KEY_PATH + ASC_KEY_ID + ASC_ISSUER_ID
set -euo pipefail
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"

notarize=1
case "${1:-}" in
	--skip-notarize) notarize=0 ;;
	"") ;;
	*) die "usage: $0 [--skip-notarize]" ;;
esac

default_identity="Developer ID Application: Kuzar Kyzyrbek (B6NTZ99L69)"
identity=${SIGN_IDENTITY:-$default_identity}
# A local test on a Mac without the certificate falls back to ad-hoc.
if [[ $notarize == 0 && -z "${SIGN_IDENTITY:-}" ]] && ! security find-identity -v -p codesigning | grep -qF "$default_identity"; then
	identity="-"
fi

app="$DIST/TasNote.app"
[[ -d "$app" ]] || die "$app is missing; run scripts/build-app.sh --release first"

notary_auth=()
if [[ $notarize == 1 ]]; then
	[[ "$identity" != "-" ]] || die "ad-hoc signatures cannot be notarized"
	if [[ -n "${NOTARY_KEYCHAIN_PROFILE:-}" ]]; then
		notary_auth=(--keychain-profile "$NOTARY_KEYCHAIN_PROFILE")
	elif [[ -n "${ASC_KEY_PATH:-}" && -n "${ASC_KEY_ID:-}" && -n "${ASC_ISSUER_ID:-}" ]]; then
		notary_auth=(--key "$ASC_KEY_PATH" --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID")
	else
		die "set NOTARY_KEYCHAIN_PROFILE, or ASC_KEY_PATH, ASC_KEY_ID and ASC_ISSUER_ID"
	fi
fi

sign=(--force --sign "$identity")
[[ -z "${SIGN_KEYCHAIN:-}" ]] || sign+=(--keychain "$SIGN_KEYCHAIN")
if [[ "$identity" == "-" ]]; then sign+=(--timestamp=none); else sign+=(--timestamp); fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# notarize_file <zip or dmg>: submit, wait, and print Apple's log if the result is not Accepted.
notarize_file() {
	local result="$work/notary.json" status="" id=""
	# notarytool can exit 0 for a rejected submission, so read the status.
	xcrun notarytool submit "$1" "${notary_auth[@]}" --wait --timeout 30m --output-format json > "$result" || true
	status=$(plutil -extract status raw -o - "$result" 2>/dev/null) || status=""
	id=$(plutil -extract id raw -o - "$result" 2>/dev/null) || id=""
	if [[ "$status" != "Accepted" ]]; then
		cat "$result" >&2
		[[ -z "$id" ]] || xcrun notarytool log "$id" "${notary_auth[@]}" >&2 || true
		die "notarization of $(basename "$1") failed (status: ${status:-none})"
	fi
	echo "Notarized $(basename "$1") ($id)"
}

xattr -cr "$app"
sign_nested "$app" "" "${sign[@]}" --options runtime
sparkle="$app/Contents/Frameworks/Sparkle.framework"
if [[ -d "$sparkle" ]]; then
	codesign "${sign[@]}" --options runtime "$sparkle/Versions/B/Updater.app"
	codesign "${sign[@]}" --options runtime "$sparkle"
fi
codesign "${sign[@]}" --options runtime --entitlements "$MACOS_DIR/tasnote.entitlements" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# Staple the app before it goes in the DMG, so a copied app also opens offline.
if [[ $notarize == 1 ]]; then
	ditto -c -k --keepParent "$app" "$work/TasNote.zip"
	notarize_file "$work/TasNote.zip"
	xcrun stapler staple "$app"
	xcrun stapler validate "$app"
	spctl -a -vv "$app"
fi

version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")
dmg="$DIST/TasNote-$version.dmg"
rm -f "$dmg"
dmgbuild_bin=$(command -v dmgbuild || true)
[[ -n "$dmgbuild_bin" ]] || dmgbuild_bin="$HOME/.local/bin/dmgbuild"
if ! { [[ -x "$dmgbuild_bin" ]] && "$dmgbuild_bin" -s "$MACOS_DIR/dmg-settings.py" -D app="$app" TasNote "$dmg"; }; then
	echo "warning: dmgbuild is not available or failed; using hdiutil" >&2
	rm -f "$dmg"
	mkdir "$work/stage"
	ditto "$app" "$work/stage/TasNote.app"
	ln -s /Applications "$work/stage/Applications"
	hdiutil create -volname TasNote -srcfolder "$work/stage" -format UDZO "$dmg"
fi
codesign "${sign[@]}" "$dmg"
codesign --verify --verbose=2 "$dmg"

if [[ $notarize == 1 ]]; then
	notarize_file "$dmg"
	xcrun stapler staple "$dmg"
	xcrun stapler validate "$dmg"
	spctl -a -vv -t open --context context:primary-signature "$dmg"
else
	echo "Notarization skipped. Do not distribute this DMG."
fi
echo "Created $dmg"
