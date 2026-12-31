[CmdletBinding()]
param(
    [string]$SourceRoot = '',
    [string]$SignedDir = ''
)

$ErrorActionPreference = 'Stop'
if (-not $SourceRoot) { $SourceRoot = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) '源码' }
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path
if (-not $SignedDir) { $SignedDir = Join-Path $SourceRoot 'target\signing\binaries-signed' }
if (-not (Test-Path -LiteralPath $SignedDir)) { throw ('缺少签名产物目录: ' + $SignedDir) }
$SignedDir = (Resolve-Path -LiteralPath $SignedDir).Path

$files = [ordered]@{
    'PengPaiTSF.x64.dll' = 'target\x86_64-pc-windows-msvc\release\pp_tsf.dll'
    'PengPaiTSF.x86.dll' = 'target\i686-pc-windows-msvc\release\pp_tsf.dll'
    'PengPaiSettings.exe' = 'target\x86_64-pc-windows-msvc\release\PengPaiSettings.exe'
    'PengPaiTray.exe' = 'target\x86_64-pc-windows-msvc\release\PengPaiTray.exe'
    'ppwb-convert.exe' = 'target\x86_64-pc-windows-msvc\release\ppwb-convert.exe'
    'pengpai-installer.exe' = 'target\x86_64-pc-windows-msvc\release\pengpai-installer.exe'
}

foreach ($kv in $files.GetEnumerator()) {
    $src = Join-Path $SignedDir $kv.Key
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
        $found = @(Get-ChildItem -LiteralPath $SignedDir -Recurse -File | ForEach-Object { $_.FullName.Substring($SignedDir.Length + 1) }) -join ', '
        throw ('签名产物缺少 ' + $kv.Key + '；实际文件: ' + $found)
    }
    $sig = Get-AuthenticodeSignature -LiteralPath $src
    if ($sig.Status -ne 'Valid') { throw ('Authenticode 校验失败: ' + $kv.Key + ' Status=' + $sig.Status + ' ' + $sig.StatusMessage) }
    $subject = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '(无签名证书)' }
    $timestamp = if ($sig.TimeStamperCertificate) { 'present' } else { 'absent' }
    Write-Host ('[sign-applied] ' + $kv.Key + ' | subject=' + $subject + ' | timestamp=' + $timestamp)
    $dst = Join-Path $SourceRoot $kv.Value
    Copy-Item -LiteralPath $src -Destination $dst -Force
}
Write-Host '[sign-applied] all six binaries verified and copied to release build paths'
