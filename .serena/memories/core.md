# Core
- Single Rust binary. src/main.rs: JSON Reply; src/cli.rs: command definitions shared by parsing, schema, and preview; src/runner.rs: SSH execution; src/hosts/: inventory; src/files.rs: transfer; src/jobs/: durable jobs; src/management/: tunnels and keys.
- completed is not success; require zero exit_code and no error. running only acknowledges launch. unknown must never trigger blind mutation retries; local cancellation does not prove remote termination.
- SSH config is trusted executable input; verified known_hosts and noninteractive key/agent auth are required. Never weaken host verification.
- CLI and skills/vpsctl are separate installations/releases.
- Toolchain constraints: `mem:tech_stack`; change conventions: `mem:conventions`; runnable checks: `mem:suggested_commands`; delivery checks: `mem:task_completion`.
