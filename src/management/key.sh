set -eu
umask 077
[ -n "${HOME:-}" ] || { echo 'HOME is unset' >&2; exit 1; }
cd "$HOME"
[ ! -L .ssh ] || { echo 'refusing symlink .ssh' >&2; exit 41; }
if [ ! -e .ssh ]; then mkdir .ssh; fi
[ -d .ssh ] || exit 41
chmod 700 .ssh
cd .ssh
mkdir .vpsctl-key-lock 2>/dev/null || { echo 'key management locked; inspect .ssh/.vpsctl-key-lock before removing' >&2; exit 42; }
tmp=''
trap 'if [ -n "$tmp" ]; then rm -f "$tmp"; fi; rm -f .vpsctl-key-lock/backup; rmdir .vpsctl-key-lock' 0
trap 'exit 130' 1 2 15
[ ! -L authorized_keys ] || { echo 'refusing symlink authorized_keys' >&2; exit 41; }
[ ! -e authorized_keys ] || [ -f authorized_keys ] || exit 41
[ ! -L .vpsctl-key-backups ] || exit 41
if [ ! -e .vpsctl-key-backups ]; then mkdir .vpsctl-key-backups; fi
[ -d .vpsctl-key-backups ] || exit 41
chmod 700 .vpsctl-key-backups
tmp=.vpsctl-key-lock/authorized_keys
if [ "$action" = rollback ]; then
 [ ! -L "$backup" ] && [ -f "$backup" ] || { echo 'explicit backup does not exist or is unsafe' >&2; exit 43; }
 cp "$backup" "$tmp"
 chmod 600 "$tmp"
 mv -f "$tmp" authorized_keys
 tmp=''
 printf 'restored\n'
 exit 0
fi
[ ! -e "$backup" ] && [ ! -L "$backup" ] || { echo 'backup ID already exists' >&2; exit 44; }
if [ -f authorized_keys ]; then cp authorized_keys "$tmp"; else : > "$tmp"; fi
cp "$tmp" .vpsctl-key-lock/backup
chmod 600 .vpsctl-key-lock/backup
mv .vpsctl-key-lock/backup "$backup"
if awk -v key="$material" -v kind="$kind" '
 /^[[:space:]]*#/ {next}
 {
  n=0; word=""; quoted=0; escaped=0
  for (i=1;i<=length($0)+1;i++) {
   c=substr($0,i,1)
   if (escaped) {word=word c; escaped=0; continue}
   if (c=="\\") {escaped=1; word=word c; continue}
   if (c=="\"") {quoted=!quoted; word=word c; continue}
   if ((!quoted && c ~ /[[:space:]]/) || c=="") {
    if (word!="") {part[++n]=word; word=""; if(n==3) break}
   } else word=word c
  }
  if ((part[1]==kind && part[2]==key) || (part[2]==kind && part[3]==key)) found=1
  for (j in part) delete part[j]
 }
 END {exit !found}' "$tmp"; then
 printf 'already present\n'
else
 printf '\n%s %s\n' "$kind" "$material" >> "$tmp"
 printf 'added\n'
fi
chmod 600 "$tmp"
mv -f "$tmp" authorized_keys
tmp=''
