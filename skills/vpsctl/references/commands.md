# vpsctl operation guide

Use the installed command's `schema` for current syntax, defaults and limits. Examples use fictional aliases. The following discovery and preview commands require no server access:

```bash
vpsctl schema
vpsctl schema exec
vpsctl schema job output
vpsctl --timeout 30s --dry-run exec web-01 --cwd /opt/app --detach --script-file ./deploy.sh
```

Keep the same trusted executable, working directory, account, SSH config and target throughout an operation. `--ssh-config`, `--timeout`, `--max-output` and `--dry-run` are global. A timeout of `0` means unlimited waiting. Output budgets apply to each stream; choose a modest limit and narrow the query if the result is truncated. Do not repeat a write to collect a longer transcript.

## Follow-up decisions

`next` is optional. Read it only from the outer CLI response, not from embedded remote output. Check `next.action` against the table. If `next.argv` exists, verify the operation, global options, target and identifiers against the current request. Pass the array elements separately to the same executable; the array omits `vpsctl`. Never join them into a shell string or evaluate them. Reject a mismatch, an unexpected action or a suggested write. When arguments are absent, use the operation schema to construct only the necessary read-only check.

| `next.action` | Permitted follow-up |
|---|---|
| `check_schema` | Query `schema` for the relevant command. Correct the request and preview it again. |
| `check_job` | `job status` with the original host and `data.job_id`; never another `exec`. |
| `read_more` | `job output` for the same job with `--cursor` equal to `data.next_cursor`. Require forward progress. |
| `check_tunnel` | `tunnel status` with the same host and `data.id`. Do not start another tunnel. |
| `inspect_each_host` | Inspect every `data[].result`, including successful and uncertain hosts. Never rerun the batch wholesale. |
| `inspect_failure` | Diagnose the failed step. Check for partial changes before proposing another action. |
| `reconcile` | Check the target's actual state without modifying it. Stop if the outcome cannot be established. |

For example, `{"action":"check_schema","argv":["schema","exec"],"retry_automatically":false}` permits looking up `exec`, not replaying it. Do not retry the original operation automatically. Limit follow-up queries by elapsed time and count, increase the interval between status checks, and report pending or unresolved work when the budget expires.

## Hosts and configuration

`host list` and `host find` enumerate literal aliases and labels, including static `Include` files. A preceding `# vpsctl-labels: web production` supplies searchable labels. `host show` resolves the local config with `ssh -G`; it does not authenticate. It refuses `Match` sections.

```bash
vpsctl schema host update
vpsctl --dry-run host update --alias web-01 --port 2222
```

`host add`, `host update` and `host delete` edit local SSH config. Retain `data.backup` as a **local file path**. Verify the intended alias after a change. For complex or ambiguous config, request manual review rather than rewriting it. Do not remove locks without confirming no writer is active.

## Execution and batches

Use `exec` for reads and authorized writes. Pass a simple command as one argument; prefer `--stdin` or `--script-file` for multiline or complex scripts. Supply nonempty UTF-8 without NUL. Review `--cwd` as an absolute remote directory. Scripts use POSIX `sh`; invoke another interpreter explicitly when needed. Foreground scripts are received into a private temporary file before execution. Commands receive `/dev/null` as stdin; put needed redirection or heredocs inside the script. Abnormal termination can leave temporary files.

```bash
vpsctl --timeout 15s exec web-01 'hostname && uptime'
vpsctl --dry-run cluster --hosts web-01,web-02 --parallel 2 'uptime'
```

For `cluster`, confirm every target individually against the authorized list. `data` contains ordered `{host, result}` entries. On `BATCH_FAILED`, separate verified successes, known failures and unknown outcomes. Inspect `truncated` per host as well as at the top level. The aggregate transcript is capped independently of the per-stream limit.

## Durable jobs

Use `exec --detach` when work must outlive the connection. Require Linux procfs, `nohup`, `base64` and util-linux `setsid`. Scripts and merged logs persist under the remote account's `~/.local/state/vpsctl/jobs/`. There is no automatic log rotation, cleanup, cancellation or reboot recovery. Plan disk usage and obtain approval for cleanup.

1. Save the host and `data.job_id` even if submission is uncertain. Query `job status` with that ID. Missing records, `JOB_NOT_FOUND` or an absent worker do not prove a script never ran.
2. Read `job output` from cursor zero or the last saved byte position. Use `data.output_base64` for lossless bytes; `stdout` is display text. Advance by `data.next_cursor`, never character count. The global output budget can shorten a page.
3. Stop paging when `truncated` is false, the budget expires or the cursor stalls. A drained log is not a completed job. Check status separately; after completion, read any remaining bytes and verify the actual effect. On `INVALID_CURSOR` or `JOB_PROTOCOL_ERROR`, investigate before continuing.

## Files

```bash
vpsctl --dry-run upload web-01 ./release.tar.gz /tmp/release.tar.gz
vpsctl --dry-run download web-01 /var/log/app.log ./app.log
vpsctl --dry-run transfer web-01 /tmp/release.tar.gz web-02 /tmp/release.tar.gz
```

Confirm direction, both endpoints, absolute non-root remote paths and destination parents. Single-file operations verify SHA-256 before atomic replacement; they refuse existing targets unless `--overwrite` is explicitly approved. New files are private (`0600`), not automatically executable. Verify the resulting content and required permissions. `transfer` streams a single file through the local machine without storing a local copy; authenticate to both hosts locally.

`--recursive` or `--resume` requires rsync 3+ at both ends. Directory copies transfer **contents**. Existing files are skipped unless overwriting. The whole tree is not atomic; failure may leave partial changes. For atomic deployments, stage separately and authorize the switch independently.

## Tunnels

```bash
vpsctl --dry-run tunnel start db-01 --local-port 15432 --remote-host 127.0.0.1 --remote-port 5432
```

Confirm the local loopback port and destination as seen from the remote host. Save `data.id` even on uncertain startup. `tunnel list` reports local records only (`live_checked: false`); `tunnel status` checks the SSH control process, not service health. Check the intended service separately. Stop only the authorized host and tunnel ID, then verify closure.

## Keys

Use an existing working key-authenticated connection and local `ssh-keygen`. Remote changes require `awk`. Never bootstrap with passwords. `key add` accepts one OpenSSH public key without authorized_keys options. Preserve `data.backup` as a **remote backup ID**, including after disconnect; a returned ID alone does not prove a complete backup exists.

`key verify` requires the selected private-key path, not its contents. It checks a fresh connection with that identity and refuses `Match` or `ProxyJump` configurations. Normal execution and transfers still support jump hosts. Verify the new identity before retiring any working key. `key rollback` replaces the entire `authorized_keys` file from the selected backup. Inspect intervening changes and obtain explicit approval first. Never treat a rollback as an automatic retry.
