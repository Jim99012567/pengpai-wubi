[CmdletBinding()]
param(
    [string]$SourcePath = ''
)

$ErrorActionPreference = 'Stop'
if (-not $SourcePath) { $SourcePath = Split-Path -Parent $PSScriptRoot }
$SourcePath = (Resolve-Path -LiteralPath $SourcePath).Path
$repoRoot = Split-Path -Parent $SourcePath

$targets = @(
    'target\x86_64-pc-windows-msvc\release\PengPaiSettings.exe',
    'target\x86_64-pc-windows-msvc\release\PengPaiTray.exe',
    'target\x86_64-pc-windows-msvc\release\ppwb-convert.exe',
    'target\x86_64-pc-windows-msvc\release\pengpai-installer.exe',
    'target\x86_64-pc-windows-msvc\release\pp_tsf.dll',
    'target\i686-pc-windows-msvc\release\pp_tsf.dll'
)

function New-PaddedAscii {
    param([string]$Text, [int]$ByteLength)
    $b = [Text.Encoding]::UTF8.GetBytes($Text)
    if ($b.Length -gt $ByteLength) { throw ('替换文本过长: ' + $Text) }
    if ($b.Length -eq $ByteLength) { return $b }
    $out = New-Object byte[] $ByteLength
    [Array]::Copy($b, 0, $out, 0, $b.Length)
    for ($i = $b.Length; $i -lt $ByteLength; $i++) { $out[$i] = 0x5F }
    return $out
}

$map = [ordered]@{}
function Add-PrefixMap {
    param([string]$OldPath, [string]$NewText)
    if ([string]::IsNullOrWhiteSpace($OldPath)) { return }
    $old = $OldPath.TrimEnd('\', '/')
    if ($old.Length -lt 6) { return }
    foreach ($variant in @($old, ($old -replace '\\', '/'))) {
        if (-not $map.Contains($variant)) { $map[$variant] = $NewText }
    }
}
Add-PrefixMap $repoRoot 'pengpai-wubi-public'
if ($env:USERPROFILE) { Add-PrefixMap $env:USERPROFILE 'C:\Users\user' }
if ($env:CARGO_HOME) { Add-PrefixMap $env:CARGO_HOME 'cargo-home' }
if ($env:RUSTUP_HOME) { Add-PrefixMap $env:RUSTUP_HOME 'rustup-home' }

$pairs = @()
foreach ($kv in $map.GetEnumerator()) {
    $oldBytes = [Text.Encoding]::UTF8.GetBytes($kv.Key)
    $newBytes = New-PaddedAscii -Text $kv.Value -ByteLength $oldBytes.Length
    $pairs += [pscustomobject]@{
        Name = $kv.Key
        Old = [Text.Encoding]::Latin1.GetString($oldBytes)
        New = [Text.Encoding]::Latin1.GetString($newBytes)
    }
}

$changedTotal = 0
foreach ($rel in $targets) {
    $p = Join-Path $SourcePath $rel
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw ('缺少待清理的发布二进制: ' + $p) }
    $bytes = [IO.File]::ReadAllBytes($p)
    $latin = [Text.Encoding]::Latin1.GetString($bytes)
    $fileChanges = 0
    foreach ($pair in $pairs) {
        $count = ([regex]::Matches($latin, [regex]::Escape($pair.Old))).Count
        if ($count -gt 0) {
            $latin = $latin.Replace($pair.Old, $pair.New)
            $fileChanges += $count
        }
    }
    if ($fileChanges -gt 0) {
        $out = [Text.Encoding]::Latin1.GetBytes($latin)
        if ($out.Length -ne $bytes.Length) { throw ('二进制长度发生变化: ' + $rel) }
        [IO.File]::WriteAllBytes($p, $out)
        Write-Host ('[sanitize] ' + (Split-Path -Leaf $p) + ' replacements=' + $fileChanges)
        $changedTotal += $fileChanges
    }
}

# 复核：所有指定输出中不能再出现构建根、用户目录或工具链绝对前缀。
foreach ($rel in $targets) {
    $p = Join-Path $SourcePath $rel
    $latin = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($p))
    foreach ($pair in $pairs) {
        if ($latin.Contains($pair.Old)) { throw ('清理后仍残留环境路径前缀: ' + $rel + ' [' + $pair.Name + ']') }
    }
}
Write-Host ('[sanitize] PASS public release binaries path-sanitized replacements=' + $changedTotal)
