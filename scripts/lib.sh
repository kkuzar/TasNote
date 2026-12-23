# shellcheck shell=bash
# Shared by the packaging scripts. Source it; do not run it.
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck disable=SC2034
DIST="$ROOT/dist"
# shellcheck disable=SC2034
MACOS_DIR="$ROOT/platform/macos"

die() { echo "error: $*" >&2; exit 1; }

# Version from [workspace.package] in src/Cargo.toml.
app_version() {
	awk -F'"' '/^\[/ { s = ($0 == "[workspace.package]") } s && /^version[ \t]*=/ { print $2; exit }' "$ROOT/src/Cargo.toml"
}

# sign_nested <app> <entitlements for helper executables or ""> <codesign args...>
# Signs every Mach-O file in the app except the main executable, deepest first.
# Nested bundles (Sparkle.framework, Updater.app) are signed by the caller after this.
sign_nested() {
	local app=$1 helper_ent=$2 file kind
	shift 2
	while IFS= read -r file; do
		[[ "$file" == "$app/Contents/MacOS/tasnote" ]] && continue
		kind=$(file -b "$file")
		[[ "$kind" == *Mach-O* ]] || continue
		if [[ -n "$helper_ent" && "$kind" == *executable* ]]; then
			codesign "$@" --entitlements "$helper_ent" "$file"
		else
			codesign "$@" "$file"
		fi
	done < <(find "$app/Contents" -type f | awk '{ print gsub("/", "/") " " $0 }' | sort -rn | cut -d' ' -f2-)
}

# Sparkle (updates of the Developer ID build). Prints the folder with Sparkle.framework and bin/.
SPARKLE_VERSION=2.9.0
SPARKLE_SHA256=01e0f0ebf6614061ea816d414de50f937d64ffa6822ad572243031ca3676fe19
sparkle_dir() {
	local dir="$ROOT/src/target/sparkle-$SPARKLE_VERSION"
	if [[ ! -d "$dir/Sparkle.framework" ]]; then
		mkdir -p "$dir"
		curl -fsSL -o "$dir/s.tar.xz" "https://github.com/sparkle-project/Sparkle/releases/download/$SPARKLE_VERSION/Sparkle-$SPARKLE_VERSION.tar.xz"
		echo "$SPARKLE_SHA256  $dir/s.tar.xz" | shasum -a 256 -c - >&2 || die "Sparkle download has a wrong checksum"
		tar -xf "$dir/s.tar.xz" -C "$dir" && rm "$dir/s.tar.xz"
	fi
	echo "$dir"
}
