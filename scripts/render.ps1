#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Dock', 'Settings', 'All')][string]$Scene = 'All',
    [string]$Output = 'target/render-gallery',
    [switch]$Offline,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::UserInteractive -or $env:GITHUB_ACTIONS) {
    throw 'Rendering requires an interactive Windows desktop.'
}
$root = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $root
try {
    $destination = [IO.Path]::GetFullPath($Output, $root)
    $packages = @()
    if ($Scene -ne 'Settings') { $packages += @('-p', 'glide-dock') }
    if ($Scene -ne 'Dock') { $packages += @('-p', 'glide-settings') }
    if (!$SkipBuild) {
        $flags = @('--locked', '--profile', 'ci')
        if ($Offline) { $flags += '--offline' }
        cargo build @flags @packages
        if ($LASTEXITCODE) { throw 'Preview build failed' }
    }
    # Never accept output left by an earlier run. Only copy completed PNGs.
    $scratch = Join-Path $root ('target/render-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $scratch | Out-Null
    Write-Host "Keep the preview stage unobstructed. Temporary output in $scratch"
    $required = @()
    if ($Scene -ne 'Settings') {
        & '.\target\ci\glide-dock.exe' --render-preview $scratch --preview-icons showcase | Out-Host
        if ($LASTEXITCODE) { throw 'Dock rendering failed' }
        $required += @('01-dock-dark.png','05-dock-menu.png','41-dock-liquid-glass-dark.png',
            '42-dock-liquid-glass-light.png','49-dock-liquid-diffusion.png','50-dock-liquid-live.png')
    }
    if ($Scene -ne 'Dock') {
        foreach ($mode in '--render-preview', '--render-liquid-preview') {
            & '.\target\ci\glide-settings.exe' $mode $scratch | Out-Host
            if ($LASTEXITCODE) { throw "Settings rendering failed for $mode" }
        }
        $required += @('11-settings-light.png','12-settings-dark.png',
            '51-settings-liquid-light.png','55-settings-liquid-dark.png','61-settings-tabs-dark.png')
    }
    $images = @(Get-ChildItem -LiteralPath $scratch -File -Filter '*.png' |
        Where-Object Name -Match '^\d{2}-[a-z0-9-]+\.png$')
    foreach ($file in $required) {
        if ($images.Name -notcontains $file) { throw "Missing preview $file" }
    }
    foreach ($image in $images) {
        $header = Get-Content -LiteralPath $image.FullName -AsByteStream -TotalCount 8
        if ([BitConverter]::ToString($header) -ne '89-50-4E-47-0D-0A-1A-0A') {
            throw "Invalid PNG $($image.Name)"
        }
    }
    New-Item -ItemType Directory -Path $destination -Force | Out-Null
    foreach ($image in $images) {
        Move-Item -LiteralPath $image.FullName -Destination (Join-Path $destination $image.Name) -Force
    }
    # Only remove this run's directory if it is empty.
    if (!(Get-ChildItem -LiteralPath $scratch -Force)) {
        [IO.Directory]::Delete($scratch, $false)
    }
    Write-Host "Rendered $($images.Count) images to $destination"
} finally {
    Pop-Location
}
