for tool in nohup setsid base64; do
    command -v "$tool" >/dev/null 2>&1 || die 47 "missing $tool"
done
[ -r /proc/sys/kernel/random/boot_id ] || die 47 'Linux procfs is required'
mkdir "$dir" || die 46 'job ID already exists; refusing duplicate launch'
cd "$dir" || die 46 'cannot enter job directory'
printf '%s' {script} | base64 -d > script || die 46 'cannot store job input'
printf '%s' {worker} | base64 -d > worker || die 46 'cannot store job input'
: > log || die 46 'cannot create job log'
nohup setsid sh worker "$dir" </dev/null >/dev/null 2>&1 &
attempt=0
while [ "$attempt" -lt 5 ]; do
    if [ -f ready ]; then printf 'started\n'; exit 0; fi
    sleep 1
    attempt=$((attempt+1))
done
die 48 'launch not acknowledged; reconcile this job ID before retrying'
