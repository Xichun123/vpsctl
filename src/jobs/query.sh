[ ! -L "$dir" ] || die 46 'symlink job directory'
[ -d "$dir" ] || die 44 'job does not exist'
cd "$dir" || die 46 'cannot enter job directory'
for file in ready exit log; do
    [ ! -L "$file" ] || die 46 'symlink job file'
    if [ -e "$file" ]; then [ -f "$file" ] || die 46 'nonregular job file'; fi
done

if [ "$action" = status ]; then
    if [ -f exit ]; then
        rc=$(cat exit)
        case "$rc" in ''|*[!0-9]*) die 46 'invalid completion record';; esac
        [ "$rc" -le 255 ] || die 46 'invalid completion record'
        printf 'completed %s\n' "$rc"
    elif [ -f ready ]; then
        read -r pid boot start < ready
        case "$pid" in ''|*[!0-9]*) die 46 'invalid worker record';; esac
        now=$(identity "$pid")
        if [ "$now" = "$boot $start" ]; then printf 'running\n'; else printf 'unknown\n'; fi
    else
        printf 'unknown\n'
    fi
else
    [ -f log ] || die 44 'job log does not exist'
    size=$(wc -c < log) || die 46 'cannot measure log'
    [ "$cursor" -le "$size" ] || die 45 'cursor exceeds log size'
    count=$((size-cursor))
    [ "$count" -le "$limit" ] || count=$limit
    printf '%s %s\n' "$size" "$count"
    dd if=log bs=65536 skip="$cursor" count="$count" iflag=skip_bytes,count_bytes 2>/dev/null | base64
fi
