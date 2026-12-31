[CmdletBinding()]
param(
    [string]$SourceRoot = '',
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
if (-not $SourceRoot) { $SourceRoot = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) '源码' }
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path
if (-not $OutDir) { $OutDir = Join-Path $SourceRoot 'target\signing\binaries-input' }
$targetRoot = [IO.Path]::GetFullPath((Join-Path $SourceRoot 'target'))
$outFull = [IO.Path]::GetFullPath($OutDir)
if (-not $outFull.StartsWith($targetRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
    throw '签名输入目录必须位于 源码/target 下'
}

$files = [ordered]@{
    'PengPaiTSF.x64.dll' = 'target\x86_64-pc-windows-msvc\release\pp_tsf.dll'
    'PengPaiTSF.x86.dll' = 'target\i686-pc-windows-msvc\release\pp_tsf.dll'
    'PengPaiSettings.exe' = 'target\x86_64-pc-windows-msvc\release\PengPaiSettings.exe'
    'PengPaiTray.exe' = 'target\x86_64-pc-windows-msvc\release\PengPaiTray.exe'
    'ppwb-convert.exe' = 'target\x86_64-pc-windows-msvc\release\ppwb-convert.exe'
    'pengpai-installer.exe' = 'target\x86_64-pc-windows-msvc\release\pengpai-installer.exe'
}

if (Test-Path -LiteralPath $outFull) { Remove-Item -LiteralPath $outFull -Recurse -Force }
New-Item -ItemType Directory -Force -Path $outFull | Out-Null
foreach ($kv in $files.GetEnumerator()) {
    $src = Join-Path $SourceRoot $kv.Value
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw ('缺少构建产物: ' + $kv.Value) }
    $dst = Join-Path $outFull $kv.Key
    Copy-Item -LiteralPath $src -Destination $dst -Force
    $sha = (Get-FileHash -LiteralPath $dst -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host ('[sign-input] ' + $kv.Key + ' bytes=' + (Get-Item -LiteralPath $dst).Length + ' sha256=' + $sha)
}
Write-Host ('[sign-input] ready: ' + $outFull)
