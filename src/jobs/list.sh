for entry in "$root"/*; do
    [ -e "$entry" ] || continue
    [ ! -L "$entry" ] && [ -d "$entry" ] || continue
    id=${entry##*/}
    case "$id" in
        [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]) ;;
        *) continue ;;
    esac
    state=unknown
    rc=-
    if [ ! -L "$entry/exit" ] && [ -f "$entry/exit" ]; then
        val=$(cat "$entry/exit")
        case "$val" in
            ''|*[!0-9]*) state=unknown ;;
            *)
                if [ "$val" -le 255 ]; then
                    rc=$val
                    if [ "$val" -eq 0 ]; then state=completed; else state=failed; fi
                fi
                ;;
        esac
    elif [ ! -L "$entry/ready" ] && [ -f "$entry/ready" ]; then
        read -r pid boot start < "$entry/ready"
        case "$pid" in
            ''|*[!0-9]*) state=unknown ;;
            *)
                now=$(identity "$pid") || now=''
                if [ "$now" = "$boot $start" ]; then state=running; else state=unknown; fi
                ;;
        esac
    fi
    log_bytes=0
    if [ ! -L "$entry/log" ] && [ -f "$entry/log" ]; then
        log_bytes=$(wc -c < "$entry/log") || log_bytes=0
    fi
    mtime=$(stat -c %Y "$entry") || mtime=0
    printf '%s %s %s %s %s\n' "$id" "$state" "$rc" "$log_bytes" "$mtime"
done
