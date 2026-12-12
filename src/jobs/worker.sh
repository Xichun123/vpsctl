umask 077
dir=$1
cd "$dir" || exit 1
stamp=$(identity $$) || exit 1
printf '%s %s\n' "$$" "$stamp" > ready.tmp && mv ready.tmp ready || exit 1
(cd "$HOME" && sh "$dir/script" < /dev/null) >> log 2>&1
rc=$?
printf '%s\n' "$rc" > exit.tmp && mv exit.tmp exit
