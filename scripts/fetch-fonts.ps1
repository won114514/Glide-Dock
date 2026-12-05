param([string[]]$Ids, [switch]$Force)
# Downloads missing or updated font packages declared in assets/fonts/catalog.json from their
# verified upstream SIL OFL 1.1 GitHub repositories into assets/fonts/<dir>/.
# Entries whose files, LICENSE.txt, and upstream source fingerprint already match on disk are skipped.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$fontsRoot = Join-Path $root 'assets\fonts'
$catalogPath = Join-Path $fontsRoot 'catalog.json'
if (-not (Test-Path -LiteralPath $catalogPath)) {
    throw "Missing font catalog: $catalogPath"
}

$7z = Get-Command 7z -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1
if (-not $7z -and (Test-Path -LiteralPath 'C:\Program Files\7-Zip\7z.exe')) {
    $7z = 'C:\Program Files\7-Zip\7z.exe'
}

$sources = @{
    'noto-sans-sc' = @{
        Kind    = 'files'
        Files   = @{
            'NotoSansSC-VF.ttf' = 'https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/Variable/TTF/Subset/NotoSansSC-VF.ttf'
        }
        License = 'https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/LICENSE'
    }
    'smiley-sans' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/atelier-anchor/smiley-sans/releases/download/v2.0.1/smiley-sans-v2.0.1.zip'
        Archive = 'smiley-sans-v2.0.1.zip'
        License = 'https://raw.githubusercontent.com/atelier-anchor/smiley-sans/main/LICENSE'
    }
    'zhuque-fangsong' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/TrionesType/zhuque/releases/download/v0.212/ZhuqueFangsong-v0.212.zip'
        Archive = 'ZhuqueFangsong-v0.212.zip'
        License = 'https://raw.githubusercontent.com/TrionesType/zhuque/main/LICENSE.txt'
    }
    'sarasa-gothic-sc' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/be5invis/Sarasa-Gothic/releases/download/v1.0.44/SarasaGothicSC-TTF-1.0.44.7z'
        Archive = 'SarasaGothicSC-TTF-1.0.44.7z'
        License = 'https://raw.githubusercontent.com/be5invis/Sarasa-Gothic/main/LICENSE'
    }
    'lxgw-wenkai' = @{
        Kind    = 'files'
        Files   = @{
            'LXGWWenKai-Light.ttf'   = 'https://github.com/lxgw/LxgwWenKai/releases/download/v1.530/LXGWWenKai-Light.ttf'
            'LXGWWenKai-Regular.ttf' = 'https://github.com/lxgw/LxgwWenKai/releases/download/v1.530/LXGWWenKai-Regular.ttf'
            'LXGWWenKai-Medium.ttf'  = 'https://github.com/lxgw/LxgwWenKai/releases/download/v1.530/LXGWWenKai-Medium.ttf'
        }
        License = 'https://raw.githubusercontent.com/lxgw/LxgwWenKai/main/OFL.txt'
    }
    'wenyuan-rounded-sc' = @{
        Kind    = 'files'
        Files   = @{
            'WenYuanRoundedSCVF.ttf' = 'https://github.com/takushun-wu/WenYuanFonts/releases/download/v1.110/WenYuanRoundedSCVF.ttf'
        }
        License = 'https://raw.githubusercontent.com/takushun-wu/WenYuanFonts/main/LICENSE.md'
    }
    'maple-mono-cn' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN-unhinted.zip'
        Archive = 'MapleMono-CN-unhinted.zip'
        License = 'https://raw.githubusercontent.com/subframe7536/maple-font/variable/OFL.txt'
    }
    'howsen-liu-fangrun' = @{
        Kind    = 'files'
        Files   = @{
            'HowsenLiuFangrun-Regular.ttf' = 'https://raw.githubusercontent.com/HowsenLiu/HowsenLiuFangrun/main/fonts/ttf/HowsenLiuFangrun-Regular.ttf'
            'HowsenLiuFangrun-Medium.ttf'  = 'https://raw.githubusercontent.com/HowsenLiu/HowsenLiuFangrun/main/fonts/ttf/HowsenLiuFangrun-Medium.ttf'
        }
        License = 'https://raw.githubusercontent.com/HowsenLiu/HowsenLiuFangrun/main/LICENSE'
    }
    'xi-mo-hei-sc' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/okko10086/ximohei/releases/download/v1.1.0/XiMoHeiSC_6weights_Ink2_OTF_v1.1.zip'
        Archive = 'XiMoHeiSC_6weights_Ink2_OTF_v1.1.zip'
        License = 'https://raw.githubusercontent.com/okko10086/ximohei/main/OFL.txt'
    }
    'xi-mo-hei-ink-sc' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/okko10086/ximohei/releases/download/v1.1.0/XiMoHeiSC_6weights_Ink2_OTF_v1.1.zip'
        Archive = 'XiMoHeiSC_6weights_Ink2_OTF_v1.1.zip'
        License = 'https://raw.githubusercontent.com/okko10086/ximohei/main/OFL.txt'
    }
    'open-runde' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/lauridskern/open-runde/releases/download/v1.0.1/OpenRunde-1.0.1.zip'
        Archive = 'OpenRunde-1.0.1.zip'
        License = 'https://raw.githubusercontent.com/lauridskern/open-runde/main/LICENSE.txt'
    }
    'plus-jakarta-sans' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/tokotype/PlusJakartaSans/releases/download/2.7.1/PlusJakartaSans-2.7.1.zip'
        Archive = 'PlusJakartaSans-2.7.1.zip'
        License = 'https://raw.githubusercontent.com/tokotype/PlusJakartaSans/master/OFL.txt'
    }
    'dm-sans' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/googlefonts/dm-fonts/releases/download/v1.002/DeepMindSans_v1.002.zip'
        Archive = 'DeepMindSans_v1.002.zip'
        License = 'https://raw.githubusercontent.com/google/fonts/main/ofl/dmsans/OFL.txt'
    }
    'onest' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/simpals/onest/releases/download/2.001/onest-2.001.zip'
        Archive = 'onest-2.001.zip'
        License = 'https://raw.githubusercontent.com/simpals/onest/main/OFL.txt'
    }
    'space-grotesk' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/floriankarsten/space-grotesk/releases/download/2.0.0/SpaceGrotesk-2.0.0.zip'
        Archive = 'SpaceGrotesk-2.0.0.zip'
        License = 'https://raw.githubusercontent.com/floriankarsten/space-grotesk/master/OFL.txt'
    }
    'jetbrains-mono' = @{
        Kind    = 'archive'
        Url     = 'https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip'
        Archive = 'JetBrainsMono-2.304.zip'
        License = 'https://raw.githubusercontent.com/JetBrains/JetBrainsMono/master/OFL.txt'
    }
    'encode-sans' = @{
        Kind    = 'files'
        Files   = @{
            'EncodeSans-Regular.ttf'  = 'https://raw.githubusercontent.com/impallari/Encode-Sans/master/fonts/EncodeSans-Regular.ttf'
            'EncodeSans-SemiBold.ttf' = 'https://raw.githubusercontent.com/impallari/Encode-Sans/master/fonts/EncodeSans-SemiBold.ttf'
            'EncodeSans-Bold.ttf'     = 'https://raw.githubusercontent.com/impallari/Encode-Sans/master/fonts/EncodeSans-Bold.ttf'
        }
        License = 'https://raw.githubusercontent.com/google/fonts/main/ofl/encodesans/OFL.txt'
    }
    'leon-sans' = @{
        Kind    = 'files'
        Files   = @{
            'LeonSans[wght].ttf' = 'https://raw.githubusercontent.com/cmiscm/leonsansfont/master/fonts/variable/LeonSans%5Bwght%5D.ttf'
        }
        License = 'https://raw.githubusercontent.com/cmiscm/leonsansfont/master/OFL.txt'
    }
    'pt-sans' = @{
        Kind    = 'files'
        Files   = @{
            'PTSans-Regular.ttf'    = 'https://raw.githubusercontent.com/google/fonts/main/ofl/ptsans/PT_Sans-Web-Regular.ttf'
            'PTSans-Italic.ttf'     = 'https://raw.githubusercontent.com/google/fonts/main/ofl/ptsans/PT_Sans-Web-Italic.ttf'
            'PTSans-Bold.ttf'       = 'https://raw.githubusercontent.com/google/fonts/main/ofl/ptsans/PT_Sans-Web-Bold.ttf'
            'PTSans-BoldItalic.ttf' = 'https://raw.githubusercontent.com/google/fonts/main/ofl/ptsans/PT_Sans-Web-BoldItalic.ttf'
        }
        License = 'https://raw.githubusercontent.com/google/fonts/main/ofl/ptsans/OFL.txt'
    }
}

function Invoke-DownloadFile([string]$Url, [string]$OutPath) {
    & curl.exe -fsSL --retry 3 --retry-delay 2 -o $OutPath $Url
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $OutPath)) {
        throw "Download failed ($LASTEXITCODE): $Url"
    }
}

function Get-TextSha256([string]$Text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($Text)
        $hashBytes = $sha.ComputeHash($bytes)
        return ([BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

function Get-FontSourceFingerprint($Entry, $Spec) {
    $parts = New-Object System.Collections.Generic.List[string]
    $parts.Add("v1")
    $parts.Add("id=$($Entry.id)")
    $parts.Add("dir=$($Entry.dir)")
    $parts.Add("files=$(@($Entry.files) -join '|')")
    if ($Spec) {
        $parts.Add("kind=$($Spec.Kind)")
        $parts.Add("license=$($Spec.License)")
        if ($Spec.Kind -eq 'files' -and $Spec.Files) {
            foreach ($key in ($Spec.Files.Keys | Sort-Object)) {
                $parts.Add("file:$key=$($Spec.Files[$key])")
            }
        } elseif ($Spec.Kind -eq 'archive') {
            $parts.Add("url=$($Spec.Url)")
            $parts.Add("archive=$($Spec.Archive)")
        }
    }
    return Get-TextSha256 ($parts -join "`n")
}

function Load-FetchState([string]$StatePath) {
    $state = @{}
    if (-not (Test-Path -LiteralPath $StatePath -PathType Leaf)) {
        return $state
    }
    try {
        $parsed = Get-Content -LiteralPath $StatePath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($parsed -and $parsed.version -eq 1 -and $parsed.entries) {
            foreach ($prop in $parsed.entries.PSObject.Properties) {
                $state[$prop.Name] = [string]$prop.Value
            }
        }
    } catch {
        return @{}
    }
    return $state
}

function Save-FetchState([string]$StatePath, [hashtable]$State) {
    $orderedEntries = [ordered]@{}
    foreach ($key in ($State.Keys | Sort-Object)) {
        $orderedEntries[$key] = $State[$key]
    }
    $doc = [PSCustomObject]@{
        version = 1
        entries = [PSCustomObject]$orderedEntries
    }
    $json = ($doc | ConvertTo-Json -Depth 5) + "`n"
    $tmp = "$StatePath.tmp"
    if (Test-Path -LiteralPath $tmp) {
        Remove-Item -LiteralPath $tmp -Force
    }
    [IO.File]::WriteAllText($tmp, $json, [System.Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $tmp -Destination $StatePath -Force
}

$catalogRaw = Get-Content -LiteralPath $catalogPath -Raw -Encoding UTF8 | ConvertFrom-Json
$catalog = if ($catalogRaw -is [System.Array]) { $catalogRaw } else { @($catalogRaw) }
$statePath = Join-Path $fontsRoot 'fetch-state.json'
$fetchState = Load-FetchState $statePath
$stateDirty = $false

$tempRoot = Join-Path ([IO.Path]::GetTempPath()) ("glide-fetch-fonts-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tempRoot | Out-Null

$fetched = 0
$cached = 0

try {
    foreach ($entry in $catalog) {
        if ($Ids -and $Ids.Count -gt 0 -and ($Ids -notcontains $entry.id)) {
            continue
        }
        $spec = $sources[$entry.id]
        if (-not $spec) {
            throw "No upstream font download mapping configured for '$($entry.id)'"
        }

        $expectedFingerprint = Get-FontSourceFingerprint -Entry $entry -Spec $spec
        $recordedFingerprint = if ($fetchState.ContainsKey($entry.id)) { $fetchState[$entry.id] } else { $null }
        $sourceChanged = ($null -ne $recordedFingerprint) -and ($recordedFingerprint -cne $expectedFingerprint)

        $targetDir = Join-Path $fontsRoot $entry.dir
        $allPresent = Test-Path -LiteralPath (Join-Path $targetDir 'LICENSE.txt') -PathType Leaf
        if ($allPresent) {
            foreach ($fileName in $entry.files) {
                if (-not (Test-Path -LiteralPath (Join-Path $targetDir $fileName) -PathType Leaf)) {
                    $allPresent = $false
                    break
                }
            }
        }
        if ($allPresent -and -not $Force -and -not $sourceChanged) {
            if ($null -eq $recordedFingerprint) {
                $fetchState[$entry.id] = $expectedFingerprint
                $stateDirty = $true
            }
            $cached++
            continue
        }

        if ($sourceChanged) {
            Write-Host "Upstream font source changed for '$($entry.id)'; refreshing $($entry.dir)..."
        } else {
            Write-Host "Fetching font pack '$($entry.id)' -> $($entry.dir)..."
        }

        $replaceExisting = $Force -or $sourceChanged
        $workDir = if ($replaceExisting) {
            $stageDir = Join-Path $tempRoot ("stage-" + $entry.id)
            if (Test-Path -LiteralPath $stageDir) { Remove-Item -LiteralPath $stageDir -Recurse -Force }
            New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
            $stageDir
        } else {
            New-Item -ItemType Directory -Force -Path $targetDir | Out-Null
            $targetDir
        }

        if ($spec.Kind -eq 'files') {
            foreach ($pair in $spec.Files.GetEnumerator()) {
                $dest = Join-Path $workDir $pair.Key
                if ($replaceExisting -or -not (Test-Path -LiteralPath $dest -PathType Leaf)) {
                    Invoke-DownloadFile $pair.Value $dest
                }
            }
            $licenseDest = Join-Path $workDir 'LICENSE.txt'
            if ($spec.License -and ($replaceExisting -or -not (Test-Path -LiteralPath $licenseDest -PathType Leaf))) {
                Invoke-DownloadFile $spec.License $licenseDest
            }
        } elseif ($spec.Kind -eq 'archive') {
            $archivePath = Join-Path $tempRoot $spec.Archive
            if (-not (Test-Path -LiteralPath $archivePath -PathType Leaf)) {
                Invoke-DownloadFile $spec.Url $archivePath
            }
            $extractKey = [IO.Path]::GetFileNameWithoutExtension($spec.Archive)
            $extractDir = Join-Path $tempRoot ($extractKey + '-extract')
            if (-not (Test-Path -LiteralPath $extractDir)) {
                New-Item -ItemType Directory -Force -Path $extractDir | Out-Null
                if ($7z) {
                    & $7z x -y "-o$extractDir" $archivePath | Out-Null
                    if ($LASTEXITCODE -ne 0) { throw "7z extraction failed for $archivePath" }
                } elseif ($archivePath.EndsWith('.zip', [StringComparison]::OrdinalIgnoreCase)) {
                    Add-Type -AssemblyName System.IO.Compression.FileSystem
                    [System.IO.Compression.ZipFile]::ExtractToDirectory($archivePath, $extractDir)
                } else {
                    throw "7-Zip is required to extract $archivePath"
                }
            }

            $allFiles = Get-ChildItem -LiteralPath $extractDir -Recurse -File | Where-Object {
                $_.Name -notlike '._*' -and $_.FullName -notmatch '__MACOSX|\\web\\|/web/|\\woff2\\|/woff2/'
            }

            foreach ($expectedName in $entry.files) {
                $match = $allFiles | Where-Object { $_.Name -ceq $expectedName } | Select-Object -First 1
                if (-not $match) {
                    $match = $allFiles | Where-Object { $_.Name -ieq $expectedName } | Select-Object -First 1
                }
                if (-not $match) {
                    throw "Extracted archive for '$($entry.id)' did not contain expected file '$expectedName'"
                }
                Copy-Item -LiteralPath $match.FullName -Destination (Join-Path $workDir $expectedName) -Force
            }

            $licenseDest = Join-Path $workDir 'LICENSE.txt'
            if ($replaceExisting -or -not (Test-Path -LiteralPath $licenseDest -PathType Leaf)) {
                if ($spec.License) {
                    Invoke-DownloadFile $spec.License $licenseDest
                } else {
                    $lic = $allFiles | Where-Object {
                        $_.Name -match '^(?:LICENSE(?:\.txt|\.md)?|OFL(?:-1\.1)?\.txt)$'
                    } | Select-Object -First 1
                    if (-not $lic) {
                        throw "Missing license file inside archive for '$($entry.id)'"
                    }
                    Copy-Item -LiteralPath $lic.FullName -Destination $licenseDest -Force
                }
            }
        }

        if ($replaceExisting) {
            $backupDir = $null
            if (Test-Path -LiteralPath $targetDir) {
                $backupDir = "$targetDir.bak.$([Guid]::NewGuid().ToString('N'))"
                Move-Item -LiteralPath $targetDir -Destination $backupDir -Force
            }
            try {
                Move-Item -LiteralPath $workDir -Destination $targetDir -Force
            } catch {
                if (Test-Path -LiteralPath $targetDir) {
                    Remove-Item -LiteralPath $targetDir -Recurse -Force -ErrorAction SilentlyContinue
                }
                if ($backupDir -and (Test-Path -LiteralPath $backupDir)) {
                    Move-Item -LiteralPath $backupDir -Destination $targetDir -Force -ErrorAction SilentlyContinue
                }
                throw
            }
            if ($backupDir -and (Test-Path -LiteralPath $backupDir)) {
                Remove-Item -LiteralPath $backupDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }

        $fetchState[$entry.id] = $expectedFingerprint
        $stateDirty = $true
        $fetched++
    }

    if (-not $Ids -or $Ids.Count -eq 0) {
        $validIds = New-Object System.Collections.Generic.HashSet[string] ([StringComparer]::Ordinal)
        foreach ($entry in $catalog) { [void]$validIds.Add($entry.id) }
        foreach ($staleKey in @($fetchState.Keys)) {
            if (-not $validIds.Contains($staleKey)) {
                $fetchState.Remove($staleKey)
                $stateDirty = $true
            }
        }
    }

    if ($stateDirty) {
        Save-FetchState -StatePath $statePath -State $fetchState
    }

    Write-Host "Font cache ready: $cached cached, $fetched downloaded."
} finally {
    if (Test-Path -LiteralPath $tempRoot) {
        Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
exit 0
