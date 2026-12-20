# Glide-Dock installer

## Native Slint interface

The standalone installer and uninstaller are built exclusively with Slint 1.19.
Both share `wizard.slint`, `interactions.slint`, `operation-stage.slint`, the
Rust worker protocol, and the bundled lightweight UI font subset
`Glide Setup Sans` (400/500, SIL OFL 1.1 in `installer/assets/fonts/`). No
WebView2 Runtime, .NET, or Node.js is required to build or run them. Windows 11
DWM rounded corners are applied in `src/native.rs`.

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

For a read-only layout preview, set `$env:GLIDE_SETUP_PREVIEW = '0'` before
running `cargo run -p glide-setup`. Use `0`, `1`, `apps`, `fonts` or `2` to
preview each installation page. Use `initial`, `checking`, `catalog-pending` and
`pending` for the activity indicators. Other views include `legal`, `update`,
`uninstall`, `confirm`, `progress`, `done` and `failed`. Use `transition`,
`update-transition`, `remove-transition` or `warning` to exercise the progress
and completion animation in a single window. Set `GLIDE_PREVIEW_DARK=1` to
inspect dark mode. The `scan` view reads real local applications and icons. The
`cloud` view requests the remote font catalog. All other previews use sample
data. No preview dispatches install, update or uninstall operations. Clear the
variable with `Remove-Item Env:GLIDE_SETUP_PREVIEW` afterwards. Release builds
ignore it.

## Online bootstrapper (`bootstrapper/`)

The companion online bootstrapper (`glide-bootstrap` → `Glide-Dock-WebSetup.exe`,
~`0.54 MiB` with ThinLTO) is distributed as a static file on the official
homepage (`Glide-dock-homepage/public/Glide-Dock-WebSetup.exe`), not in
GitHub/CNB Releases. It is a pure Win32 + Direct2D/DirectWrite executable that
mirrors the compact `OperationStage` (`640×480`) layout. It queries release
metadata and `.sha256` from CNB/GitHub, waits for explicit user confirmation
(`确认下载` / `继续下载`) or launches a verified cached installer immediately
(`启动安装`), downloads with HTTP Range resume into
`%LOCALAPPDATA%\Glide-Dock\Updates\`, verifies SHA-256, and auto-launches the
downloaded `Setup.exe`.

```powershell
.\scripts\build-bootstrap.ps1 -OutputDirectory .\dist\bootstrap
# Copy Glide-Dock-WebSetup.exe and .sha256 to Glide-dock-homepage/public/ when updating.
```

## Startup, integrity, and runtime

The build explicitly sets and verifies a Medium integrity label on the generated
installer, including outputs placed in a Low-integrity workspace. It preserves
the file's access rules and does not change directory permissions. If this step
fails, the build stops before publishing a checksum. The wizard opens by
double-clicking without elevation. Installing or maintaining an all-user
installation can still request UAC when the operation begins.

The installer, uninstaller, online bootstrapper, installed Dock, and Slint
settings UI require neither WebView2 nor .NET. Optional font packages are hosted
in the standalone `won114514/fonts` repository and fetched on demand from cloud
Releases (only the `Glide Setup Sans` 400/500 UI subset is bundled in
`installer/assets/fonts/`; no `catalog.json` is embedded in the Dock or installer
payload). The executables are not code signed, so Windows SmartScreen may warn
about locally built releases.
