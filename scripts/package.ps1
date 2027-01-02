param(
    [switch]$SkipBuild,
    [ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9._-]*$')][string]$StageSuffix,
    [string]$SettingsExe,
    [string]$OutputRoot,
    [switch]$IncludePreview
)
# Builds a runnable distribution from the selected binaries.
# The package contains the Rust Dock and its documentation. The standalone
# native GPUI installer is built separately by build-installer.ps1.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$versionLine = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $versionLine) { throw 'Cannot read the workspace version from Cargo.toml' }
$version = $versionLine.Matches[0].Groups[1].Value
$local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if ([string]::IsNullOrWhiteSpace($local)) { throw 'LOCALAPPDATA is unavailable' }
$stageRoot = if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    Join-Path $local 'Glide-Dock'
} else {
    [IO.Path]::GetFullPath($OutputRoot)
}
$stageName = "Glide-Dock-v$version"
if (-not [string]::IsNullOrWhiteSpace($StageSuffix)) { $stageName = "$stageName-$StageSuffix" }
$stage = Join-Path $stageRoot $stageName
if (-not $SkipBuild) {
    Write-Host "Building Glide-Dock $version..."
    cargo build --locked --release --no-default-features -p glide-dock -p glide-settings | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
} else {
    Write-Host "Packaging prebuilt Glide-Dock $version..."
}
$settingsSource = if ([string]::IsNullOrWhiteSpace($SettingsExe)) { Join-Path $root 'target\release\glide-settings.exe' } else { [IO.Path]::GetFullPath($SettingsExe) }
if (-not (Test-Path -LiteralPath (Join-Path $root 'target\release\glide-dock.exe'))) { throw 'Rust release output is missing target\release\glide-dock.exe' }
if (-not (Test-Path -LiteralPath $settingsSource)) { throw "Rust settings output is missing: $settingsSource" }
if (Test-Path -LiteralPath $stage) {
    $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
    $resolvedRoot = (Resolve-Path -LiteralPath $stageRoot).Path
    $prefix = $resolvedRoot.TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $resolvedStage.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { throw "Refusing to delete a stage directory outside ${stageRoot}: $resolvedStage" }
    Remove-Item -LiteralPath $resolvedStage -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item -LiteralPath 'target\release\glide-dock.exe' -Destination (Join-Path $stage 'glide-dock.exe') -Force
Copy-Item -LiteralPath $settingsSource -Destination (Join-Path $stage 'glide-settings.exe') -Force
Copy-Item -LiteralPath 'README.md' -Destination (Join-Path $stage 'README.md') -Force
New-Item -ItemType Directory -Force -Path (Join-Path $stage 'docs') | Out-Null
Copy-Item -Path 'docs\*.md' -Destination (Join-Path $stage 'docs') -Force
Copy-Item -LiteralPath 'docs\releases' -Destination (Join-Path $stage 'docs\releases') -Recurse
$gallery = Join-Path $stage 'preview'
New-Item -ItemType Directory -Path $gallery -Force | Out-Null
if ($IncludePreview) {
    Get-ChildItem -LiteralPath 'preview' -File |
        Where-Object { $_.Name -match '^\d{2}-[a-z0-9-]+\.(png|gif)$' -or $_.Name -eq 'README.md' } |
        ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $gallery }
} else {
    Copy-Item -LiteralPath 'preview\50-dock-liquid-live.png' -Destination $gallery
    '[Glide-Dock preview gallery](https://github.com/won114514/Glide-Dock/tree/main/preview)' |
        Set-Content -LiteralPath (Join-Path $gallery 'README.md') -Encoding UTF8
}
$shortcutIconDestination = Join-Path $stage 'assets\brand\03-Windows-ICO'
New-Item -ItemType Directory -Force -Path $shortcutIconDestination | Out-Null
Copy-Item -LiteralPath 'assets\brand\03-Windows-ICO\Glide-Dock-FullColor.ico' -Destination (Join-Path $shortcutIconDestination 'Glide-Dock-FullColor.ico') -Force
# UI images in settings-ui/installer are embedded at compile time; only the shortcut ICO
# is read from disk at runtime. Optional fonts are fetched into assets\fonts\.
Copy-Item -LiteralPath 'LICENSE-MIT' -Destination (Join-Path $stage 'LICENSE-MIT') -Force
Copy-Item -LiteralPath 'LICENSE-APACHE' -Destination (Join-Path $stage 'LICENSE-APACHE') -Force
@"
Glide-Dock v$version
Build: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
Runtime: Windows 10 1809+ / Windows 11 x64
Installer: standalone Rust + GPUI (no WebView2 or .NET runtime required)
Dock: Rust + Win32, GPUI settings (no .NET runtime required)

Run this folder from a normal user directory. Do not run the build output
directly from a sandboxed/Low-integrity workspace.
"@ | Set-Content -LiteralPath (Join-Path $stage 'VERSION.txt') -Encoding UTF8
function Assert-MediumIntegrity([string] $Path) {
    if (-not (Test-Path -LiteralPath $Path)) { throw "Missing file for integrity check: $Path" }
    $acl = & icacls $Path 2>&1
    if ($LASTEXITCODE -ne 0) { throw "icacls failed for ${Path}: $acl" }
    if (($acl | Out-String) -match 'Low Mandatory Level|低强制级别|低完整性|Низкий обязательный уровень') { throw "Refusing to package a Low-integrity executable: $Path" }
}
Assert-MediumIntegrity (Join-Path $stage 'glide-dock.exe')
Assert-MediumIntegrity (Join-Path $stage 'glide-settings.exe')
$zip = Join-Path $stageRoot "$stageName-payload.zip"
if (Test-Path -LiteralPath $zip) {
    $resolvedZip = [IO.Path]::GetFullPath($zip)
    $resolvedRoot = [IO.Path]::GetFullPath($stageRoot).TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $resolvedZip.StartsWith($resolvedRoot, [StringComparison]::OrdinalIgnoreCase)) { throw "Refusing to delete a payload outside ${stageRoot}: $resolvedZip" }
    Remove-Item -LiteralPath $resolvedZip -Force
}
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
Write-Host "Payload:  $zip"
Write-Host "Folder:   $stage"
