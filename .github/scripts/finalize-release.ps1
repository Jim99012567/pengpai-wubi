[CmdletBinding()]
param(
    [string]$SourceRoot = '',
    [Parameter(Mandatory = $true)][string]$Label,
    [string]$ReleaseDir = '',
    [string]$RequireSigned = 'false'
)

$ErrorActionPreference = 'Stop'
if (-not $SourceRoot) { $SourceRoot = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) '源码' }
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path
if (-not $ReleaseDir) { $ReleaseDir = Join-Path $SourceRoot 'target\release-assets' }
$require = $RequireSigned -match '^(?i:true|1)$'
$dist = Join-Path $SourceRoot 'target\dist'
$stage = Join-Path $dist 'PengPaiWubi'
$manifest = Join-Path $dist 'SHA256SUMS.txt'
$setupName = 'PengPaiWubi-Setup-' + $Label + '.exe'
$zipName = 'PengPaiWubi-' + $Label + '-portable.zip'
$setup = Join-Path $dist $setupName
$zipPath = Join-Path $dist $zipName
$releaseSums = Join-Path $dist 'RELEASE-SHA256SUMS.txt'

function Assert-SignedFile {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw ('缺少待验签文件: ' + $Path) }
    $sig = Get-AuthenticodeSignature -LiteralPath $Path
    if ($sig.Status -ne 'Valid') { throw ('Authenticode 校验失败: ' + (Split-Path -Leaf $Path) + ' Status=' + $sig.Status + ' ' + $sig.StatusMessage) }
    $subject = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '(无签名证书)' }
    $timestamp = if ($sig.TimeStamperCertificate) { 'present' } else { 'absent' }
    Write-Host ('[finalize-sig] ' + (Split-Path -Leaf $Path) + ' | subject=' + $subject + ' | timestamp=' + $timestamp)
}

function Get-Sha256Lower {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

foreach ($p in @($dist, $stage, $manifest, $setup)) {
    if (-not (Test-Path -LiteralPath $p)) { throw ('缺少安装器构建产物: ' + $p) }
}

if ($require) {
    Assert-SignedFile $setup
    foreach ($rel in @('PengPaiSettings.exe', 'PengPaiTray.exe', 'ppwb-convert.exe', 'pengpai-installer.exe', 'x64\PengPaiTSF.dll', 'x86\PengPaiTSF.dll')) {
        Assert-SignedFile (Join-Path $stage $rel)
    }
}

$manifestEntries = @()
foreach ($line in (Get-Content -LiteralPath $manifest -Encoding UTF8)) {
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    if ($line -notmatch '^([0-9a-f]{64})[ \t]+\*?(.+)$') { throw ('SHA256SUMS 行格式无效: ' + $line) }
    $hash = $Matches[1]
    $rel = $Matches[2]
    if ([IO.Path]::IsPathRooted($rel) -or $rel -match '(^|[\\/])\.\.([\\/]|$)') { throw ('SHA256SUMS 路径越界: ' + $rel) }
    $file = Join-Path $dist ($rel -replace '/', '\')
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw ('SHA256SUMS 指向的文件不存在: ' + $rel) }
    $actual = Get-Sha256Lower $file
    if ($actual -ne $hash) { throw ('暂存文件哈希不匹配: ' + $rel) }
    $manifestEntries += ($rel -replace '\\', '/')
}
$stageFiles = @(Get-ChildItem -LiteralPath $stage -Recurse -File | ForEach-Object { $_.FullName.Substring($dist.Length + 1) -replace '\\', '/' })
$manifestSet = @($manifestEntries | Sort-Object -Unique)
$stageSet = @($stageFiles | Sort-Object -Unique)
$extraFiles = @($stageSet | Where-Object { $_ -notin $manifestSet })
$missingFiles = @($manifestSet | Where-Object { $_ -notin $stageSet })
if ($extraFiles.Count -gt 0 -or $missingFiles.Count -gt 0) {
    throw ('SHA256SUMS 与暂存目录文件集合不一致；多余=' + ($extraFiles -join ', ') + '；缺少=' + ($missingFiles -join ', '))
}

New-Item -ItemType Directory -Force -Path $ReleaseDir | Out-Null
$ReleaseDir = (Resolve-Path -LiteralPath $ReleaseDir).Path
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::Open($zipPath, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($f in @(Get-ChildItem -LiteralPath $stage -Recurse -File | Sort-Object FullName)) {
        $rel = $f.FullName.Substring($stage.Length + 1) -replace '\\', '/'
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $f.FullName, ('PengPaiWubi/' + $rel), [IO.Compression.CompressionLevel]::Optimal)
    }
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $manifest, 'SHA256SUMS.txt', [IO.Compression.CompressionLevel]::Optimal)
} finally {
    $archive.Dispose()
}

$zipCheck = [IO.Compression.ZipFile]::OpenRead($zipPath)
try {
    $entryCount = @($zipCheck.Entries).Count
    if ($entryCount -ne ($manifestSet.Count + 1)) { throw ('便携包条目数异常: ' + $entryCount + '，期望 ' + ($manifestSet.Count + 1)) }
} finally {
    $zipCheck.Dispose()
}

$setupHash = Get-Sha256Lower $setup
$zipHash = Get-Sha256Lower $zipPath
$sumsHash = Get-Sha256Lower $manifest
$releaseText = @(
    ($setupHash + '  ' + $setupName),
    ($zipHash + '  ' + $zipName),
    ($sumsHash + '  SHA256SUMS.txt')
) -join "`n"
[IO.File]::WriteAllText($releaseSums, $releaseText + "`n", [Text.UTF8Encoding]::new($false))

foreach ($src in @($setup, $zipPath, $releaseSums)) {
    Copy-Item -LiteralPath $src -Destination (Join-Path $ReleaseDir (Split-Path -Leaf $src)) -Force
}

Write-Host ('[finalize] signed=' + $require + ' label=' + $Label + ' staging_files=' + $manifestSet.Count)
Write-Host ('[finalize] setup=' + $setupName + ' bytes=' + (Get-Item -LiteralPath $setup).Length + ' sha256=' + $setupHash)
Write-Host ('[finalize] portable=' + $zipName + ' bytes=' + (Get-Item -LiteralPath $zipPath).Length + ' sha256=' + $zipHash)
Write-Host ('[finalize] release_dir=' + $ReleaseDir)
