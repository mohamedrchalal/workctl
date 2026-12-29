#!/usr/bin/env bash
# Installs a built binary through the real installer, from a release made of local files, and then
# updates to it again. Used before a release is drafted. Everything stays in a temporary directory.
#
#   scripts/try-installer.sh <BINARY> <VERSION>
set -euo pipefail

binary="$1"
version="$2"
here="$(cd "$(dirname "$0")" && pwd)"
lab="$(mktemp -d)"
asset="$(basename "$binary")"

release="$lab/release/download/v$version"
mkdir -p "$release" "$lab/release/latest"
cp "$binary" "$release/$asset"
(cd "$release" && if command -v sha256sum >/dev/null; then sha256sum -b "$asset"; else shasum -a 256 -b "$asset"; fi) >"$lab/sums"
mv "$lab/sums" "$release/SHA256SUMS"
cp -R "$release" "$lab/release/latest/download"

export WORKCTL_NO_MODIFY_PATH=1
# The installer never changes the PATH of an account whose home directory is another one.
mkdir "$lab/account"
export HOME="$lab/account"
case "$(uname -s)" in
    MINGW* | MSYS*)
        WORKCTL_RELEASE_URL="file:///$(cygpath -m "$lab/release")"
        WORKCTL_HOME="$(cygpath -w "$lab/home")"
        USERPROFILE="$(cygpath -w "$lab/account")"
        export WORKCTL_RELEASE_URL WORKCTL_HOME USERPROFILE
        install=(powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$here/install.ps1")")
        installed="$lab/home/bin/workctl.exe"
        ;;
    *)
        export WORKCTL_RELEASE_URL="file://$lab/release" WORKCTL_HOME="$lab/home"
        install=(sh "$here/install.sh")
        installed="$lab/home/bin/workctl"
        ;;
esac

"${install[@]}"
test "$("$installed" --version | tr -d '\r')" = "workctl $version"
"$installed" update --check
"$installed" update
if "${install[@]}" 2>/dev/null; then
    echo "a second installation should be refused" >&2
    exit 1
fi

# A damaged binary must not be installed.
printf 'x' >>"$lab/release/latest/download/$asset"
printf 'x' >>"$release/$asset"
if WORKCTL_HOME="$WORKCTL_HOME-damaged" "${install[@]}" 2>"$lab/refusal"; then
    echo "a damaged binary was installed" >&2
    exit 1
fi
tr -d '\r\n' <"$lab/refusal" | grep -q "checksum" || {
    cat "$lab/refusal" >&2
    exit 1
}
echo "The installer works with $asset"
