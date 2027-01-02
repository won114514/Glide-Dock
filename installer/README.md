# Glide-Dock installer

## GPUI windows

Setup, the standalone uninstaller and WebSetup share `crates/dock-ui` with the
settings center. Setup uses `installer/src/native.rs` for its window,
`native/install.rs` for installation choices and `native/monitor.rs` for worker
progress. The installer and uninstaller use `native/geometry.rs` to resize the
window around its current center during page transitions. The window stays
inside the monitor work area. Windows reduced motion skips the transition.
GPUI provides the Windows manifest. The build scripts embed the icon.

Choose a Windows scope to open the one-click install page. The current-user
default is `%LOCALAPPDATA%\Programs\Glide-Dock`. All users defaults to
`%ProgramFiles%\Glide-Dock` and requests elevation at installation time.
Expand the location control to type or paste the exact installation path.
The folder picker selects a parent directory and appends `Glide-Dock` unless
the selected folder already has that name. Restore default returns to the
selected scope's original path. Setup checks the destination and free space
again before writing files. Updates use the registered
scope and location. Theme, fonts and startup preferences belong to the Dock.

The standalone uninstaller excludes the installation paths at compile time.
The confirmation screen keeps personal data by default. When requested,
cleanup runs under the initiating account after successful removal.

To keep the offline package compact, builds use `[profile.installer]`
(`opt-level = "z"`, `lto = "thin"`, `codegen-units = 4`, `panic = "abort"`,
inheriting `strip = true`), export embedded blobs as `pub static` (avoiding
duplicate copies), and zip-compress the embedded `glide-uninstall.exe`
(transparently extracted by `write_uninstaller`).

Use these commands from the repository root to test and build:

```powershell
cargo clippy --locked -p glide-setup -p glide-uninstall --all-targets -- -D warnings
cargo test --locked -p glide-setup -p glide-uninstall
.\scripts\build-installer.ps1 -OutputDirectory .\dist\installer
```

The resulting `Glide-Dock-v<version>-Setup.exe` and matching `.sha256` file are
written to `%LOCALAPPDATA%\Glide-Dock\installer`, or to the directory passed
with `-OutputDirectory` (for example `dist\installer` in CI). The intermediate
payload copy is removed after writing the installer and checksum. An existing
payload can be supplied through `GLIDE_DOCK_PAYLOAD_ZIP`.

The optional Windows desktop test drives each flow in a single hidden window
using synthetic operation results. It checks intermediate frames, final
client sizes, and center alignment through expansion, confirmation, retry,
and completion. Run `cargo test -p glide-setup hidden_setup_windows -- --ignored`.
Set `GLIDE_SETUP_TEST_OUTPUT` to a local directory to save the test frames.

## Online bootstrapper

The website distributes `Glide-Dock-WebSetup.exe` separately. It retrieves
release metadata and checksums from CNB or GitHub, supports HTTP Range
resume in `%LOCALAPPDATA%\Glide-Dock\Updates\` and verifies the cached
installer again before opening it.

```powershell
.\scripts\build-bootstrap.ps1 -OutputDirectory .\dist\bootstrap
```

## Startup, integrity, and runtime

The build explicitly sets and verifies a Medium integrity label on the generated
installer, including outputs placed in a Low-integrity workspace. It preserves
the file's access rules and does not change directory permissions. If this step
fails, the build stops before publishing a checksum. The wizard opens by
double-clicking without elevation. Installing or maintaining an all-user
installation can still request UAC when the operation begins.

The installer, uninstaller, online bootstrapper, installed Dock, and GPUI
settings UI require neither WebView2 nor .NET. The settings center can fetch
optional fonts from `won114514/fonts`. The executables are not code signed, so Windows SmartScreen may warn
about locally built releases.
