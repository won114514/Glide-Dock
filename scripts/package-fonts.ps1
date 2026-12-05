param(
    [string]$OutputDirectory,
    [string]$Tag,
    [string]$CacheDirectory,
    [switch]$NoCache,
    [switch]$Force,
    [switch]$RequireAll,
    [switch]$AllowCacheWithoutSource,
    [switch]$VerifyCacheOnly
)
# Archives each font package listed in assets/fonts/catalog.json for Release upload
# and writes Glide-Dock-fonts-manifest.json with exact byte counts and SHA-256 digests.
# Unchanged font archives are reused from CacheDirectory across builds.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

if ([string]::IsNullOrWhiteSpace($Tag)) {
    $versionLine = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $versionLine) { throw 'Cannot read workspace version from Cargo.toml' }
    $Tag = 'v' + $versionLine.Matches[0].Groups[1].Value
}

$local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if (-not $VerifyCacheOnly) {
    if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
        if ([string]::IsNullOrWhiteSpace($local)) { throw 'LOCALAPPDATA is unavailable' }
        $OutputDirectory = Join-Path $local 'Glide-Dock\fonts'
    }
    $out = [IO.Path]::GetFullPath($OutputDirectory)
    New-Item -ItemType Directory -Force -Path $out | Out-Null
} else {
    $out = $null
}

$cacheDir = $null
if (-not $NoCache) {
    if ([string]::IsNullOrWhiteSpace($CacheDirectory)) {
        if (-not [string]::IsNullOrWhiteSpace($local)) {
            $CacheDirectory = Join-Path $local 'Glide-Dock\font-cache'
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($CacheDirectory)) {
        $cacheDir = [IO.Path]::GetFullPath($CacheDirectory)
        if ($out -and [string]::Equals($out, $cacheDir, [StringComparison]::OrdinalIgnoreCase)) {
            throw "CacheDirectory ('$cacheDir') must be distinct from OutputDirectory ('$out')."
        }
        if (-not $VerifyCacheOnly) {
            New-Item -ItemType Directory -Force -Path $cacheDir | Out-Null
        }
    }
}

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
$packerRecipeVersion = 'v1'
$packerSignature = if ($7z) {
    "7z:tzip:mx9:Deflate:mfb258:mpass15:$packerRecipeVersion"
} else {
    "dotnet:${zipCompressionLevel}:$packerRecipeVersion"
}

function Get-FileSha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-SourceFileSpecs([string[]]$FilePaths) {
    $specs = New-Object System.Collections.Generic.List[object]
    foreach ($filePath in $FilePaths) {
        $info = Get-Item -LiteralPath $filePath
        $specs.Add([PSCustomObject]@{
            name   = $info.Name
            bytes  = [int64]$info.Length
            sha256 = Get-FileSha256 $filePath
        })
    }
    return $specs.ToArray()
}

function Test-CachedFontArchive {
    param(
        [Parameter(Mandatory)] $Entry,
        [Parameter(Mandatory)] [string]$ArchiveName,
        [Parameter(Mandatory)] [string]$CacheDir,
        [Parameter(Mandatory)] [string]$PackerSignature,
        $SourceSpecs
    )

    $cachedArchivePath = Join-Path $CacheDir $ArchiveName
    $cachedMetaPath = Join-Path $CacheDir "$ArchiveName.meta.json"
    if (-not (Test-Path -LiteralPath $cachedArchivePath -PathType Leaf) -or -not (Test-Path -LiteralPath $cachedMetaPath -PathType Leaf)) {
        return $null
    }

    try {
        $meta = Get-Content -LiteralPath $cachedMetaPath -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        return $null
    }

    if ($meta.version -ne 1 -or
        $meta.id -cne $Entry.id -or
        $meta.dir -cne $Entry.dir -or
        $meta.archive -cne $ArchiveName -or
        $meta.packer -cne $PackerSignature) {
        return $null
    }

    $cachedFiles = @($meta.files)
    if ($null -ne $SourceSpecs) {
        $expectedSpecs = @($SourceSpecs)
        if ($cachedFiles.Count -ne $expectedSpecs.Count) {
            return $null
        }
        for ($i = 0; $i -lt $expectedSpecs.Count; $i++) {
            if ($cachedFiles[$i].name -cne $expectedSpecs[$i].name -or
                [int64]$cachedFiles[$i].bytes -ne [int64]$expectedSpecs[$i].bytes -or
                $cachedFiles[$i].sha256 -cne $expectedSpecs[$i].sha256) {
                return $null
            }
        }
    } else {
        $expectedNames = @($Entry.files)
        $cachedNonLicense = @($cachedFiles | Where-Object { $_.name -cne 'LICENSE.txt' } | ForEach-Object { $_.name })
        if ($cachedNonLicense.Count -ne $expectedNames.Count) {
            return $null
        }
        for ($i = 0; $i -lt $expectedNames.Count; $i++) {
            if ($cachedNonLicense[$i] -cne $expectedNames[$i]) {
                return $null
            }
        }
        $licenseCount = @($cachedFiles | Where-Object { $_.name -ceq 'LICENSE.txt' }).Count
        if ($licenseCount -gt 1) {
            return $null
        }
    }

    $archiveInfo = Get-Item -LiteralPath $cachedArchivePath
    if ([int64]$archiveInfo.Length -ne [int64]$meta.archive_bytes) {
        return $null
    }
    $actualHash = Get-FileSha256 $cachedArchivePath
    if ($actualHash -cne $meta.sha256) {
        return $null
    }

    return $meta
}

function Copy-VerifiedArchive {
    param(
        [Parameter(Mandatory)] [string]$SourcePath,
        [Parameter(Mandatory)] [string]$DestinationPath,
        [Parameter(Mandatory)] [int64]$ExpectedBytes,
        [Parameter(Mandatory)] [string]$ExpectedSha256
    )

    if (Test-Path -LiteralPath $DestinationPath -PathType Leaf) {
        $destInfo = Get-Item -LiteralPath $DestinationPath
        if ([int64]$destInfo.Length -eq $ExpectedBytes -and (Get-FileSha256 $DestinationPath) -ceq $ExpectedSha256) {
            return
        }
    }

    $tempPath = "$DestinationPath.tmp"
    if (Test-Path -LiteralPath $tempPath) {
        Remove-Item -LiteralPath $tempPath -Force
    }
    Copy-Item -LiteralPath $SourcePath -Destination $tempPath -Force
    Move-Item -LiteralPath $tempPath -Destination $DestinationPath -Force
}

function Get-FontSourceFiles($Entry, [string]$FontsRoot) {
    $fontDir = Join-Path $FontsRoot $Entry.dir
    if (-not (Test-Path -LiteralPath $fontDir)) {
        return $null
    }
    $filesToPack = New-Object System.Collections.Generic.List[string]
    foreach ($file in $Entry.files) {
        $candidate = Join-Path $fontDir $file
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $null
        }
        $filesToPack.Add($candidate)
    }
    if ($filesToPack.Count -eq 0) {
        return $null
    }
    $licensePath = Join-Path $fontDir 'LICENSE.txt'
    if (Test-Path -LiteralPath $licensePath -PathType Leaf) {
        $filesToPack.Add($licensePath)
    }
    return $filesToPack.ToArray()
}

$fontsRoot = Join-Path $root 'assets\fonts'
$catalogRaw = Get-Content -LiteralPath $catalogPath -Raw -Encoding UTF8 | ConvertFrom-Json
$catalogEntries = if ($catalogRaw -is [System.Array]) { $catalogRaw } else { @($catalogRaw) }
if ($VerifyCacheOnly) {
    if (-not $cacheDir -or -not (Test-Path -LiteralPath $cacheDir -PathType Container)) {
        Write-Host "Font package cache directory missing: $cacheDir"
        exit 1
    }
    $missing = New-Object System.Collections.Generic.List[string]
    foreach ($entry in $catalogEntries) {
        $archiveName = "Glide-Dock-font-$($entry.id).zip"
        $filePaths = Get-FontSourceFiles -Entry $entry -FontsRoot $fontsRoot
        $sourceSpecs = if ($null -ne $filePaths) { Get-SourceFileSpecs $filePaths } else { $null }
        $meta = Test-CachedFontArchive -Entry $entry -ArchiveName $archiveName -CacheDir $cacheDir -PackerSignature $packerSignature -SourceSpecs $sourceSpecs
        if (-not $meta) {
            $missing.Add($entry.id)
        }
    }
    if ($missing.Count -gt 0) {
        Write-Host ("Font package cache incomplete or stale ($($missing.Count) / $($catalogEntries.Count)): $($missing -join ', ')")
        exit 1
    }
    Write-Host ("Font package cache verified ($($catalogEntries.Count) / $($catalogEntries.Count) archives ready).")
    exit 0
}

$resultsByOrder = @{}
$pendingJobs = New-Object System.Collections.Generic.List[object]
$cachedCount = 0
$expectedArchiveNames = New-Object System.Collections.Generic.HashSet[string] ([StringComparer]::OrdinalIgnoreCase)

for ($order = 0; $order -lt $catalogEntries.Count; $order++) {
    $entry = $catalogEntries[$order]
    $archiveName = "Glide-Dock-font-$($entry.id).zip"
    [void]$expectedArchiveNames.Add($archiveName)
    $archivePath = Join-Path $out $archiveName
    $filePaths = Get-FontSourceFiles -Entry $entry -FontsRoot $fontsRoot

    if ($null -ne $filePaths) {
        $sourceSpecs = Get-SourceFileSpecs $filePaths
        $cachedMeta = if (-not $Force -and $cacheDir) {
            Test-CachedFontArchive -Entry $entry -ArchiveName $archiveName -CacheDir $cacheDir -PackerSignature $packerSignature -SourceSpecs $sourceSpecs
        } else {
            $null
        }
        if ($cachedMeta) {
            Copy-VerifiedArchive -SourcePath (Join-Path $cacheDir $archiveName) -DestinationPath $archivePath -ExpectedBytes ([int64]$cachedMeta.archive_bytes) -ExpectedSha256 $cachedMeta.sha256
            $resultsByOrder[$order] = [PSCustomObject]@{
                id            = $entry.id
                dir           = $entry.dir
                archive       = $archiveName
                archive_bytes = [int64]$cachedMeta.archive_bytes
                sha256        = $cachedMeta.sha256
            }
            $cachedCount++
            continue
        }

        $totalSourceBytes = [int64]0
        foreach ($spec in $sourceSpecs) {
            $totalSourceBytes += [int64]$spec.bytes
        }
        $pendingJobs.Add([PSCustomObject]@{
            Order            = $order
            Entry            = $entry
            ArchiveName      = $archiveName
            ArchivePath      = $archivePath
            FilePaths        = @($filePaths)
            SourceSpecsJson  = (ConvertTo-Json -InputObject @($sourceSpecs) -Compress)
            TotalSourceBytes = $totalSourceBytes
        })
        continue
    }

    if ($AllowCacheWithoutSource -and -not $Force -and $cacheDir) {
        $cachedMeta = Test-CachedFontArchive -Entry $entry -ArchiveName $archiveName -CacheDir $cacheDir -PackerSignature $packerSignature -SourceSpecs $null
        if ($cachedMeta) {
            Copy-VerifiedArchive -SourcePath (Join-Path $cacheDir $archiveName) -DestinationPath $archivePath -ExpectedBytes ([int64]$cachedMeta.archive_bytes) -ExpectedSha256 $cachedMeta.sha256
            $resultsByOrder[$order] = [PSCustomObject]@{
                id            = $entry.id
                dir           = $entry.dir
                archive       = $archiveName
                archive_bytes = [int64]$cachedMeta.archive_bytes
                sha256        = $cachedMeta.sha256
            }
            $cachedCount++
            continue
        }
    }

    if ($RequireAll) {
        $fontDir = Join-Path $fontsRoot $entry.dir
        throw "Missing font package '$($entry.id)' ($($entry.dir)): font files were not found under $fontDir and no valid cached archive exists."
    }
}

$rebuiltCount = $pendingJobs.Count
if ($rebuiltCount -gt 0) {
    $runTempRoot = Join-Path ([IO.Path]::GetTempPath()) ("glide-package-fonts-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $runTempRoot | Out-Null

    $workerScript = {
        param(
            [string]$EntryId,
            [string]$EntryDir,
            [string]$ArchiveName,
            [string[]]$FilePaths,
            [string]$SourceSpecsJson,
            [string]$StageDir,
            [string]$TempArchivePath,
            [string]$OutArchivePath,
            [string]$CachedArchivePath,
            [string]$CachedMetaPath,
            [string]$SevenZipPath,
            [string]$ZipCompressionLevelName,
            [string]$PackerSignature
        )
        $ErrorActionPreference = 'Stop'

        New-Item -ItemType Directory -Force -Path $StageDir | Out-Null
        try {
            if (Test-Path -LiteralPath $TempArchivePath) {
                Remove-Item -LiteralPath $TempArchivePath -Force
            }

            if (-not [string]::IsNullOrWhiteSpace($SevenZipPath)) {
                foreach ($sourceFile in $FilePaths) {
                    Copy-Item -LiteralPath $sourceFile -Destination (Join-Path $StageDir ([IO.Path]::GetFileName($sourceFile))) -Force
                }
                & $SevenZipPath a -tzip -mx=9 -mm=Deflate -mfb=258 -mpass=15 $TempArchivePath (Join-Path $StageDir '*') | Out-Null
                if ($LASTEXITCODE -ne 0) {
                    throw "7z compression failed for $ArchiveName ($LASTEXITCODE)"
                }
            } else {
                Add-Type -AssemblyName System.IO.Compression
                Add-Type -AssemblyName System.IO.Compression.FileSystem
                $level = [System.Enum]::Parse([System.IO.Compression.CompressionLevel], $ZipCompressionLevelName)
                $zip = [System.IO.Compression.ZipFile]::Open($TempArchivePath, [System.IO.Compression.ZipArchiveMode]::Create)
                try {
                    foreach ($sourceFile in $FilePaths) {
                        $entryName = [IO.Path]::GetFileName($sourceFile)
                        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                            $zip,
                            $sourceFile,
                            $entryName,
                            $level
                        ) | Out-Null
                    }
                } finally {
                    $zip.Dispose()
                }
            }

            $archiveBytes = [int64](Get-Item -LiteralPath $TempArchivePath).Length
            $hash = (Get-FileHash -LiteralPath $TempArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()

            $outTmp = "$OutArchivePath.tmp"
            if (Test-Path -LiteralPath $outTmp) { Remove-Item -LiteralPath $outTmp -Force }
            Copy-Item -LiteralPath $TempArchivePath -Destination $outTmp -Force
            Move-Item -LiteralPath $outTmp -Destination $OutArchivePath -Force

            if (-not [string]::IsNullOrWhiteSpace($CachedArchivePath)) {
                $cacheArcTmp = "$CachedArchivePath.tmp"
                if (Test-Path -LiteralPath $cacheArcTmp) { Remove-Item -LiteralPath $cacheArcTmp -Force }
                Move-Item -LiteralPath $TempArchivePath -Destination $cacheArcTmp -Force
                Move-Item -LiteralPath $cacheArcTmp -Destination $CachedArchivePath -Force

                $specsRaw = $SourceSpecsJson | ConvertFrom-Json
                $sourceSpecsParsed = if ($specsRaw -is [System.Array]) { $specsRaw } else { @($specsRaw) }
                $meta = [PSCustomObject]@{
                    version       = 1
                    id            = $EntryId
                    dir           = $EntryDir
                    archive       = $ArchiveName
                    archive_bytes = $archiveBytes
                    sha256        = $hash
                    packer        = $PackerSignature
                    files         = $sourceSpecsParsed
                }
                $metaJson = ($meta | ConvertTo-Json -Depth 5) + "`n"
                $cacheMetaTmp = "$CachedMetaPath.tmp"
                if (Test-Path -LiteralPath $cacheMetaTmp) { Remove-Item -LiteralPath $cacheMetaTmp -Force }
                [IO.File]::WriteAllText($cacheMetaTmp, $metaJson, [System.Text.UTF8Encoding]::new($false))
                Move-Item -LiteralPath $cacheMetaTmp -Destination $CachedMetaPath -Force
            }

            return [PSCustomObject]@{
                id            = $EntryId
                dir           = $EntryDir
                archive       = $ArchiveName
                archive_bytes = $archiveBytes
                sha256        = $hash
            }
        } finally {
            if (Test-Path -LiteralPath $StageDir) {
                Remove-Item -LiteralPath $StageDir -Recurse -Force -ErrorAction SilentlyContinue
            }
            if (Test-Path -LiteralPath $TempArchivePath) {
                Remove-Item -LiteralPath $TempArchivePath -Force -ErrorAction SilentlyContinue
            }
        }
    }

    try {
        $sortedJobs = @($pendingJobs | Sort-Object TotalSourceBytes -Descending)
        $maxWorkers = [Math]::Min($sortedJobs.Count, [Math]::Min(8, [Math]::Max(1, [Environment]::ProcessorCount)))
        Write-Host ("Compressing $rebuiltCount font package(s) using $maxWorkers worker(s) ($cachedCount cached)...")

        if ($maxWorkers -le 1) {
            foreach ($job in $sortedJobs) {
                $cachedArchivePath = if ($cacheDir) { Join-Path $cacheDir $job.ArchiveName } else { '' }
                $cachedMetaPath = if ($cacheDir) { Join-Path $cacheDir "$($job.ArchiveName).meta.json" } else { '' }
                $stageDir = Join-Path $runTempRoot ("stage-" + $job.Entry.id)
                $tempArchivePath = Join-Path $runTempRoot $job.ArchiveName
                $resultsByOrder[$job.Order] = & $workerScript `
                    $job.Entry.id `
                    $job.Entry.dir `
                    $job.ArchiveName `
                    $job.FilePaths `
                    $job.SourceSpecsJson `
                    $stageDir `
                    $tempArchivePath `
                    $job.ArchivePath `
                    $cachedArchivePath `
                    $cachedMetaPath `
                    $7z `
                    $zipCompressionLevel.ToString() `
                    $packerSignature
            }
        } else {
            $pool = [System.Management.Automation.Runspaces.RunspaceFactory]::CreateRunspacePool(1, $maxWorkers)
            $pool.Open()
            $handles = New-Object System.Collections.Generic.List[object]
            try {
                foreach ($job in $sortedJobs) {
                    $cachedArchivePath = if ($cacheDir) { Join-Path $cacheDir $job.ArchiveName } else { '' }
                    $cachedMetaPath = if ($cacheDir) { Join-Path $cacheDir "$($job.ArchiveName).meta.json" } else { '' }
                    $stageDir = Join-Path $runTempRoot ("stage-" + $job.Entry.id)
                    $tempArchivePath = Join-Path $runTempRoot $job.ArchiveName

                    $ps = [System.Management.Automation.PowerShell]::Create()
                    $ps.RunspacePool = $pool
                    [void]$ps.AddScript($workerScript).
                        AddArgument($job.Entry.id).
                        AddArgument($job.Entry.dir).
                        AddArgument($job.ArchiveName).
                        AddArgument($job.FilePaths).
                        AddArgument($job.SourceSpecsJson).
                        AddArgument($stageDir).
                        AddArgument($tempArchivePath).
                        AddArgument($job.ArchivePath).
                        AddArgument($cachedArchivePath).
                        AddArgument($cachedMetaPath).
                        AddArgument($7z).
                        AddArgument($zipCompressionLevel.ToString()).
                        AddArgument($packerSignature)
                    $async = $ps.BeginInvoke()
                    $handles.Add([PSCustomObject]@{
                        Job    = $job
                        PS     = $ps
                        Async  = $async
                    })
                }

                $errors = New-Object System.Collections.Generic.List[string]
                foreach ($h in $handles) {
                    try {
                        $output = $h.PS.EndInvoke($h.Async)
                        if ($h.PS.HadErrors -and $h.PS.Streams.Error.Count -gt 0) {
                            $errors.Add("$($h.Job.Entry.id): $($h.PS.Streams.Error[0].ToString())")
                        } elseif ($output.Count -gt 0) {
                            $resultsByOrder[$h.Job.Order] = $output[-1]
                        } else {
                            $errors.Add("$($h.Job.Entry.id): worker returned no manifest entry")
                        }
                    } catch {
                        $errors.Add("$($h.Job.Entry.id): $($_.Exception.Message)")
                    } finally {
                        $h.PS.Dispose()
                    }
                }
                if ($errors.Count -gt 0) {
                    throw ("Font packaging failed:`n" + ($errors -join "`n"))
                }
            } finally {
                $pool.Close()
                $pool.Dispose()
            }
        }
    } finally {
        if (Test-Path -LiteralPath $runTempRoot) {
            Remove-Item -LiteralPath $runTempRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

$manifestEntries = @()
foreach ($order in ($resultsByOrder.Keys | Sort-Object)) {
    $manifestEntries += $resultsByOrder[$order]
}

if ($manifestEntries.Count -eq 0) {
    Write-Host 'No font binaries found under assets/fonts; skipped font manifest.'
    exit 0
}

if ($cacheDir -and (Test-Path -LiteralPath $cacheDir -PathType Container)) {
    Get-ChildItem -LiteralPath $cacheDir -File | Where-Object {
        $_.Name -like 'Glide-Dock-font-*.zip' -or $_.Name -like 'Glide-Dock-font-*.zip.meta.json'
    } | ForEach-Object {
        $baseArchive = if ($_.Name.EndsWith('.meta.json', [StringComparison]::OrdinalIgnoreCase)) {
            $_.Name.Substring(0, $_.Name.Length - '.meta.json'.Length)
        } else {
            $_.Name
        }
        if (-not $expectedArchiveNames.Contains($baseArchive)) {
            Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
        }
    }
}

$manifest = [PSCustomObject]@{
    version = 1
    tag     = $Tag
    fonts   = $manifestEntries
}
$manifestPath = Join-Path $out 'Glide-Dock-fonts-manifest.json'
$json = $manifest | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($manifestPath, $json + "`n", [System.Text.UTF8Encoding]::new($false))
Write-Host ("Packaged $($manifestEntries.Count) font archives into $out ($Tag) [$cachedCount cached, $rebuiltCount rebuilt]")
exit 0
