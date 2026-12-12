umask 077
die() { printf '%s\n' "$2" >&2; exit "$1"; }
case "$HOME" in /*) ;; *) die 46 'HOME must be absolute';; esac
[ -d "$HOME" ] && [ ! -L "$HOME" ] || die 46 'unsafe HOME'
root=$HOME
for component in .local state vpsctl jobs; do
    root=$root/$component
    [ ! -L "$root" ] || die 46 'symlink in job storage'
    if [ ! -d "$root" ]; then
        mkdir "$root" 2>/dev/null || [ -d "$root" ] || die 46 'cannot create job storage'
    fi
    [ ! -L "$root" ] && [ -d "$root" ] || die 46 'unsafe job storage'
    [ "$(stat -c %u "$root")" = "$(id -u)" ] || die 46 'job storage must belong to this user'
    case "$(stat -c %a "$root")" in
        *[2367][0-7]|*[0-7][2367]) die 46 'job storage is writable by other users';;
    esac
done
