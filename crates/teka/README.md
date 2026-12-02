# Teka Rust SDK

[![crates.io](https://img.shields.io/crates/v/teka)](https://crates.io/crates/teka)
[![docs.rs](https://img.shields.io/docsrs/teka)](https://docs.rs/teka)
[![MSRV](https://img.shields.io/crates/msrv/teka)](https://crates.io/crates/teka)
[![downloads](https://img.shields.io/crates/d/teka)](https://crates.io/crates/teka)
[![license](https://img.shields.io/crates/l/teka)](LICENSE)
[![dependencies](https://deps.rs/crate/teka/latest/status.svg)](https://deps.rs/crate/teka/latest)

Rust integration for Teka applications, devices and signed TPK files.

```toml
[dependencies]
teka = "0.2.0"
```

- The default `app` feature provides registration, resource leases, startup and HTTP/WebSocket helpers through `teka::app`.
- `teka::declare_app_runtime!("my-app")` declares an app-local runtime module.
- Enable `client` for the blocking device session client under `teka::client`; pass credentials explicitly.
- Enable `tpk` for packing, reading, streaming and verifying signed packages under `teka::tpk`.
- Disable default features when only device or TPK APIs are needed:

```toml
teka = { version = "0.2.0", default-features = false, features = ["client"] }
```

## Test an SDK branch in your app

To try unreleased changes, add a Cargo patch to your application's workspace-root `Cargo.toml`. Set `branch` to the SDK branch you want to test.

```toml
[patch.crates-io]
teka = { git = "https://github.com/ouster-lidar/teka-sdk", branch = "main" }
```

Run `cargo update -p teka` and commit `Cargo.lock` to pin the resolved commit for Cargo and Nix builds. Run the same command to pick up later branch changes. To return to a published release, remove the patch, set the dependency version, and run `cargo update -p teka` again.

## External app executables

Install the lifecycle runner separately from the development CLI:

```sh
cargo install teka --version 0.2.0 --bin teka-runner --locked
teka-runner my-app tcp 8000 python3 server.py
```

See [runner usage](teka-runner.md) for lifecycle and resource behavior.

## Build requirements

- The `tpk` feature requires a C toolchain and uses RustCrypto and ring for cryptography.
- To verify UKIs, put `sbverify` (Linux) or `osslsigncode` (macOS) on `PATH`.

## Interoperability tests

- The TPK interoperability tests require OpenSSL development headers and libraries.

Licensed under BSD-3-Clause; see [LICENSE](LICENSE).
