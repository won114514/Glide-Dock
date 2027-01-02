#Requires -Version 7.0
<#
.SYNOPSIS
Run workspace tests, CI checks, or opt-in GPU tests on an interactive desktop.
.EXAMPLE
pwsh -File scripts/test.ps1 -Offline
.EXAMPLE
pwsh -File scripts/test.ps1 -Stage CI
.EXAMPLE
pwsh -File scripts/test.ps1 -Stage Render -Offline
#>
[CmdletBinding()]
param(
    [ValidateSet('Test', 'Rust', 'Scripts', 'CI', 'Render')]
    [string] $Stage = 'Test',
    [switch] $Offline
)

$ErrorActionPreference = 'Stop'

function Invoke-GlideCheck([string] $Tool, [string[]] $Arguments) {
    Write-Host ">> $Tool $Arguments"
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Tool $Arguments failed with exit code $LASTEXITCODE"
    }
}

function Invoke-GlideProbe([string] $Package, [string] $Name) {
    # Cargo exits successfully when a filter matches no tests. Require a
    # single successful libtest result for each fully qualified probe.
    Invoke-GlideCheck cargo @(
        'test', '--locked', '--profile', 'ci', '-p', $Package, '--',
        $Name, '--exact', '--ignored', '--test-threads=1', '--nocapture', '--color', 'never'
    ) | Tee-Object -Variable result
    if (@($result -match '^test result: ok\. 1 passed; 0 failed;').Count -ne 1) {
        throw "Expected one passing render probe for $Name"
    }
}

$previousOffline = $env:CARGO_NET_OFFLINE
$previousFault = $env:GLIDE_DOCK_GPU_TEST_FAULT
$previousOutput = $env:GLIDE_GLASS_OUTPUT
Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
try {
    if ($Offline) { $env:CARGO_NET_OFFLINE = 'true' }
    $env:GLIDE_DOCK_GPU_TEST_FAULT = $null

    if ($Stage -in 'Scripts', 'CI') {
        Invoke-GlideCheck node @('scripts/announcements.mjs', 'validate')
        $tests = @(Get-ChildItem -LiteralPath 'scripts/tests' -Filter '*.test.mjs' -File |
            Sort-Object Name | Select-Object -ExpandProperty FullName)
        if (!$tests.Count) { throw 'No Node test files found in scripts/tests' }
        Invoke-GlideCheck node (@('--test') + $tests)
    }

    if ($Stage -in 'Rust', 'CI') {
        Invoke-GlideCheck cargo @('fmt', '--all', '--', '--check')
        Invoke-GlideCheck cargo @(
            'clippy', '--locked', '--profile', 'ci', '--workspace', '--all-targets', '--', '-D', 'warnings'
        )
        Invoke-GlideCheck cargo @(
            'clippy', '--locked', '--profile', 'ci', '--all-targets',
            '-p', 'glide-dock', '-p', 'glide-settings', '-p', 'dock-platform-windows',
            '--features', 'glide-dock/store', '--', '-D', 'warnings'
        )
    }

    if ($Stage -in 'Test', 'Rust', 'CI') {
        Invoke-GlideCheck cargo @(
            'test', '--locked', '--profile', 'ci', '--workspace', '--', '--test-threads=1'
        )
    }

    if ($Stage -eq 'Render') {
        if (!$IsWindows -or ![Environment]::UserInteractive -or $env:GITHUB_ACTIONS) {
            throw 'Render needs an interactive Windows desktop with GPU composition.'
        }
        # Cargo starts each test binary in its package's directory.
        $output = $previousOutput ?? 'target/render-tests'
        $env:GLIDE_GLASS_OUTPUT = [IO.Path]::GetFullPath($output, $PWD.Path)
        Write-Host "Keep the test windows unobstructed. Output directory is $env:GLIDE_GLASS_OUTPUT"
        Invoke-GlideProbe dock-platform-windows 'glass::tests::probe_continuous_liquid_filter'
        Invoke-GlideProbe glide-dock 'app::render::glass::tests::probe_live_single_window'
        Invoke-GlideProbe glide-dock 'app::render::glass::tests::probe_live_single_window_lifecycle'
        Invoke-GlideProbe glide-dock 'preview::tests::verify_live_material'
        # Each injected fault must run in a fresh process.
        foreach ($fault in 'init', 'present', 'busy_all') {
            Write-Host "Injecting GPU fault $fault"
            $env:GLIDE_DOCK_GPU_TEST_FAULT = $fault
            Invoke-GlideProbe glide-dock 'app::render::glass::tests::probe_live_backdrop_fallback'
        }
    }
    Write-Host "$Stage passed."
} finally {
    $env:CARGO_NET_OFFLINE = $previousOffline
    $env:GLIDE_DOCK_GPU_TEST_FAULT = $previousFault
    $env:GLIDE_GLASS_OUTPUT = $previousOutput
    Pop-Location
}
