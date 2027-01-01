# List the available recipes.
[private]
default:
    @just --list

# Run all of the tests (unit and black box CLI ones).
test *args:
    cargo test --locked {{ args }}

# Check formatting, lints, docs, and unused dependencies.
lint:
    cargo fmt --all -- --check
    cargo clippy --all-targets --locked -- --deny=warnings
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
    cargo machete

# Audit dependencies, licenses, bans, and sources with cargo-deny.
deny:
    cargo deny check

# Format the code.
fmt:
    cargo fmt --all

# Everything CI checks (other than packaging).
check: lint deny test

# Build the PyPI distributions (wheel and sdist), and check them.
build:
    rm -rf dist
    uvx maturin build --release --locked --out dist
    uvx maturin sdist --out dist
    uvx twine check --strict dist/*

# Check the code builds with the minimum supported Rust version.
msrv:
    cargo +"$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[0].rust_version')" check --locked --all-targets
