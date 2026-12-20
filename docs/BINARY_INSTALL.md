# Installing mnemosyne

Use [GitHub Releases](https://github.com/tipsy-kereru/mnemosyne/releases) v0.21.0 or newer. The executable needs neither Python nor a companion archive. Installers verify the binary against `SHA256SUMS.txt`. For independent provenance verification check the signed checksum list with cosign against the repository's release workflow identity and GitHub Actions issuer before installing manually.

## Linux x86_64 and macOS arm64

```sh
curl -fsSL https://github.com/tipsy-kereru/mnemosyne/releases/latest/download/install.sh -o install.sh
sh install.sh
```

Default: `~/.local/bin`. Add it to PATH. Use `--version 0.21.0` to pin, `--force` to replace. Manual assets: `mnemosyne-linux-x86_64` and `mnemosyne-darwin-arm64`; rename to `mnemosyne` and `chmod +x`.

## Windows x86_64

```powershell
Invoke-WebRequest https://github.com/tipsy-kereru/mnemosyne/releases/latest/download/install.ps1 -OutFile install.ps1
./install.ps1
```

Installs `mnemosyne-windows-x86_64.exe` as `%LOCALAPPDATA%\Programs\mnemosyne\mnemosyne.exe` and updates user PATH. Open a new terminal. Stop running servers before `-Force`. Both installers accept `MNEMOSYNE_INSTALL_DIR` and `MNEMOSYNE_FORCE=1`.

### Windows Smart App Control

A checksum is not an Authenticode signature. If policy blocks the binary, keep protection enabled and use a permitted [local build](BINARY_BUILD.md) or WSL2 with the Linux asset.

## First run and upgrades

Check `mnemosyne --version` and `where.exe mnemosyne` or `command -v mnemosyne`. Old venv launchers can shadow the executable. Replace MCP client commands with the absolute executable and arguments `mcp serve --db-path FILE`. Restart clients. Never delete shared library directories when removing an older bundle.

Use `mnemosyne graph init --db-path graph.db` for a new graph only. Installation does not migrate existing databases. Set `mnemosyne config set graph.db_path ABSOLUTE_PATH` for reads. For writes pass `--db-path` explicitly. Run `mnemosyne serve start --db-path graph.db` on a trusted machine only; the loopback API has no user authentication.

Network features including updates and URL ingestion require curl. For optional model extraction set `MNEMOSYNE_LLM=local`, `MNEMOSYNE_LLM_BASE_URL` and `MNEMOSYNE_LLM_MODEL` only for a trusted endpoint. [Native usage](RUST_CORE_GUIDE.md). The separate Python package exposes `mnemosyne-python`, not `mnemosyne`.
