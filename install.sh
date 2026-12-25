#!/bin/sh
# Shell snippets passed to sh -c expand in the child shell.
# shellcheck disable=SC2016
set -eu
umask 077
PATH=$PATH:/usr/sbin:/sbin
export PATH

repo=quyxishi/sagent
binary=/usr/local/bin/sagent
config_dir=/etc/sagent
config=$config_dir/sagent.toml
env_file=$config_dir/sagent.env
state_dir=/var/lib/sagent
unit=sagent.service
work=
backup=

die() {
    printf '[ERROR] %s\n' "$*" >&2
    exit 1
}

stage() {
    printf '\n[INFO] [%s/%s] %s\n' "$1" "$stages" "$2"
}

banner() {
    rule='============================================================'
    printf '\n%s\n%*s%s\n%s\n' "$rule" "$(( (60 - ${#1}) / 2 ))" '' "$1" "$rule"
}

confirm() {
    if [ "$2" = yes ]; then
        choices='Y/n'
    else
        choices='y/N'
    fi
    while :; do
        printf '%s [%s] ' "$1" "$choices" >&3
        IFS= read -r answer <&3 || die 'Terminal input closed.'
        case "$answer" in
            [Yy]|[Yy][Ee][Ss]) return 0 ;;
            [Nn]|[Nn][Oo]) return 1 ;;
            '') [ "$2" = yes ]; return ;;
            *) printf 'Enter yes or no.\n' >&3 ;;
        esac
    done
}

need() {
    for tool do
        command -v "$tool" >/dev/null 2>&1 || die "Required command is missing: $tool"
    done
}

as_root() {
    if [ "$user_id" = 0 ]; then
        "$@" 3<&- 9<&-
    else
        sudo -- "$@" 3<&- 9<&-
    fi
}

authorize() {
    if [ "$user_id" != 0 ]; then
        need sudo
        # sudo -v can require a password even for NOPASSWD commands.
        as_root test -d / <&3 || die 'Root privileges are required.'
    fi
}

exists() {
    as_root test -e "$1" || as_root test -L "$1"
}

safe_dir() {
    if [ -L "$1" ] || [ ! -d "$1" ]; then
        die "Expected a real directory at $1."
    fi
    metadata=$(stat -c '%u %a' -- "$1")
    mode=${metadata#* }
    if [ "${metadata% *}" != 0 ] || [ "$((0$mode & $2))" != 0 ]; then
        die "Unsafe owner or permissions on $1."
    fi
}

safe_file() {
    if exists "$1"; then
        if as_root test -L "$1" || ! as_root test -f "$1"; then
            die "Expected a regular file at $1."
        fi
        metadata=$(as_root stat -c '%u %a' -- "$1")
        mode=${metadata#* }
        if [ "${metadata% *}" != 0 ] || [ "$((0$mode & 022))" != 0 ]; then
            die "Unsafe owner or permissions on $1."
        fi
    fi
}

detect_host() {
    [ "$(uname -s)" = Linux ] || die 'This installer requires Linux.'
    ID='' ID_LIKE=''
    if [ -r /etc/os-release ]; then
        # shellcheck source=/dev/null
        . /etc/os-release
    elif [ -r /usr/lib/os-release ]; then
        # shellcheck source=/dev/null
        . /usr/lib/os-release
    fi
    case " $ID $ID_LIKE " in
        *' debian '*|*' ubuntu '*) ;;
        *) die 'This installer requires a Debian-based distribution.' ;;
    esac

    if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
        init=systemd
        service_name=$unit
        manager=systemd
        service_dir=/etc/systemd/system
        service_file=$service_dir/$unit
        service_asset=systemd/$unit
        service_mode=0644
        log_command="journalctl -u $unit -f"
    elif [ -f /run/openrc/softlevel ] && command -v rc-service >/dev/null 2>&1; then
        need rc-update
        init=openrc
        service_name=sagent
        manager=OpenRC
        service_dir=/etc/init.d
        service_file=$service_dir/sagent
        service_asset=openrc/sagent
        service_mode=0755
        log_command="tail -f $state_dir/sagent.log"
    else
        die 'A running systemd or OpenRC installation is required.'
    fi
    user_id=$(id -u)
    # All three operations share a persistent inode, even during uninstall.
    # Do not let a service or editor inherit the installer lock.
    need flock
    exec 9</usr
    flock -n 9 || die 'Another sagent installer is running.'
    if [ "$user_id" = 0 ]; then
        root_prefix=''
        edit_command=editor
    else
        root_prefix='sudo '
        edit_command=sudoedit
    fi
    printf '  OS:       %s\n  Manager:  %s\n' "${PRETTY_NAME:-$ID}" "$manager"
}

check_paths() {
    for directory in / /etc /usr /var /var/lib; do
        safe_dir "$directory" 022
    done
    if exists /usr/local; then
        safe_dir /usr/local 022
    fi
    if exists /usr/local/bin; then
        safe_dir /usr/local/bin 022
    fi
    if [ "$init" = systemd ]; then
        safe_dir /etc/systemd 022
    fi
    safe_dir "$service_dir" 022
    safe_file "$binary"
    safe_file "$service_file"
    if exists "$config_dir"; then
        safe_dir "$config_dir" 022
    fi
    if exists "$state_dir"; then
        safe_dir "$state_dir" 077
    fi
}

download() {
    curl -q --proto '=https' --proto-redir '=https' --fail --silent --show-error \
        --location --connect-timeout 15 --speed-limit 1 --speed-time 30 --retry 2 "$@"
}

release_metadata() {
    download --max-time 30 --retry-max-time 45 "$@"
}

fetch_release() {
    release_url=https://github.com/$repo/releases
    printf '  Looking up the latest release at %s/latest\n' "$release_url"
    latest=$(release_metadata --output /dev/null --write-out '%{url_effective}' "$release_url/latest") ||
        die 'Could not find the latest GitHub release.'
    case "$latest" in
        "$release_url/tag/"*) tag=${latest#"$release_url/tag/"} ;;
        *) die 'GitHub did not redirect to a release tag.' ;;
    esac
    case "$tag" in
        ''|.|..|*[!a-zA-Z0-9._-]*) die 'The latest release has an unsupported tag.' ;;
    esac
    asset=sagent-linux-$arch
    printf '  Downloading SHA256SUMS for %s\n' "$tag"
    release_metadata "$release_url/download/$tag/SHA256SUMS" --output "$work/SHA256SUMS" ||
        die "Could not download SHA256SUMS for $tag."
    checksum=$(LC_ALL=C awk -v asset="$asset" '
        $2 == asset || $2 == "*" asset { count++; hash = $1 }
        END {
            if (count != 1 || length(hash) != 64 || hash !~ /^[[:xdigit:]]+$/) exit 1
            print tolower(hash)
        }
    ' "$work/SHA256SUMS") || die "Expected one SHA-256 checksum for $asset."
}

# Observe the output file without piping binary data through the renderer.
download_progress() {
    while [ -d "$work" ] && [ ! -f "$work/done" ]; do
        if [ -s "$work/$asset" ]; then
            size=$(stat -c %s "$work/$asset") || return
            dimensions=$(stty size <&3 2>/dev/null) || dimensions='0 80'
            LC_ALL=C awk -v id="$short" -v bytes="$size" -v cols="${dimensions#* }" \
                -v start="$start" -v now="$(date +%s.%N)" '
                # Only the last HTTP response describes the asset after redirects.
                /^HTTP\// { total = 0 }
                tolower($1) == "content-length:" { total = $2 + 0 }
                END {
                    if (cols <= 0) cols = 80
                    if (total > 0 && bytes >= total) exit
                    prefix = "  " id ": Downloading "
                    mb = bytes / 1000000
                    rate = now > start ? mb / (now - start) : 0
                    stats = sprintf("%.2fMB", mb)
                    if (total > 0) stats = stats sprintf("/%.2fMB", total / 1000000)
                    stats = stats sprintf("  %.2fMB/s", rate)
                    width = cols - length(prefix stats) - 5
                    if (width > 50) width = 50
                    if (total > 0 && width >= 5) {
                        filled = int(bytes / total * width)
                        bar = substr("==================================================", 1, filled) ">"
                        prefix = prefix sprintf("[%-*s]  ", width, bar)
                    }
                    if (length(prefix stats) >= cols) prefix = ""
                    printf "\r\033[K%s", substr(prefix stats, 1, cols - 1)
                }
            ' "$work/headers"
        fi
        sleep 0.1
    done
}

fetch_verified_binary() {
    stage 2 "Downloading sagent $tag"
    url=$release_url/download/$tag/$asset
    printf '  %s\n' "$url"
    short=$(printf '%.12s' "$checksum")
    start=$(date +%s.%N)
    progress_pid=
    if [ -t 1 ] && [ "${TERM:-}" != dumb ]; then
        : > "$work/headers"
        download_progress &
        progress_pid=$!
    fi
    result=0
    download "$url" --dump-header "$work/headers" --output "$work/$asset" || result=$?
    finish=$(date +%s.%N)
    if [ -n "$progress_pid" ]; then
        : > "$work/done"
        wait "$progress_pid" || :
        printf '\r\033[K'
    fi
    [ "$result" = 0 ] || die "Could not download $asset for $tag."
    size=$(stat -c %s "$work/$asset")
    LC_ALL=C awk -v id="$short" -v bytes="$size" -v start="$start" -v finish="$finish" \
        'BEGIN { printf "  %s: Download complete  %.2fMB  %.2fs\n", id, bytes / 1000000, finish - start }'
    stage 3 'Verifying SHA256 checksum'
    actual=$(sha256sum -- "$work/$asset")
    actual=${actual%% *}
    if [ "$actual" != "$checksum" ]; then
        printf '  Expected: sha256:%s\n  Received: sha256:%s\n' "$checksum" "$actual" >&2
        die 'The download failed SHA-256 verification.'
    fi
    printf '  %s: Verification complete\n  Digest: sha256:%s\n' "$short" "$checksum"
}

fetch_install_files() {
    raw=https://raw.githubusercontent.com/$repo/refs/tags/$tag
    if ! { download "$raw/sagent.toml" --output "$work/sagent.toml" &&
        download "$raw/.env.example" --output "$work/sagent.env" &&
        download "$raw/$service_asset" --output "$work/service"; }; then
        die "Release $tag does not provide the configuration templates and $manager service."
    fi
    for file in sagent.toml sagent.env service; do
        [ -s "$work/$file" ] || die "Release $tag returned an empty $file."
    done
}

install_dependencies() {
    set --
    command -v ip >/dev/null 2>&1 || set -- "$@" iproute2
    command -v jq >/dev/null 2>&1 || set -- "$@" jq
    if [ "$#" -gt 0 ]; then
        need apt-get
        printf '  Packages: %s\n' "$*"
        as_root apt-get update </dev/null
        as_root apt-get install -y -- "$@" </dev/null
    fi
}

# Publish complete files atomically. A fresh install must never overwrite
# files that appeared between the existence check and publication.
publish() {
    source=$1 destination=$2 permissions=$3 action=$4
    if [ "$action" = keep ] && exists "$destination"; then
        printf '  %s (existing)\n' "$destination"
        return
    fi
    as_root sh -eu -c '
        staging=$(mktemp "${2%/*}/.sagent-install.XXXXXXXX")
        trap '\''rm -f -- "$staging"'\'' EXIT
        trap '\''exit 1'\'' HUP INT TERM
        install -o root -g root -m "$3" -- "$1" "$staging"
        if [ "$2" = "$5" ]; then
            # Check the final filesystem and dynamic loader before replacing a working binary.
            digest=$(sha256sum -- "$staging")
            [ "${digest%% *}" = "$6" ] || exit 1
            "$staging" --help </dev/null >/dev/null || {
                printf "[ERROR] The release binary cannot run on this host.\n" >&2
                exit 1
            }
        fi
        if [ "$4" = replace ]; then
            mv -fT -- "$staging" "$2"
        else
            ln -T -- "$staging" "$2"
        fi
    ' sh "$source" "$destination" "$permissions" "$action" "$binary" "$checksum" || {
        if [ -n "${backup:-}" ]; then
            as_root rm -f -- "$backup/sagent"
            as_root rmdir "$backup"
        fi
        die "Could not install $destination."
    }
    printf '  %s  root:root  %s\n' "$permissions" "$destination"
}

find_service() {
    if [ "$init" = systemd ]; then
        found=$(as_root systemctl show -p FragmentPath --value "$unit") ||
            die 'Could not query the systemd manager.'
    else
        result=0
        found=$(as_root rc-service --resolve sagent 2>/dev/null) || result=$?
        case "$result" in
            0|1|255) ;;
            *) die 'Could not query OpenRC.' ;;
        esac
    fi
    case "$found" in
        ''|"$service_file") ;;
        *) die "The service is managed from $found. Expected $service_file." ;;
    esac
    if [ -z "$found" ] && exists "$service_file"; then
        die "$manager could not resolve $service_file. Check its permissions and reload the service manager."
    fi
}

logs() {
    printf '\nView logs:\n  %s%s\n' "$root_prefix" "$log_command"
}

manual_setup() {
    printf '\nTo finish setup, run these commands on the node.\n'
    printf '  %s %s %s\n' "$edit_command" "$env_file" "$config"
    printf '  %s%s check --config %s --env-file %s\n' "$root_prefix" "$binary" "$config" "$env_file"
    printf 'After the checks pass, enable and start sagent.\n'
    if [ "$init" = systemd ]; then
        printf '  %ssystemctl enable --now %s\n' "$root_prefix" "$unit"
    else
        printf '  %src-update add sagent default\n  %src-service sagent start\n' "$root_prefix" "$root_prefix"
    fi
    logs
}

edit_config() {
    if [ "$user_id" != 0 ]; then
        sudo -e -- "$env_file" "$config" <&3 >&3 2>&3 9<&-
    elif command -v sensible-editor >/dev/null 2>&1; then
        sensible-editor "$env_file" "$config" <&3 >&3 2>&3 9<&-
    else
        "${VISUAL:-${EDITOR:-vi}}" "$env_file" "$config" <&3 >&3 2>&3 9<&-
    fi
}

run_check() {
    as_root sh -eu -c 'cd "$1"; shift; umask 077; exec "$@"' \
        sh "$config_dir" "$binary" check --config "$config" --env-file "$env_file" <&3
}

start_service() {
    if [ "$init" = systemd ]; then
        as_root systemctl start "$unit"
    else
        as_root rc-service sagent start
    fi
}

start_and_enable() {
    start_service || return 1
    sleep 1
    [ "$(service_status)" = active ] || return 1
    if [ "$init" = systemd ]; then
        as_root systemctl enable "$unit"
    else
        as_root rc-update add sagent default
    fi
}

restart_service() {
    if [ "$init" = systemd ]; then
        as_root systemctl try-restart "$unit" || return 1
    else
        # With supervise-daemon a single restart can leave the replacement
        # process running while OpenRC records the service as stopped.
        as_root rc-service --nodeps sagent stop || return 1
        start_service || return 1
    fi
    # A Type=simple service can exit immediately after the manager returns.
    sleep 1
    [ "$(service_status)" = active ]
}

service_status() {
    if [ "$init" = systemd ]; then
        status=$(systemctl is-active "$unit" 2>/dev/null) || :
        printf '%s\n' "${status:-unknown}"
    else
        result=0
        as_root rc-service sagent status >/dev/null 2>&1 || result=$?
        case "$result" in
            0) printf 'active\n' ;;
            3|16) printf 'inactive\n' ;;
            4) printf 'stopping\n' ;;
            8) printf 'starting\n' ;;
            32|64) printf 'failed\n' ;;
            *) printf 'unknown\n' ;;
        esac
    fi
}

installed_version() {
    # Old builds lack --version. Never infer a version from a different release.
    if version=$("$binary" --version </dev/null 2>/dev/null); then
        case "$version" in
            'sagent '[0-9]*)
                version=${version#sagent }
                case "$version" in
                    *[!a-zA-Z0-9.+-]*) ;;
                    *) printf 'v%s\n' "$version"; return ;;
                esac ;;
        esac
    fi
    printf 'sha256:%.12s\n' "$installed"
}

setup_service() {
    printf '\n  Config:  %s\n  Env:     %s\n  State:   %s\n\n' "$config" "$env_file" "$state_dir"
    if confirm 'Configure sagent now?' yes; then
        printf '[WARNING] The example enables IPv4 cycling, UFW and nginx changes.\n'
        edit_config || printf '[ERROR] The editor exited with an error.\n' >&2
    fi
    if ! confirm 'Run preflight checks now?' yes; then
        manual_setup
        return
    fi
    printf '[INFO] Running sagent check...\n'
    until run_check; do
        printf '[ERROR] Preflight checks failed.\n' >&2
        if ! confirm 'Edit the configuration and retry?' yes; then
            manual_setup
            return
        fi
        edit_config || printf '[ERROR] The editor exited with an error.\n' >&2
    done
    printf '[INFO] Preflight checks passed.\n'
    if ! confirm "Enable and start $service_name?" no; then
        manual_setup
        return
    fi
    if ! start_and_enable; then
        manual_setup
        die 'Could not start and enable the service.'
    fi
    banner 'Service enabled and started'
    printf '  Version:  %s\n  Service:  %s\n' "$tag" "$(service_status)"
    logs
}

install_layout() {
    if [ "$init" = openrc ]; then
        need supervise-daemon
    fi
    fetch_install_files
    if [ "$operation" = install ]; then stage 4 'Installing configuration and dependencies'; fi
    install_dependencies
    if ! exists /usr/local; then
        as_root install -d -o root -g root -m 0755 -- /usr/local
    fi
    if ! exists /usr/local/bin; then
        as_root install -d -o root -g root -m 0755 -- /usr/local/bin
    fi
    if ! exists "$config_dir"; then
        as_root install -d -o root -g root -m 0755 -- "$config_dir"
    fi
    if ! exists "$state_dir"; then
        as_root install -d -o root -g root -m 0700 -- "$state_dir"
    fi
    publish "$work/sagent.toml" "$config" 0600 keep
    publish "$work/sagent.env" "$env_file" 0600 keep
    if [ "$operation" = install ]; then stage 5 "Installing $manager service"; fi
    publish "$work/service" "$service_file" "$service_mode" keep
    if [ "$init" = systemd ]; then
        as_root systemctl daemon-reload || die 'Could not reload the systemd manager.'
    fi
}

update_binary() {
    stage 4 'Updating binary'
    # Sample service state after the download, just before publication.
    status=$(service_status)
    case "$status" in
        active|inactive|failed) ;;
        *) die "Cannot update while $service_name status is $status." ;;
    esac
    if [ "$status" = active ]; then
        backup=$(as_root mktemp -d /usr/local/bin/.sagent-rollback.XXXXXXXX)
        if ! as_root ln -- "$binary" "$backup/sagent"; then
            as_root rmdir "$backup"
            die 'Could not save the installed binary for rollback.'
        fi
    fi
    publish "$work/$asset" "$binary" 0755 replace
    stage 5 "Restarting $service_name if active"
    if [ "$status" = active ]; then
        if ! restart_service; then
            as_root mv -fT -- "$backup/sagent" "$binary" ||
                die "Restore $backup/sagent to $binary manually."
            as_root rmdir "$backup"
            logs
            if [ "$(service_status)" != active ]; then
                start_service || die 'Restored the previous binary, but startup failed.'
            fi
            die 'Restart failed. Restored the previous binary. Check the service log.'
        fi
        as_root rm -f -- "$backup/sagent"
        as_root rmdir "$backup"
    fi
    banner 'Update complete'
    printf '  Version:  %s -> %s\n  Service:  %s\n' "$previous" "$tag" "$(service_status)"
    logs
}

install_or_update() {
    if [ -f "$binary" ]; then
        operation=update
        stages=5
    else
        stages=6
    fi
    stage 1 'Checking system requirements and release'
    detect_host
    need curl dpkg sha256sum awk
    arch=$(dpkg --print-architecture)
    case "$arch" in
        amd64|arm64) ;;
        *) die "Unsupported architecture: $arch. Use AMD64 or ARM64." ;;
    esac
    printf '  Arch:     %s\n' "$arch"
    work=$(mktemp -d)
    fetch_release
    if [ "$operation" = update ]; then
        authorize
        check_paths
        safe_file "$config"
        safe_file "$env_file"
        installed=$(as_root sha256sum -- "$binary") || die "Could not read $binary."
        installed=${installed%% *}
        repair=no
        for path in "$service_file" "$config" "$env_file"; do
            if ! exists "$path"; then
                printf '[WARNING] Missing %s\n' "$path"
                repair=yes
            fi
        done
        if [ "$repair" = yes ] && [ "$(service_status)" = active ]; then
            die 'Restore the missing files before changing an active service.'
        fi
        if [ "$installed" = "$checksum" ] && as_root test -x "$binary"; then
            printf '\n  Installed:  %s\n  Available:  %s\n' "$tag" "$tag"
            printf '  Digest: sha256:%s\n\n[INFO] sagent is already up to date.\n' "$checksum"
            if [ "$repair" = yes ] && confirm 'Install the missing files?' yes; then
                find_service
                install_layout
                manual_setup
            fi
            return
        fi
        previous=$(installed_version)
        status=$(service_status)
        printf '\n  Installed:  %s\n  Available:  %s\n  Service:    %s\n\n' "$previous" "$tag" "$status"
        if ! confirm 'Update sagent and restart it if running?' yes; then
            printf '[INFO] Update cancelled.\n'
            return
        fi
        fetch_verified_binary
        find_service
        if [ "$repair" = yes ]; then
            install_layout
        fi
        update_binary
        if [ "$repair" = yes ]; then manual_setup; fi
        return
    fi

    fetch_verified_binary
    authorize
    check_paths
    if exists "$binary"; then
        die "Found $binary during installation. Run the installer again."
    fi
    safe_file "$config"
    safe_file "$env_file"
    find_service
    install_layout
    # Publish last so a failed setup can be retried as a fresh install.
    stage 6 'Installing binary'
    publish "$work/$asset" "$binary" 0755 keep
    banner 'Installation complete'
    setup_service
}

check_removal_paths() {
    if exists "$config_dir"; then
        safe_dir "$config_dir" 022
    fi
    if exists "$state_dir"; then
        safe_dir "$state_dir" 077
    fi
    mounts=$(as_root findmnt -rn -o TARGET) || die 'Could not inspect mounted filesystems.'
    [ -n "$mounts" ] || die 'Mount table is empty. Files were kept.'
    if ! printf '%s\n' "$mounts" | awk -v config="$config_dir" -v state="$state_dir" \
        -v binary="$binary" -v service="$service_file" '
            $0 == binary || $0 == service || $0 == config || $0 == state ||
                index($0, config "/") == 1 || index($0, state "/") == 1 { found = 1 }
            END { exit (found ? 1 : 0) }
        '; then
        die 'Unmount filesystems at or below the sagent paths before uninstalling.'
    fi
}

# Read the journal without printing its contents. Unknown or unreadable
# state is treated like pending recovery.
journal_guard='
    journal=$1/rotation.json
    if [ -e "$journal" ] || [ -L "$journal" ]; then
        if ! command -v jq >/dev/null 2>&1; then
            printf "[ERROR] Install jq to inspect the rotation journal before uninstalling.\n" >&2
            exit 1
        fi
        if [ -L "$journal" ] || [ ! -f "$journal" ] ||
            ! jq -es '\''length == 1 and (.[0] | type == "object" and has("pending") and .pending == null)'\'' \
                "$journal" >/dev/null 2>&1; then
            printf "[ERROR] Cannot confirm that %s has no pending rotation. Complete recovery before uninstalling.\n" "$journal" >&2
            exit 1
        fi
    fi
'

uninstall() {
    stages=3
    stage 1 'Checking uninstall targets'
    detect_host
    printf '\nPermanently remove these sagent paths and their contents?\n'
    printf '  %s\n' "$service_file" "$binary" "$config_dir" "$state_dir"
    if ! confirm 'Stop, disable, and uninstall sagent?' no; then
        printf 'Uninstall cancelled.\n'
        return
    fi

    authorize
    need findmnt awk
    check_paths
    check_removal_paths
    as_root sh -eu -c "$journal_guard" sh "$state_dir"
    find_service
    if [ -z "$found" ]; then
        if [ "$init" = systemd ]; then
            case "$(service_status)" in
                inactive|failed) ;;
                *) die 'Cannot confirm that the missing systemd service is stopped.' ;;
            esac
        elif exists /run/openrc/started/sagent || exists /run/openrc/starting/sagent ||
            exists /run/openrc/stopping/sagent; then
            die 'Restore the missing OpenRC script and stop sagent before uninstalling.'
        fi
    fi

    stage 2 "Stopping $service_name"
    if [ -n "$found" ]; then
        if [ "$init" = systemd ]; then
            as_root systemctl stop "$unit"
        else
            as_root rc-service --nodeps sagent stop
        fi || die 'Could not stop sagent. Files were kept.'
        case "$(service_status)" in
            inactive|failed) ;;
            *) die 'Cannot confirm that sagent stopped. Files were kept.' ;;
        esac
    fi

    stage 3 'Disabling the service and removing sagent files'
    check_removal_paths
    # Keep the same lock as sagent through the final journal check and removal.
    # A manually started sagent process can hold it even after the service stops.
    as_root sh -eu -c '
        if [ -d "$1" ]; then
            lock=$1/rotation.lock
            if [ -L "$lock" ] || { [ -e "$lock" ] && [ ! -f "$lock" ]; }; then
                printf "[ERROR] Unexpected rotation lock at %s.\n" "$lock" >&2
                exit 1
            fi
            umask 077
            exec 8>>"$lock"
            flock -n 8 || { printf "[ERROR] Another sagent process holds the rotation lock.\n" >&2; exit 1; }
        fi
    '"$journal_guard"'
        if [ -n "$7" ]; then
            if [ "$5" = systemd ]; then
                systemctl --no-reload disable "$6"
                systemctl --no-reload --runtime disable "$6"
            else
                services=$(LC_ALL=C rc-update show)
                runlevels=$(printf "%s\n" "$services" | awk '\''
                    $1 == "sagent" && $2 == "|" { for (i = 3; i <= NF; i++) print $i }
                '\'')
                set -f
                for runlevel in $runlevels; do
                    rc-update -- delete sagent "$runlevel"
                done
            fi
        fi
        rm -f -- "$2" "$3"
        if [ "$5" = systemd ] && [ -n "$7" ]; then
            systemctl daemon-reload
        fi
        rm -rf --one-file-system -- "$4" "$1"
    ' sh "$state_dir" "$binary" "$service_file" "$config_dir" "$init" "$unit" "$found" ||
        die 'Uninstall did not finish. Resolve the error and rerun uninstall.'
    banner 'Uninstall complete'
}

cleanup() {
    if [ -n "$work" ]; then
        rm -rf -- "$work"
    fi
}

main() {
    case "$#:${1:-}" in
        0:) operation=install ;;
        1:uninstall) operation=uninstall ;;
        1:-h|1:--help)
            printf 'Usage: sh install.sh [uninstall]\n'
            return ;;
        *) die 'Usage: sh install.sh [uninstall]' ;;
    esac
    # Open the controlling terminal independently of the piped script.
    if ! ( : </dev/tty ) 2>/dev/null; then
        die 'Run this installer from an interactive terminal.'
    fi
    exec 3<>/dev/tty
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    if [ "$operation" = uninstall ]; then
        uninstall
    else
        install_or_update
    fi
}

main "$@"
