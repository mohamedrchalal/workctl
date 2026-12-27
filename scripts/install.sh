#!/usr/bin/env sh
# Installs a released workctl binary for Linux or macOS into ~/.workctl/bin.
#
#   WORKCTL_VERSION=0.2.1      install this version and stay on it
#   WORKCTL_HOME=/some/dir     install into /some/dir/bin
#   WORKCTL_NO_MODIFY_PATH=1   leave the shell profile alone
#   WORKCTL_RELEASE_URL=...    download from a mirror instead of GitHub
set -eu

repository="mohamedrchalal/workctl"

fail() {
    echo "workctl installer: $*" >&2
    exit 1
}

# fetch <asset> <file>: from the chosen release, or the latest one.
fetch() {
    if [ -n "${WORKCTL_VERSION:-}" ]; then
        place="download/v$WORKCTL_VERSION"
    else
        place="latest/download"
    fi
    if [ -n "${WORKCTL_RELEASE_URL:-}" ]; then
        curl --fail --silent --show-error --location --proto '=https,file' --proto-redir '=https' \
            --output "$2" "${WORKCTL_RELEASE_URL%/}/$place/$1" || fail "could not download $1"
        return
    fi
    if curl --fail --silent --location --proto '=https' --proto-redir '=https' \
        --output "$2" "https://github.com/$repository/releases/$place/$1"; then
        return
    fi
    # A private repository can only be read with a GitHub login.
    command -v gh >/dev/null 2>&1 || fail "could not download $1; if the repository is private, install the GitHub CLI and run 'gh auth login'"
    gh release download ${WORKCTL_VERSION:+"v$WORKCTL_VERSION"} --repo "github.com/$repository" \
        --pattern "$1" --clobber --output "$2" </dev/null || fail "could not download $1"
}

checksum() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

add_to_path() {
    case ":$PATH:" in
        *":$bin:"*) return ;;
    esac
    line="export PATH=\"$bin:\$PATH\""
    case "$(basename "${SHELL:-sh}")" in
        zsh) profile="${ZDOTDIR:-$HOME}/.zshrc" ;;
        bash) if [ "$os" = macos ]; then profile="$HOME/.bash_profile"; else profile="$HOME/.bashrc"; fi ;;
        sh | dash | ksh) profile="$HOME/.profile" ;;
        *) profile="" ;;
    esac
    if [ -n "${WORKCTL_NO_MODIFY_PATH:-}" ] || [ -z "$profile" ]; then
        echo "Add $bin to your PATH to use it."
        return
    fi
    if ! grep -qsF "$line" "$profile"; then
        printf '\n# workctl\n%s\n' "$line" >>"$profile"
    fi
    echo "Added $bin to your PATH in $profile. Open a new terminal to use it."
}

main() {
    case "$(uname -s)" in
        Linux) os=linux ;;
        Darwin) os=macos ;;
        *) fail "there is no binary for $(uname -s); on Windows, use install.ps1" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        arm64 | aarch64) arch=aarch64 ;;
        *) fail "there is no binary for $(uname -m)" ;;
    esac
    WORKCTL_VERSION="${WORKCTL_VERSION:-}"
    WORKCTL_VERSION="${WORKCTL_VERSION#v}"
    bin="${WORKCTL_HOME:-$HOME/.workctl}/bin"
    if [ -e "$bin/workctl" ]; then
        fail "$bin/workctl exists already; use 'workctl update', or 'workctl update --to <VERSION>'"
    fi
    command -v curl >/dev/null 2>&1 || fail "curl is needed"

    mkdir -p "$bin"
    new="$bin/workctl-new"
    sums="$bin/update.sums"
    trap 'rm -f "$new" "$sums"' EXIT

    fetch SHA256SUMS "$sums"
    entry="$(grep -E "^[0-9a-f]{64} [ *]workctl-[0-9]+\.[0-9]+\.[0-9]+-$os-$arch\$" "$sums" || true)"
    [ "$(printf '%s\n' "$entry" | grep -c .)" -eq 1 ] || fail "the release has no single binary for $os $arch"
    expected="${entry%% *}"
    asset="${entry##*[ *]}"
    version="${asset#workctl-}"
    version="${version%"-$os-$arch"}"
    if [ -n "$WORKCTL_VERSION" ]; then
        [ "$version" = "$WORKCTL_VERSION" ] || fail "the release v$WORKCTL_VERSION contains version $version"
        pin="\"$version\""
    else
        # The next download must come from the same release, even if a newer one appears now.
        WORKCTL_VERSION="$version"
        pin=null
    fi
    fetch "$asset" "$new"

    found="$(checksum "$new")"
    [ "$found" = "$expected" ] || fail "$asset does not match its checksum: expected $expected, found $found"
    chmod 755 "$new"
    named="$("$new" --version)" || fail "the downloaded binary does not start"
    [ "$named" = "workctl $version" ] || fail "the downloaded binary calls itself '$named'"

    # This file tells workctl that it may update the copy beside it.
    printf '{"auto": false, "pin": %s, "checked_at": 0}\n' "$pin" >"$bin/update.json"
    mv "$new" "$bin/workctl"
    echo "Installed workctl $version in $bin"
    add_to_path
}

# Last, so that an incomplete download of this script does nothing.
main
