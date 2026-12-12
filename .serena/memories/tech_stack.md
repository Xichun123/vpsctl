# Tech stack
- Stable Rust with Cargo.lock; system OpenSSH instead of an in-process SSH dependency. Remote shell helpers are embedded in the binary.
- Local Linux/macOS; remote Linux POSIX sh/GNU coreutils. Durable jobs require procfs, setsid, nohup/base64; recursive/resumable transfer requires rsync 3+ at both ends.
