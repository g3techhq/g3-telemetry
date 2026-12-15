set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

default:
    @just --list

setup:
    lefthook install

format:
    cargo fmt --all

format-check:
    cargo fmt --all -- --check

check:
    cargo check --all-targets

lint-strict:
    cargo clippy --all-targets --no-deps -- -D warnings

test:
    cargo nextest run
    cargo test --doc

spell:
    typos

security:
    cargo deny check

pre-push: format-check check lint-strict test spell

quality: pre-push

package-check:
    cargo package --allow-dirty --list

ci: quality security package-check
