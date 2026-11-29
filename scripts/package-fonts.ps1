param([string]$OutputDirectory, [string]$Tag)
# Archives each font package listed in assets/fonts/catalog.json for Release upload
# and writes Glide-Dock-fonts-manifest.json with exact byte counts and SHA-256 digests.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

if ([string]::IsNullOrWhiteSpace($Tag)) {
    $versionLine = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $versionLine) { throw 'Cannot read workspace version from Cargo.toml' }
    $Tag = 'v' + $versionLine.Matches[0].Groups[1].Value
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if ([string]::IsNullOrWhiteSpace($local)) { throw 'LOCALAPPDATA is unavailable' }
    $OutputDirectory = Join-Path $local 'Glide-Dock\fonts'
}

$out = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Force -Path $out | Out-Null

$catalogPath = Join-Path $root 'assets\fonts\catalog.json'
if (-not (Test-Path -LiteralPath $catalogPath)) {
    Write-Host "Skipping font packaging: $catalogPath not found."
    exit 0
}

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$7z = Get-Command 7z -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1
if (-not $7z -and (Test-Path -LiteralPath 'C:\Program Files\7-Zip\7z.exe')) {
    $7z = 'C:\Program Files\7-Zip\7z.exe'
}
$zipCompressionLevel = if ([Enum]::IsDefined([System.IO.Compression.CompressionLevel], 'SmallestSize')) {
    [System.IO.Compression.CompressionLevel]::SmallestSize
} else {
    [System.IO.Compression.CompressionLevel]::Optimal
}

$catalog = Get-Content -LiteralPath $catalogPath -Raw -Encoding UTF8 | ConvertFrom-Json
$manifestEntries = @()

foreach ($entry in $catalog) {
    $fontDir = Join-Path $root (Join-Path 'assets\fonts' $entry.dir)
    if (-not (Test-Path -LiteralPath $fontDir)) { continue }

    $filesToPack = New-Object System.Collections.Generic.List[string]
    $complete = $true
    foreach ($file in $entry.files) {
        $candidate = Join-Path $fontDir $file
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            $complete = $false
            break
        }
        $filesToPack.Add($candidate)
    }
    if (-not $complete -or $filesToPack.Count -eq 0) { continue }

    $licensePath = Join-Path $fontDir 'LICENSE.txt'
    if (Test-Path -LiteralPath $licensePath -PathType Leaf) {
        $filesToPack.Add($licensePath)
    }

    $archiveName = "Glide-Dock-font-$($entry.id).zip"
    $archivePath = Join-Path $out $archiveName
    if (Test-Path -LiteralPath $archivePath) {
        Remove-Item -LiteralPath $archivePath -Force
    }

    if ($7z) {
        # Use 7-Zip Ultra Deflate (method 8, 15 passes, 258 fast bytes) for smallest standard ZIP size.
        $stageDir = Join-Path $out (".stage-$($entry.id)")
        if (Test-Path -LiteralPath $stageDir) { Remove-Item -LiteralPath $stageDir -Recurse -Force }
        New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
        try {
            foreach ($sourceFile in $filesToPack) {
                Copy-Item -LiteralPath $sourceFile -Destination (Join-Path $stageDir ([IO.Path]::GetFileName($sourceFile))) -Force
            }
            & $7z a -tzip -mx=9 -mm=Deflate -mfb=258 -mpass=15 $archivePath (Join-Path $stageDir '*') | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "7z compression failed for $archiveName ($LASTEXITCODE)" }
        } finally {
            if (Test-Path -LiteralPath $stageDir) { Remove-Item -LiteralPath $stageDir -Recurse -Force }
        }
    } else {
        $zip = [System.IO.Compression.ZipFile]::Open($archivePath, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($sourceFile in $filesToPack) {
                $entryName = [IO.Path]::GetFileName($sourceFile)
                [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $zip,
                    $sourceFile,
                    $entryName,
                    $zipCompressionLevel
                ) | Out-Null
            }
        } finally {
            $zip.Dispose()
        }
    }

    $info = Get-Item -LiteralPath $archivePath
    $hash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $manifestEntries += [PSCustomObject]@{
        id            = $entry.id
        dir           = $entry.dir
        archive       = $archiveName
        archive_bytes = [int64]$info.Length
        sha256        = $hash
    }
}

if ($manifestEntries.Count -eq 0) {
    Write-Host 'No font binaries found under assets/fonts; skipped font manifest.'
    exit 0
}

$manifest = [PSCustomObject]@{
    version = 1
    tag     = $Tag
    fonts   = $manifestEntries
}
$manifestPath = Join-Path $out 'Glide-Dock-fonts-manifest.json'
$json = $manifest | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($manifestPath, $json + "`n", [System.Text.UTF8Encoding]::new($false))
Write-Host ("Packaged $($manifestEntries.Count) font archives into $out ($Tag)")
