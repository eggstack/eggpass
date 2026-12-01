# Updating

```sh
eggpass update            # install the latest published release
eggpass update 0.1.0      # install an exact version
eggpass update --check    # show the proposed update without changing anything
```

`eggpass update` verifies a release before replacing the binary. It does not
restart a running server. Restart manually when you are ready; restarting ends
active streams.

## Installers

The Bash installer supports the published Linux and macOS targets:

```sh
curl -fsSL https://github.com/eggstack/eggpass/releases/latest/download/install.sh | bash
curl -fsSL https://github.com/eggstack/eggpass/releases/download/vX.Y.Z/install.sh | bash -s -- --version X.Y.Z
```

On Windows, download the release script and run it in PowerShell 5.1 or later:

```powershell
$installer = Join-Path $env:TEMP "eggpass-install.ps1"
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/eggstack/eggpass/releases/latest/download/install.ps1" -OutFile $installer
& $installer
```

For a pinned Windows release, change the script URL to the matching `vX.Y.Z`
tag and pass `-Version X.Y.Z`.

Both installers verify the published SHA-256 sidecar and the candidate's exact
`eggpass --version` identity before installing. Bash needs `curl` and
`sha256sum` or `shasum`. Prebuilt installs do not need Rust.

| Mode | Destination |
| --- | --- |
| Unix, default | `~/.local/bin` |
| Unix, `--system` | `/usr/local/bin` |
| Windows, default | `%LOCALAPPDATA%\Eggpass` |
| Windows, `-System` | `%ProgramFiles%\Eggpass` |

System installs need an already elevated shell; neither installer launches
elevation. In the default Unix mode, the Bash installer appends one bounded
PATH block to a Bash or Zsh profile when `~/.local/bin` is missing from PATH.
Pass `--no-shell-profile` to skip it. On Windows, add the install directory to
`PATH` yourself, or for the current session:

```powershell
$env:Path = "$env:LOCALAPPDATA\Eggpass;$env:Path"
```

If the exact GitHub binary asset answers HTTP 404, both installers fall back to
staging that exact version with Cargo
(`cargo install --locked --version =X.Y.Z`). A just-published version can take a
moment to reach crates.io, so retry later. Any other transport or verification
failure stops without fallback.

## Installation-aware updates

The updater preserves the installation method:

- A binary installed by the Eggpass installer is self-managed. It uses Eggup's
  release-manifest transaction, including exact size and digest checks,
  candidate identity validation, lock ownership, atomic commit, and rollback.
- A Cargo-managed install is updated by Cargo only when `.crates.toml` proves
  the root, installed version, package, and default crates.io source. The
  updater resolves an exact Eggpass release from GitHub, then requests that
  exact version with `--locked --force --root`; it never replaces a
  Cargo-owned binary directly. If crates.io has not indexed the version yet,
  retry later. No older or floating version is used.
- On Windows, the running executable cannot be safely replaced by an
  in-process Cargo update, so Eggpass prints the exact Cargo command to run
  after it exits.

If ownership or source cannot be established, the updater refuses mutation. On
a successful Cargo update it re-reads Cargo's record and runs the installed
`eggpass --version`; success is reported only when both identify the requested
release.

Only a positively identified default crates.io install is eligible for
automatic Cargo delegation. Cargo's package record remains authoritative for
its root and source. A local path, Git, or alternate-registry install stays
manual: update it with the original Cargo source options. Eggpass never
switches such an install to crates.io.

`--check` does not mutate any installation.

## Integrity limit

The SHA-256 check detects corruption or a mismatch with the manifest. It does
not prove who published the manifest or the binary. Releases are not signed by
this update process.

## Exact versions and rollback

An exact version selects one published release, but `eggpass update` refuses to
downgrade a running build. To install an older stable release, use that
release's pinned installer URL and version instead. The updater does not delete
or overwrite published releases.

To reinstall from the current repository checkout instead:

```sh
cargo install --path . --locked --force
```
