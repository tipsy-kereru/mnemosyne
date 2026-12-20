# Building mnemosyne

From v0.21 the default Cargo build produces the CLI, MCP server and loopback HTTP server in a single executable with bundled SQLite. Install stable Rust and a C compiler for SQLite and Tree-sitter. Neither Python nor maturin is a build prerequisite.

```sh
cargo test --locked --manifest-path mnemosyne-core/Cargo.toml
bash scripts/build_binary.sh
build/mnemosyne --version
bash scripts/gen_native_manpages.sh build/mnemosyne build/man
```

Alternatively `cargo build --locked --release --manifest-path mnemosyne-core/Cargo.toml --bin mnemosyne` writes to `mnemosyne-core/target/release/` unless `CARGO_TARGET_DIR` is set. `cargo install --locked --path mnemosyne-core` installs into Cargo's bin directory.

## Windows build and runtime

Use the MSVC Rust toolchain, Visual Studio C++ build tools and Windows SDK. Use Git Bash for the scripts, or invoke Cargo directly from PowerShell. The output is `mnemosyne.exe`. See [installation and application control](BINARY_INSTALL.md#windows-smart-app-control).

## Release checks

The release workflow checks the Cargo dependency tree, runs Rust tests and packages native binaries. After building, CI uses Python as an independent compatibility test client, not a runtime. `python scripts/smoke_binary.py build/mnemosyne --version 0.21.0` relocates the executable and tests HTTP, lifecycle and a loopback model. `scripts/smoke_native.py` also checks database interoperability with the optional Python package. Build the PyO3 adapter separately with maturin using the crate's `host-sqlite` configuration, never alongside bundled SQLite.
