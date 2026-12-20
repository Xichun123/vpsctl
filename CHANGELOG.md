# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.0] - 2026-12-20

### Added

- `exec --job-id <32hex>` (with `--detach`) for crash-recoverable job submission (`JOB_ALREADY_EXISTS` on duplicate ID) and `job list <host> [--limit]` for listing remote detached jobs newest-first.
- `cluster --cwd <dir>` and structured batch results (`data.summary` + `data.results[]`).
- Read-only local preflight checks in `--dry-run` (`data.checks`, `data.issues`, `data.warnings`, `data.not_checked`, returning `PREFLIGHT_FAILED` on local blockers without modifying files or connecting).
- Compact `usage` signatures in `schema` / `--help` outputs (including root and group command listings) and actionable, zero-secret-leak `INVALID_ARGUMENT` messages with `error.field`, valid subcommand listings, and static usage hints.
- Runtime control-socket directory fallback (`$XDG_RUNTIME_DIR` / `/tmp/vpsctl-t-<uid>`) when `$HOME` exceeds the 100-byte Unix socket path limit, plus parsed `data.pid` on active `tunnel status`.
- `host show --raw` opt-in flag for full `ssh -G` stdout, and `job output --raw` opt-in flag for forcing `output_base64` on valid UTF-8 chunks.

### Changed

- **Breaking contract improvements for AI agents:**
  - Removed redundant top-level `list` and `find` aliases (use `host list` and `host find`); made global options (`--ssh-config`, `--timeout`, `--max-output`, `--dry-run`) position-independent and rejected conflicting `--version` / `--dry-run` combinations.
  - Set safe finite default `--timeout` to `60s` (was `0`) and default `--max-output` to `65536` bytes per stream (was `262144`).
  - Reordered top-level JSON `Reply` fields so `status`, `exit_code`, `error`, `truncated`, `next`, and `data` always serialize before `stdout` and `stderr`.
  - Updated `schema` to emit `global_options` only at root (omitting repeated globals from subcommand schemas), hid duplicate `help` from root listings while keeping `vpsctl help` as an alias, and added `summary`, `usage`, `returns`, `errors`, `notes`, and `example`.
  - Decoupled `job status` query success from remote job exit code: successful queries exit `0` and report `data.state` (`running`, `completed`, `failed`, `unknown`) and `data.job_exit_code`, emitting `next.argv` to `job output` on failed jobs.
  - Replaced `truncated` pagination overload in `job output` with `data.has_more`, omitting `output_base64` on valid UTF-8 unless `--raw` is passed (binary chunks auto-include `output_base64` and `data.binary: true`).
  - Made `host show` return compact structured `data.resolved` (`hostname`, `user`, `port`, `proxyjump`, `identitiesonly`, `forwardagent`, `identityfile`) and `defined_in_config` by default without dumping full raw `ssh -G` stdout unless `--raw` is set.
  - Updated the bundled Agent Skill (`skills/vpsctl/`) and README to match `v0.6.0`.

### Fixed

- `host delete` now removes preceding `# vpsctl-labels:` comments so deleted hosts' labels do not graft onto the next host block.
- `safe_dir` now accepts canonical OS system symlinks (`/tmp`, `/var`, `/etc`) on macOS and Linux.
- `tunnel start` cleans up orphaned SSH control masters (`-O exit`) and removes stale state when `-O forward` fails (`TUNNEL_FORWARD_FAILED`, `data.cleaned_up`), `tunnel stop` reports `TUNNEL_STOP_FAILED`, `tunnel status` reports inactive tunnels with CLI exit `0` and `data.active: false`, and tunnel `next.argv` preserves explicit `--timeout`.
- Routed `key verify` and `tunnel start` through SSH diagnostic capture (`-E`) and expanded connection failure classification (`Permission denied (`, `Too many authentication failures`, `UNPROTECTED PRIVATE KEY FILE`, `Operation timed out`, `Connection timed out`, `Network is unreachable`, `No address associated with hostname`).
- Classified single-file transfer and remote source probe failures cleanly (`REMOTE_NOT_FOUND`, `NONREGULAR_SOURCE`, `DESTINATION_EXISTS`, `NONREGULAR_TARGET`, `SIZE_MISMATCH`, `CHECKSUM_MISMATCH`, `TRANSFER_FAILED`, `data.committed`) and preserved source `stderr` / `source_error` on dual-failure `transfer`; mapped remote `key` errors to `UNSAFE_STORAGE`, `LOCKED`, `BACKUP_NOT_FOUND`, `ALREADY_EXISTS` with `data.changed` / `data.restored`.

## [0.5.1] - 2026-12-12

### Changed

- Rewrote the Agent Skill in Chinese around common requests. It distinguishes offline previews from execution, resumes checks by job ID after a disconnect, and separates log retrieval from deployment success.
- Updated Rust dependencies while retaining streaming SHA-256 verification. Added a download regression test for files ending in a partial block.
- Updated GitHub Actions artifact handling and grouped dependency updates. Only tested, lockfile-only Cargo patch upgrades qualify for automatic merging.

## [0.5.0] - 2026-12-12

### Changed

- Migrated the CLI, test suite and release builds to Rust. Kept system OpenSSH, JSON results, remote job records, explicit transfer overwrites and the existing install asset names.
- Require a field for `host update`, reject duplicate options, and require complete nonempty UTF-8 scripts before execution.

### Added

- `schema` and command-specific JSON help share argument definitions with execution. Global `--dry-run` validates arguments without opening files, consuming script input or contacting a host.
- `next.action` and optional `next.argv` guide agents through validation errors, job reconciliation, log pagination and partial batch failure without replaying writes.
- Updated the Agent Skill to check capabilities, preview changes, and verify follow-up requests. Upgrade the executable before using the new Skill.
- Release binaries, installer and checksums now have GitHub build provenance verified before publication.

## [0.4.0] - 2026-09-09

### Added

- Durable remote jobs with `exec --detach`, explicit job IDs, status reconciliation, and byte-cursor output with lossless base64 data.
- Checksum-verified atomic single-file transfers, explicit overwrite control, and rsync 3+ recursive/resumable transfers.
- Agent Skill package compatible with the Agent Skills specification and the `skills` CLI.
- Linux/macOS Go CI, checksum-verified GitHub Release binaries, and an opt-in isolated Linux OpenSSH integration test.
- Separate CLI installer (`scripts/install.sh`) that writes `~/.local/bin/vpsctl` without installing Skills.
- Standard GitHub community health files and contribution guidance.

### Changed

- **Breaking 0.4.0 rewrite:** Go 1.26.0 standard library plus system OpenSSH, supporting local Linux/macOS and remote Linux. Install a Release binary or build with `go build -o dist/vpsctl .`.
- Agent-only JSON for every response: `status`, nullable `exit_code`, `stdout`, `stderr`, `error`, `truncated`, and optional `data`; empty streams are retained and `success` is removed.
- Key/ssh-agent authentication only, no prompts, and strict pre-provisioned verified `known_hosts` rather than accepting unknown keys.
- `exec` handles both reads and authorized writes, with explicit remote `--cwd`. Global duration-based `--timeout` limits local waiting only; uncertain remote outcomes must be reconciled, never blindly retried.
- Host editing uses explicit `--alias` and conservative config handling; cluster execution requires explicit hosts and numeric parallelism.
- Server-to-server transfer streams one file through the local machine. Tunnels use OpenSSH control masters with explicit host/ID operations; key rollback requires a specific backup ID.

### Fixed

- Isolate script input from child stdin so read/cat cannot silently consume later commands; separate OpenSSH client diagnostics from remote stderr before classifying failures.
- Publish key backups atomically so interrupted copies cannot be used for rollback; preserve default OpenSSH configuration behavior for tunnels.
- Match OpenSSH comment and escape parsing when scanning Includes; refuse unsafe host edits without changing existing identity paths.
- Reject directory/nonregular single-file targets and use exact-target atomic commits; keep checksum protocol responses independent of display output limits.
- Add regression checks for all eight audit findings and extend isolated Linux SSH integration coverage.

### Removed

- Python packaging/runtime and third-party runtime libraries; password authentication, vpsctl connection daemon, and automatic reconnect/retry workflows.
- Legacy command flags and response contracts, including host create/export and environment/tag filters, transfer direct/hybrid modes, tunnel stop-all, and key deploy/migrate.
- Project profiles, recorded changes, remote snapshots, local context, and SQLite state storage (`project`, `apply`, `change`, `refresh`, and `context`). Existing local databases are left untouched.
- Legacy SSH configuration migration, annotation, and repair (`config`), plus system inventory collection (`inventory refresh`).

## [0.3.0] - 2026-08-02

### Added

- Unified `vpsctl` command for SSH host management, command execution, transfers, tunnels, clusters, and key management.
- Local project profiles, remote state snapshots, compact Agent context, and explicit refresh operations.
- Recorded project mutations through `vpsctl apply` and supplemental change journal entries.

[Unreleased]: https://github.com/Xichun123/vpsctl/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/Xichun123/vpsctl/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/Xichun123/vpsctl/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/Xichun123/vpsctl/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/Xichun123/vpsctl/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/Xichun123/vpsctl/releases/tag/v0.3.0
