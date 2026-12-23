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
# Nested bundles (.framework, .app, .xpc) do not exist today. Add bundle signing here if they do.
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
