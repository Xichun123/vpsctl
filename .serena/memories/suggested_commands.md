# Suggested commands
- cargo build --locked --release ; target/release/vpsctl schema
- cargo fmt --check ; cargo clippy --locked --all-targets -- -D warnings ; cargo test --locked
- scripts/check-skill-package.sh requires skills CLI; validates isolated Skill installation, not CLI installation.
- Real SSH integration is opt-in isolated Linux root only: VPSCTL_INTEGRATION=1 cargo test --locked --test integration -- --ignored ; never use production SSH configuration.
