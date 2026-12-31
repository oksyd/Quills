set shell := ["bash", "-euo", "pipefail", "-c"]

patch:
    cargo release patch --no-publish --execute

ci:
    cargo fmt --check
    cargo check --all-targets --all-features --locked
    cargo check --no-default-features --locked
    cargo clippy --all-targets --all-features --locked -- -D warnings
    cargo nextest run --all-features --locked
