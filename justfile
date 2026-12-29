# List the available recipes.
default:
    @just --list

# Run all of the tests (unit and black box CLI ones).
test *args:
    cargo test --locked {{ args }}

# Check formatting and lints.
lint:
    cargo fmt --check
    cargo clippy --all-targets --locked -- --deny=warnings

# Format the code.
fmt:
    cargo fmt

# Everything CI checks (other than packaging).
check: lint test

# Build the PyPI distributions (wheel and sdist), and check them.
build:
    rm -rf dist
    uvx maturin build --release --locked --out dist
    uvx maturin sdist --out dist
    uvx twine check --strict dist/*

# Audit dependencies for known vulnerabilities (needs `cargo install cargo-audit`).
audit:
    cargo audit

# Check the code builds with the minimum supported Rust version.
msrv:
    cargo +$(sed -n 's/^rust-version = "\(.*\)"$/\1/p' Cargo.toml) check --locked --all-targets
