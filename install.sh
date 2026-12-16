#!/usr/bin/env bash
set -euo pipefail

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

usage() {
    printf 'Usage: bash install.sh [install|uninstall] [/path/to/discord-phoenix]\n'
}

main() {
    if [[ ${1:-} == --help || ${1:-} == -h ]]; then
        usage
        return
    fi
    [[ $# -le 2 ]] || { usage >&2; return 1; }
    local action=${1:-} target=${2:-} answer
    case "$action" in
        ''|install|uninstall) ;;
        *) usage >&2; return 1 ;;
    esac
    [[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] ||
        fail 'Flarecord needs Linux x86-64.'
    [[ $(id -u) != 0 ]] || fail 'Run this as your normal user, without sudo.'

    printf '\nFlarecord\n\n'
    if [[ -z $action ]]; then
        printf '1) Install or update\n2) Uninstall\n3) Exit\n\n'
        read -r -p 'Choose [1-3]: ' answer </dev/tty || return 1
        case "$answer" in
            1) action=install ;;
            2) action=uninstall ;;
            3) return ;;
            *) fail 'Choose 1, 2, or 3.' ;;
        esac
    fi

    if [[ -z $target ]]; then
        local config=${XDG_CONFIG_HOME:-}
        [[ $config == /* ]] || config=$HOME/.config
        local -a candidates=()
        local candidate
        while IFS= read -r -d '' candidate; do
            [[ -f $candidate && -x $candidate ]] || continue
            if [[ $action == uninstall && ! -f ${candidate%/*}/.flarecord/original ]]; then
                continue
            fi
            candidates+=("$candidate")
        done < <(printf '%s\0' "$config"/{discord,discordcanary,discordptb}/phoenix-*/bin/discord-phoenix | sort -zVr)
        case ${#candidates[@]} in
            0) fail 'No matching Phoenix installation found. Pass its discord-phoenix path as the second argument.' ;;
            1) target=${candidates[0]} ;;
            *)
                local index
                printf 'Phoenix installations:\n'
                for index in "${!candidates[@]}"; do
                    printf '%d) %s\n' "$((index + 1))" "${candidates[index]}"
                done
                read -r -p 'Choose a number: ' answer </dev/tty || return 1
                [[ $answer =~ ^[1-9][0-9]{0,5}$ ]] || fail 'Invalid selection.'
                (( answer <= ${#candidates[@]} )) || fail 'Invalid selection.'
                target=${candidates[answer - 1]}
                ;;
        esac
    fi
    [[ -f $target && -x $target ]] || fail "Not an executable: $target"
    printf '\nPhoenix: %s\n' "$target"
    printf 'Quit Discord before continuing.\n'
    read -r -p 'Continue? [y/N] ' answer </dev/tty || return 1
    case "$answer" in
        y|Y|yes|YES) ;;
        *) printf 'Canceled.\n'; return ;;
    esac

    local dependency
    for dependency in curl tar sha256sum mktemp; do
        command -v "$dependency" >/dev/null || fail "Install $dependency and try again."
    done
    # Use the home directory because /tmp can be mounted with noexec.
    work=$(mktemp -d "$HOME/.flarecord-installer.XXXXXXXX")
    trap 'rm -rf -- "$work"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    local archive=flarecord-linux-x86_64.tar.gz
    local release=https://github.com/jade-gay/flarecord/releases/latest/download
    printf '\nDownloading Flarecord...\n'
    curl --fail --show-error --silent --location --proto '=https' --proto-redir '=https' \
        "$release/$archive" --output "$work/$archive" ||
        fail 'Could not download Flarecord. Check your connection and the GitHub releases page.'
    curl --fail --show-error --silent --location --proto '=https' --proto-redir '=https' \
        "$release/$archive.sha256" --output "$work/$archive.sha256" ||
        fail 'Could not download the checksum.'
    local checksum rest
    read -r checksum rest <"$work/$archive.sha256"
    [[ $checksum =~ ^[[:xdigit:]]{64}$ ]] || fail 'Invalid release checksum.'
    (cd "$work" && printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check --status) ||
        fail 'The download did not pass its checksum check. Run the installer again.'
    tar -xzf "$work/$archive" -C "$work" --no-same-owner --no-same-permissions \
        flarecord libflarecord.so
    [[ -f $work/flarecord && ! -L $work/flarecord && -f $work/libflarecord.so && ! -L $work/libflarecord.so ]] ||
        fail 'The release is missing its binaries.'
    chmod 700 "$work/flarecord"
    "$work/flarecord" "$action" "$target"
    if [[ $action == install ]]; then
        printf '\nDone. Open Discord with the Phoenix distribution selected.\n'
    else
        printf '\nFlarecord removed. Your settings and add-ons are still there.\n'
    fi
}

# Read the whole script before running it when piped from curl.
main "$@"
