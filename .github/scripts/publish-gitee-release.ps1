[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Tag,
    [Parameter(Mandatory = $true)][string]$Label,
    [Parameter(Mandatory = $true)][string]$Commit,
    [Parameter(Mandatory = $true)][string]$ReleaseDir,
    [Parameter(Mandatory = $true)][string]$BodyFile,
    [string]$Repo = 'coolglay/pengpai-wubi'
)

$ErrorActionPreference = 'Stop'
$token = $env:GITEE_TOKEN
if ([string]::IsNullOrWhiteSpace($token)) { throw '缺少 GITEE_TOKEN 环境变量（GitHub Actions secret）' }
try {
    $api = 'https://gitee.com/api/v5/repos/' + $Repo
    $assets = @(
        ('PengPaiWubi-Setup-' + $Label + '.exe'),
        ('PengPaiWubi-' + $Label + '-portable.zip'),
        'RELEASE-SHA256SUMS.txt'
    )
    foreach ($name in $assets) {
        if (-not (Test-Path -LiteralPath (Join-Path $ReleaseDir $name) -PathType Leaf)) { throw ('缺少待上传文件: ' + $name) }
    }
    if (-not (Test-Path -LiteralPath $BodyFile -PathType Leaf)) { throw ('缺少发行说明文件: ' + $BodyFile) }
    $body = [IO.File]::ReadAllText($BodyFile, [Text.Encoding]::UTF8)
    $release = $null
    try {
        $release = Invoke-RestMethod -Method Get -Uri ($api + '/releases/tags/' + [uri]::EscapeDataString($Tag)) -ErrorAction Stop
    } catch {
        $release = $null
    }
    if (-not $release -or -not $release.id) {
        $form = @{
            access_token = $token
            tag_name = $Tag
            name = ('鹏派五笔 ' + $Label + '（开源版）')
            body = $body
            prerelease = 'false'
            target_commitish = $Commit
        }
        $release = Invoke-RestMethod -Method Post -Uri ($api + '/releases') -Body $form -ErrorAction Stop
        Write-Host ('[gitee] created release id=' + $release.id + ' tag=' + $release.tag_name)
    } else {
        Write-Host ('[gitee] reuse existing release id=' + $release.id + ' tag=' + $release.tag_name)
    }
    if (-not $release.id) { throw 'Gitee release id 缺失' }
    $attachments = @(Invoke-RestMethod -Method Get -Uri ($api + '/releases/' + $release.id + '/attach_files'))
    $existing = @($attachments | ForEach-Object { $_.name })
    foreach ($name in $assets) {
        if ($existing -contains $name) {
            Write-Host ('[gitee] skip existing ' + $name)
            continue
        }
        $path = Join-Path $ReleaseDir $name
        $sha = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
        Write-Host ('[gitee] upload ' + $name + ' bytes=' + (Get-Item -LiteralPath $path).Length + ' sha256=' + $sha)
        $uri = $api + '/releases/' + $release.id + '/attach_files?access_token=' + [uri]::EscapeDataString($token)
        $out = & curl.exe -sS --retry 5 --retry-all-errors --retry-delay 3 --connect-timeout 20 --max-time 420 -F ('file=@' + $path) $uri 2>&1
        $code = $LASTEXITCODE
        $text = ($out -join "`n")
        if ($text.Contains($token)) { $text = $text.Replace($token, '***') }
        if ($code -ne 0) { throw ('curl exit=' + $code + ' for ' + $name + ' resp=' + $text.Substring(0, [Math]::Min(400, $text.Length))) }
        try { $j = $text | ConvertFrom-Json } catch { throw ('非 JSON 上传响应 (' + $name + '): ' + $text.Substring(0, [Math]::Min(400, $text.Length))) }
        if (-not $j.id) { throw ('上传响应缺少 id (' + $name + '): ' + $text.Substring(0, [Math]::Min(400, $text.Length))) }
        Write-Host ('[gitee] uploaded ' + $name + ' id=' + $j.id + ' size=' + $j.size)
    }
    Write-Host ('[gitee] done tag=' + $Tag + ' release_id=' + $release.id)
} catch {
    $msg = $_.Exception.Message
    if ($_.ErrorDetails -and $_.ErrorDetails.Message) { $msg = $_.ErrorDetails.Message }
    if ($msg -and $token) { $msg = $msg.Replace($token, '***') }
    throw ('[gitee] ' + $msg)
} finally {
    $token = $null
}
