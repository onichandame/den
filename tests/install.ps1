# Exercise the packaged executable without depending on a published release.
param(
    [Parameter(Mandatory)][string]$ArchivePath,
    [Parameter(Mandatory)][string]$Version
)

$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.ps1'
$package = Get-Item -LiteralPath $ArchivePath
if (@("den-$Version-windows-x86_64.zip", "den-$Version-windows-aarch64.zip") -cnotcontains $package.Name) {
    throw "Unexpected release filename: $($package.Name)"
}

# Replace only the HTTP calls. The installer must select the native asset.
$requests = @{ latest = 0; downloads = 0; tag = $Version; built = $Version }
function Invoke-RestMethod {
    param([string]$Uri, [switch]$UseBasicParsing)
    if ($Uri -cne 'https://api.github.com/repos/onichandame/den/releases/latest') {
        throw "Unexpected release URL: $Uri"
    }
    $requests.latest++
    return @{ tag_name = $requests.tag }
}

function Invoke-WebRequest {
    param([string]$Uri, [string]$OutFile, [switch]$UseBasicParsing)
    $filename = $package.Name.Replace($requests.built, $requests.tag)
    $expected = "https://github.com/onichandame/den/releases/download/$($requests.tag)/$filename"
    if ($Uri -cne $expected) { throw "Expected $expected, got $Uri" }
    $requests.downloads++
    Copy-Item -LiteralPath $package.FullName -Destination $OutFile
}

$bin = Join-Path ([IO.Path]::GetTempPath()) "den install $([guid]::NewGuid())"
$exe = Join-Path $bin 'den.exe'
$codexHome = "$bin codex"
$originalPath = $env:PATH
try {
    $env:PATH = "$bin$([IO.Path]::PathSeparator)$originalPath"
    & $installer -InstallDir $bin -CodexHome $codexHome
    if (Test-Path -LiteralPath $codexHome) { throw 'First install enabled Codex' }
    if ($requests.latest -ne 1 -or $requests.downloads -ne 1) { throw 'Expected latest release' }
    $actual = & $exe --version
    if ($LASTEXITCODE -ne 0 -or $actual -cne "den $($Version.Substring(1))") {
        throw "Unexpected installed version: $actual"
    }

    $root = Join-Path $bin 'project'
    if (@(Get-ChildItem -LiteralPath $bin -Force).Count -ne 1) { throw 'Expected only den.exe' }
    git init -q $root
    if ($LASTEXITCODE -ne 0) { throw 'git init failed' }
    try {
        Set-Content -Encoding Ascii -LiteralPath (Join-Path $root '.gitattributes') -Value '*.md den-knowledge'
        Set-Content -Encoding Ascii -LiteralPath (Join-Path $root 'note.md') -Value 'A violet lighthouse'
        $results = & $exe search 'violet lighthouse' --repo $root --compact
        if ($LASTEXITCODE -ne 0 -or "$results" -notmatch 'note\.md:1' -or (Test-Path -LiteralPath (Join-Path $root ".den/model.json"))) {
            throw "Offline search failed: $results"
        }
    } finally {
        & $exe daemon stop --repo $root
        Remove-Item -LiteralPath $root -Recurse -Force
    }

    # Reproduce a managed previous skill with a matching receipt.
    & $exe codex install --codex-home $codexHome
    if ($LASTEXITCODE -ne 0) { throw 'Codex setup failed' }
    $skill = Join-Path $codexHome 'skills\den\SKILL.md'
    $receipt = Join-Path $codexHome 'skills\den\.install.json'
    $hooks = Join-Path $codexHome 'hooks.json'
    $expectedSkill = (Get-FileHash -LiteralPath $skill).Hash
    $expectedHooks = (Get-FileHash -LiteralPath $hooks).Hash
    [IO.File]::WriteAllText($skill, 'old skill')
    $state = [IO.File]::ReadAllText($receipt) | ConvertFrom-Json
    $state.skill_sha256 = (Get-FileHash -LiteralPath $skill).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText($receipt, ($state | ConvertTo-Json))
    $hash = (Get-FileHash -LiteralPath $exe).Hash
    Set-Content -LiteralPath $exe -Value 'old binary'
    # Allow hashing but deny replacement until the installer retries. Scope
    # the sleep override to this upgrade so the test needs no timing race.
    & {
        $held = [IO.File]::Open($exe, 'Open', 'Read', 'Read')
        function Start-Sleep {
            param([int]$Milliseconds)
            $held.Dispose()
            Microsoft.PowerShell.Utility\Start-Sleep -Milliseconds $Milliseconds
        }
        try {
            & $installer -InstallDir $bin -Version $Version -CodexHome $codexHome
            if ($held.CanRead) { throw 'Expected the installer to retry a sharing violation' }
        } finally {
            $held.Dispose()
        }
    }
    if ((Get-FileHash -LiteralPath $exe).Hash -ne $hash) { throw 'Upgrade after a file lock failed' }
    if ((Get-FileHash -LiteralPath $skill).Hash -ne $expectedSkill -or
        (Get-FileHash -LiteralPath $hooks).Hash -ne $expectedHooks) {
        throw 'Upgrade failed to update the skill or changed an existing hook'
    }
    [IO.File]::WriteAllText($skill, 'local edit')
    & $installer -InstallDir $bin -Version $Version -CodexHome $codexHome
    if ([IO.File]::ReadAllText($skill) -cne 'local edit') { throw 'Overwrote an edited skill' }
    if ($requests.latest -ne 1 -or (Get-FileHash -LiteralPath $exe).Hash -ne $hash) {
        throw 'Pinned upgrade or reinstall failed'
    }

    # The wrong release must not replace a different installation.
    Set-Content -LiteralPath $exe -Value 'keep this file'
    $beforeHash = (Get-FileHash -LiteralPath $exe).Hash
    $requests.tag = 'v999.999.999'
    $before = $requests.downloads
    $rejected = $false
    try { & $installer -InstallDir $bin -Version $requests.tag -CodexHome $codexHome }
    catch {
        if ($_.Exception.Message -notlike '*expected version*') { throw }
        $rejected = $true
    }
    if (!$rejected -or $requests.downloads -ne ($before + 1)) {
        throw 'Expected installer to reject a mismatched binary'
    }
    if ((Get-FileHash -LiteralPath $exe).Hash -ne $beforeHash -or
        @(Get-ChildItem -LiteralPath $bin -Force).Count -ne 1) {
        throw 'Failed upgrade changed the installation or left temporary files'
    }
}
finally {
    $env:PATH = $originalPath
    if (Test-Path -LiteralPath $codexHome) { Remove-Item -LiteralPath $codexHome -Recurse -Force }
    if (Test-Path -LiteralPath $bin) { Remove-Item -LiteralPath $bin -Recurse -Force }
}
