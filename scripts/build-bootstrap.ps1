param([string]$OutputDirectory, [switch]$Versioned, [switch]$SkipBuild)
# Builds the lightweight pure-Win32 Glide-Dock online bootstrapper.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$versionLine = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $versionLine) { throw 'Cannot read the workspace version from Cargo.toml' }
$version = $versionLine.Matches[0].Groups[1].Value
$output = if ([string]::IsNullOrWhiteSpace($OutputDirectory)) { Join-Path $root 'dist\bootstrap' } else { [IO.Path]::GetFullPath($OutputDirectory) }
$fileName = if ($Versioned) { "Glide-Dock-v$version-WebSetup.exe" } else { 'Glide-Dock-WebSetup.exe' }
$target = Join-Path $output $fileName
$hashFile = "$target.sha256"

function Set-InstallerIntegrity([string]$Path) {
    if (-not ('GlideDockDistributionSecurity' -as [type])) {
        Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
public static class GlideDockDistributionSecurity {
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    static extern uint GetNamedSecurityInfoW(string path, int type, uint info,
        IntPtr owner, IntPtr group, IntPtr dacl, out IntPtr sacl, out IntPtr descriptor);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool GetAce(IntPtr acl, uint index, out IntPtr ace);
    [DllImport("kernel32.dll")]
    static extern IntPtr LocalFree(IntPtr memory);
    public static string LabelSid(string path) {
        IntPtr sacl, descriptor;
        uint error = GetNamedSecurityInfoW(path, 1, 0x10,
            IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, out sacl, out descriptor);
        if (error != 0) throw new Win32Exception((int)error);
        try {
            if (sacl == IntPtr.Zero) return null;
            int count = (ushort)Marshal.ReadInt16(sacl, 4);
            for (uint index = 0; index < count; index++) {
                IntPtr ace;
                if (!GetAce(sacl, index, out ace)) throw new Win32Exception(Marshal.GetLastWin32Error());
                if (Marshal.ReadByte(ace) == 0x11)
                    return new SecurityIdentifier(IntPtr.Add(ace, 8)).Value;
            }
            return null;
        } finally { LocalFree(descriptor); }
    }
}
"@
    }
    $originalAcl = Get-Acl -LiteralPath $Path
    $temporaryAcl = Get-Acl -LiteralPath $Path
    $userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $rule = New-Object Security.AccessControl.FileSystemAccessRule($userSid, [Security.AccessControl.FileSystemRights]::TakeOwnership, [Security.AccessControl.AccessControlType]::Allow)
    $temporaryAcl.AddAccessRule($rule)
    try {
        Set-Acl -LiteralPath $Path -AclObject $temporaryAcl
        $result = & icacls $Path /setintegritylevel Medium 2>&1
        if ($LASTEXITCODE -ne 0) { throw "Cannot set Medium integrity on bootstrapper ${Path}: $result." }
    } finally {
        Set-Acl -LiteralPath $Path -AclObject $originalAcl
    }
    $labelSid = [GlideDockDistributionSecurity]::LabelSid($Path)
    if ($labelSid -ne 'S-1-16-8192') {
        throw "Bootstrapper integrity verification failed for ${Path}: $labelSid"
    }
}

New-Item -ItemType Directory -Force -Path $output | Out-Null
if (-not $SkipBuild) {
    Write-Host "Building Glide-Dock bootstrapper $version..."
    cargo build --locked --profile installer -p glide-bootstrap | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "bootstrapper build failed with exit code $LASTEXITCODE" }
}

$built = Join-Path $root 'target\installer\glide-bootstrap.exe'
if (-not (Test-Path -LiteralPath $built)) { throw "bootstrapper output is missing: $built" }
Copy-Item -LiteralPath $built -Destination $target -Force
Set-InstallerIntegrity $target

$bytes = (Get-Item -LiteralPath $target).Length
$sizeMb = [math]::Round($bytes / 1MB, 2)
$hash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
"$hash  $fileName" | Set-Content -LiteralPath $hashFile -Encoding ascii
Write-Host "Bootstrapper: $target ($sizeMb MiB, $bytes bytes)"
Write-Host "SHA-256:      $hash"
