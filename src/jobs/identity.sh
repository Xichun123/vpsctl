identity() {
    [ -r /proc/sys/kernel/random/boot_id ] && [ -r "/proc/$1/stat" ] || return 1
    boot_id=$(cat /proc/sys/kernel/random/boot_id) || return 1
    proc=$(cat "/proc/$1/stat") || return 1
    proc=${proc##*) }
    set -- $proc
    [ "$1" != Z ] && [ "$1" != X ] || return 1
    [ "$#" -ge 20 ] || return 1
    shift 19
    printf '%s %s\n' "$boot_id" "$1"
}
