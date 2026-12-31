[CmdletBinding()]
param(
    [string]$SourceRoot = '',
    [string]$SignedDir = '',
    [Parameter(Mandatory = $true)][string]$Label
)

$ErrorActionPreference = 'Stop'
if (-not $SourceRoot) { $SourceRoot = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) '源码' }
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path
if (-not $SignedDir) { $SignedDir = Join-Path $SourceRoot 'target\signing\installer-signed' }
if (-not (Test-Path -LiteralPath $SignedDir)) { throw ('缺少签名产物目录: ' + $SignedDir) }
$SignedDir = (Resolve-Path -LiteralPath $SignedDir).Path
$name = 'PengPaiWubi-Setup-' + $Label + '.exe'
$src = Join-Path $SignedDir $name
if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
    $found = @(Get-ChildItem -LiteralPath $SignedDir -Recurse -File | ForEach-Object { $_.FullName.Substring($SignedDir.Length + 1) }) -join ', '
    throw ('签名产物缺少 ' + $name + '；实际文件: ' + $found)
}
$sig = Get-AuthenticodeSignature -LiteralPath $src
if ($sig.Status -ne 'Valid') { throw ('安装器 Authenticode 校验失败: Status=' + $sig.Status + ' ' + $sig.StatusMessage) }
$subject = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '(无签名证书)' }
$timestamp = if ($sig.TimeStamperCertificate) { 'present' } else { 'absent' }
Write-Host ('[installer-sign-applied] | subject=' + $subject + ' | timestamp=' + $timestamp)
$dst = Join-Path (Join-Path $SourceRoot 'target\dist') $name
if (-not (Test-Path -LiteralPath (Split-Path -Parent $dst))) { throw ('缺少安装器输出目录: ' + (Split-Path -Parent $dst)) }
Copy-Item -LiteralPath $src -Destination $dst -Force
Write-Host ('[installer-sign-applied] ' + $name)
