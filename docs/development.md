# Development & Build Guide

## Prerequisites

- **Rust**: 1.88 or newer (edition 2024)
- **OS**: macOS (for the GPUI desktop app and code-signed `.app` bundle)
- **Xcode**: Required only when building the iOS companion in `mobile/Chat/`

## Running Locally

```sh
cargo run
```

For faster local release-grade builds, `Cargo.toml` defines a `local` profile with parallel codegen and incremental compilation:

```sh
cargo build --profile local
```

## Installing as a macOS App

To build, code-sign, and install `Chat.app` into `/Applications`:

```sh
./scripts/install-app.sh
```

The script signs the bundle with a certificate from your macOS keychain so permissions persist across rebuilds:

- Run `./scripts/install-app.sh --choose-identity` once to select a signing certificate (saved to `.signing-identity`, which is gitignored).
- Set `CHAT_SIGN_IDENTITY` to override the saved identity for a single build.
- Set `CHAT_INSTALL_DIR` to install into a directory other than `/Applications`.

## Testing

Run the unit and GPUI end-to-end test suite:

```sh
cargo test --bin chat
```

Specific suites can be targeted by module name, for example:

```sh
cargo test --bin chat theme::tests
cargo test --bin chat borrowed_launcher
```

`scripts/mock-agent.py` provides a stand-in ACP agent for end-to-end tests.

## Database Migrations

Create a new timestamped SQLite migration under `migrations/`:

```sh
./scripts/new-migration.sh my_migration_name
```

## GitHub Releases

Push a version tag (`v*`, such as `v0.1.0`) or run the **Release** workflow manually in GitHub Actions to build `Chat.app` on `macos-latest` and publish `.dmg`, `.zip`, and `SHA256SUMS.txt` assets to GitHub Releases.

## Environment Variables

| Variable | Default | Purpose |
|---|---|---|
| `CHAT_CONFIG_DIR` | macOS Application Support | Overrides where settings, SQLite DB, and `remote.json` are stored |
| `CHAT_THEME` | System appearance | Pins `dark` or `light` appearance for testing |
| `CHAT_REDUCE_MOTION` | Unset | Disables UI animations when set |
| `CHAT_ACP_LOG` | Unset | Enables ACP protocol logging |
| `CHAT_LSP_LOG` | Unset | Enables LSP client logging |
| `CHAT_INSTALL_DIR` | `/Applications` | Overrides `./scripts/install-app.sh` install destination |
| `CHAT_SIGN_IDENTITY` | `.signing-identity` | Overrides code-signing identity for a single build |
