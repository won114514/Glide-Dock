param([string]$OutputDirectory, [switch]$SkipBuild, [string]$SignThumbprint, [string]$IdentityFile)
# Builds the Microsoft Store MSIX package (store feature, runFullTrust).
# The Store re-signs the package after certification; -SignThumbprint is only
# for local sideloading tests with a self-signed certificate whose subject
# matches the Partner Center Publisher value.
# -SkipBuild assumes target\release already contains a build made with
# --features glide-dock/store (see docs/RELEASING.md).
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$versionLine = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $versionLine) { throw 'Cannot read the workspace version from Cargo.toml' }
$version = $versionLine.Matches[0].Groups[1].Value
$local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if ([string]::IsNullOrWhiteSpace($local)) { throw 'LOCALAPPDATA is unavailable' }
$stageRoot = Join-Path $local 'Glide-Dock'
$output = if ([string]::IsNullOrWhiteSpace($OutputDirectory)) { Join-Path $stageRoot 'msix' } else { [IO.Path]::GetFullPath($OutputDirectory) }
$identityPath = if ([string]::IsNullOrWhiteSpace($IdentityFile)) { Join-Path $PSScriptRoot 'store-identity.json' } else { [IO.Path]::GetFullPath($IdentityFile) }
if (-not (Test-Path -LiteralPath $identityPath)) { throw "Store identity file is missing: $identityPath" }
$identity = Get-Content -LiteralPath $identityPath -Raw | ConvertFrom-Json
foreach ($field in 'IdentityName', 'Publisher', 'PublisherDisplayName', 'DisplayName') {
    if ([string]::IsNullOrWhiteSpace($identity.$field)) { throw "store-identity.json is missing '$field'" }
}
if ($identity.IdentityName -like 'REPLACE_*' -or $identity.Publisher -like 'CN=00000000*') {
    throw 'store-identity.json still has placeholder values. Reserve the app name in Partner Center and copy the product identity values (see docs/RELEASING.md).'
}
if (-not $SkipBuild) {
    Write-Host "Building Glide-Dock $version (store feature)..."
    cargo build --locked --release --no-default-features -p glide-dock -p glide-settings --features glide-dock/store | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}
# A dedicated stage keeps the MSIX build from touching the default portable
# distribution, which may be running or built without the store feature.
& (Join-Path $PSScriptRoot 'package.ps1') -SkipBuild -StageSuffix 'msix'
if ($LASTEXITCODE -ne 0) { throw "package.ps1 failed with exit code $LASTEXITCODE" }
$stage = Join-Path $stageRoot "Glide-Dock-v$version-msix"
$layout = Join-Path $stageRoot "msix-layout-v$version"
if (Test-Path -LiteralPath $layout) {
    $resolvedLayout = (Resolve-Path -LiteralPath $layout).Path
    $resolvedRoot = (Resolve-Path -LiteralPath $stageRoot).Path
    $prefix = $resolvedRoot.TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $resolvedLayout.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { throw "Refusing to delete a layout outside ${stageRoot}: $resolvedLayout" }
    Remove-Item -LiteralPath $resolvedLayout -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $layout | Out-Null
Copy-Item -Path (Join-Path $stage '*') -Destination $layout -Recurse -Force
@"
Glide-Dock v$version (Microsoft Store)
Build: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
Runtime: Windows 10 1809+ / Windows 11 x64
Channel: Microsoft Store (MSIX, runFullTrust)
Updates are delivered by the Microsoft Store.
"@ | Set-Content -LiteralPath (Join-Path $layout 'VERSION.txt') -Encoding UTF8
$template = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'msix\AppxManifest.template.xml') -Raw -Encoding UTF8
$manifest = $template.Replace('@@IDENTITY_NAME@@', $identity.IdentityName).Replace('@@PUBLISHER@@', $identity.Publisher).Replace('@@PUBLISHER_DISPLAY_NAME@@', $identity.PublisherDisplayName).Replace('@@DISPLAY_NAME@@', $identity.DisplayName).Replace('@@VERSION@@', $version)
Set-Content -LiteralPath (Join-Path $layout 'AppxManifest.xml') -Value $manifest -Encoding UTF8
# Manifest logos live in StoreAssets to avoid colliding with the packaged
# lowercase assets folder on case-insensitive NTFS.
Add-Type -AssemblyName System.Drawing
$brand = Join-Path $root 'assets\brand\02-App-Icons\FullColor'
$storeAssets = Join-Path $layout 'StoreAssets'
New-Item -ItemType Directory -Force -Path $storeAssets | Out-Null
function New-StoreLogo([string]$Source, [int]$Size, [string]$Name) {
    $exact = Join-Path $brand "Glide-Dock-FullColor-${Size}x${Size}.png"
    $destination = Join-Path $storeAssets $Name
    if (Test-Path -LiteralPath $exact) {
        Copy-Item -LiteralPath $exact -Destination $destination -Force
        return
    }
    if (-not (Test-Path -LiteralPath $Source)) { throw "Brand icon is missing: $Source" }
    $image = [System.Drawing.Image]::FromFile($Source)
    try {
        $bitmap = New-Object System.Drawing.Bitmap $Size, $Size
        try {
            $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
            try {
                $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
                $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
                $graphics.DrawImage($image, 0, 0, $Size, $Size)
            } finally { $graphics.Dispose() }
            $bitmap.Save($destination, [System.Drawing.Imaging.ImageFormat]::Png)
        } finally { $bitmap.Dispose() }
    } finally { $image.Dispose() }
}
New-StoreLogo (Join-Path $brand 'Glide-Dock-FullColor-48x48.png') 44 'Square44x44Logo.png'
New-StoreLogo (Join-Path $brand 'Glide-Dock-FullColor-256x256.png') 150 'Square150x150Logo.png'
New-StoreLogo (Join-Path $brand 'Glide-Dock-FullColor-64x64.png') 50 'StoreLogo.png'
# Scale/targetsize qualifiers: the shell resolves assets per DPI (e.g. 125%
# looks for scale-125); unscaled-only assets fall back to broken rendering.
$sourceIcon = Join-Path $brand 'Glide-Dock-FullColor-1024x1024.png'
foreach ($spec in @(@{ Name = 'Square44x44Logo'; Base = 44 }, @{ Name = 'Square150x150Logo'; Base = 150 }, @{ Name = 'StoreLogo'; Base = 50 })) {
    foreach ($scale in 100, 125, 150, 200, 400) {
        $size = [int][math]::Round($spec.Base * $scale / 100)
        New-StoreLogo $sourceIcon $size ($spec.Name + ".scale-$scale.png")
    }
}
# Standard Windows 10/11 targetsize matrix across 100%-400% DPI and taskbar
# themes: plated default, dark/default unplated, and light-taskbar unplated.
$targetSizes = 16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256
foreach ($size in $targetSizes) {
    New-StoreLogo $sourceIcon $size ("Square44x44Logo.targetsize-$size.png")
    New-StoreLogo $sourceIcon $size ("Square44x44Logo.targetsize-${size}_altform-unplated.png")
    New-StoreLogo $sourceIcon $size ("Square44x44Logo.targetsize-${size}_altform-lightunplated.png")
}
$makeappx = $env:MAKEAPPX_PATH
if ([string]::IsNullOrWhiteSpace($makeappx)) {
    $candidate = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\makeappx.exe' -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $candidate) { throw 'makeappx.exe was not found. Install the Windows SDK or set MAKEAPPX_PATH.' }
    $makeappx = $candidate.FullName
}
if (-not (Test-Path -LiteralPath $makeappx)) { throw "makeappx.exe is missing: $makeappx" }
$makepri = Join-Path (Split-Path $makeappx -Parent) 'makepri.exe'
if (-not (Test-Path -LiteralPath $makepri)) { throw "makepri.exe is missing next to makeappx: $makepri" }
# Generate a unified resources.pri outside $layout so Windows Shell/MRT resolves
# scale/targetsize/altform-unplated qualifiers instead of plating Square44x44Logo.png.
$priConfig = Join-Path $stageRoot "priconfig-v$version.xml"
$priOutput = Join-Path $layout 'resources.pri'
try {
    & $makepri createconfig /cf $priConfig /dq zh-CN /pv 10.0.0 /o | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "makepri createconfig failed with exit code $LASTEXITCODE" }
    [xml]$priXml = Get-Content -LiteralPath $priConfig -Raw -Encoding UTF8
    $packaging = $priXml.SelectSingleNode('/resources/packaging')
    if ($packaging) {
        [void]$packaging.ParentNode.RemoveChild($packaging)
    }
    $priXml.Save($priConfig)
    & $makepri new /pr $layout /cf $priConfig /mn (Join-Path $layout 'AppxManifest.xml') /of $priOutput /o | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "makepri new failed with exit code $LASTEXITCODE" }
    if (-not (Test-Path -LiteralPath $priOutput)) { throw "resources.pri was not created: $priOutput" }
} finally {
    Remove-Item -LiteralPath $priConfig -Force -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Force -Path $output | Out-Null
$msix = Join-Path $output "Glide-Dock-v$version-x64.msix"
Write-Host "Packing MSIX with $makeappx..."
& $makeappx pack /o /p $msix /d $layout | Out-Host
if ($LASTEXITCODE -ne 0) { throw "makeappx pack failed with exit code $LASTEXITCODE" }
if (-not [string]::IsNullOrWhiteSpace($SignThumbprint)) {
    $signtool = Join-Path (Split-Path $makeappx -Parent) 'signtool.exe'
    if (-not (Test-Path -LiteralPath $signtool)) { throw "signtool.exe is missing next to makeappx: $signtool" }
    & $signtool sign /fd SHA256 /a /sha1 $SignThumbprint $msix | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "signtool sign failed with exit code $LASTEXITCODE" }
}
$size = [math]::Round((Get-Item -LiteralPath $msix).Length / 1MB, 1)
Write-Host "MSIX:   $msix ($size MB)"
Write-Host "Layout: $layout"
