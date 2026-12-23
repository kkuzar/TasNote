#!/usr/bin/env bash
# Build tasnote and assemble dist/TasNote.app (unsigned).
# Usage: scripts/build-app.sh [--release]     Env: BUILD_NUMBER (default: the version)
set -euo pipefail
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"

profile=debug
cargo_args=(build -p tas-app --locked)
case "${1:-}" in
	--release) profile=release; cargo_args+=(--release) ;;
	"") ;;
	*) die "usage: $0 [--release]" ;;
esac

version=$(app_version)
[[ -n "$version" ]] || die "no version in src/Cargo.toml"
export MACOSX_DEPLOYMENT_TARGET=13.0

# Run cargo in src/ so that rust-toolchain.toml and .cargo/config.toml apply.
cd "$ROOT/src"
cargo "${cargo_args[@]}"
target_dir=$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)

app="$DIST/TasNote.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target_dir/$profile/tasnote" "$app/Contents/MacOS/tasnote"
sed -e "s/@VERSION@/$version/g" -e "s/@BUILD@/${BUILD_NUMBER:-$version}/g" \
	"$MACOS_DIR/Info.plist.in" > "$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
if [[ -f "$MACOS_DIR/AppIcon.icns" ]]; then
	cp "$MACOS_DIR/AppIcon.icns" "$app/Contents/Resources/"
else
	echo "warning: no platform/macos/AppIcon.icns; the app has the generic icon" >&2
fi
if [[ -d "$MACOS_DIR/Resources" ]]; then
	cp -R "$MACOS_DIR/Resources/." "$app/Contents/Resources/"
fi
# Sparkle updates the Developer ID build. Without the sandbox it needs no XPC services.
mkdir -p "$app/Contents/Frameworks"
ditto "$(sparkle_dir)/Sparkle.framework" "$app/Contents/Frameworks/Sparkle.framework"
rm -rf "$app/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices" "$app/Contents/Frameworks/Sparkle.framework/XPCServices"
echo "Built $app ($profile, $version)"
