#Requires -Version 5.1
param(
    [string]$Version,
    [ValidateNotNullOrEmpty()]
    [string]$InstallDir = (Join-Path $HOME '.local\bin'),
    [ValidateNotNullOrEmpty()]
    [string]$CodexHome = (Join-Path $HOME '.codex')
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$repo = 'onichandame/den'

# Query the native processor even when PowerShell itself runs under emulation.
$cpu = Get-CimInstance -ClassName Win32_Processor | Select-Object -First 1
$arch = switch ($cpu.Architecture) {
    9  { 'x86_64' }
    12 { 'aarch64' }
    default { throw "den: unsupported Windows processor architecture $($cpu.Architecture)" }
}

if (-not $PSBoundParameters.ContainsKey('Version')) {
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -UseBasicParsing
    $Version = $release.tag_name
}
if ($Version -cnotmatch '\Av[0-9]+\.[0-9]+\.[0-9]+\z') {
    throw 'den: expected a release version of the form vX.Y.Z'
}

$asset = "den-$Version-windows-$arch.zip"
$uri = "https://github.com/$repo/releases/download/$Version/$asset"
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
$CodexHome = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($CodexHome)
$destination = Join-Path $InstallDir 'den.exe'
# Stage on the same volume so a failed download or replacement leaves den intact.
$stage = Join-Path $InstallDir ('.den-' + [guid]::NewGuid())
[void][IO.Directory]::CreateDirectory($stage)
try {
    $archive = Join-Path $stage $asset
    $candidate = Join-Path $stage 'den.exe'
    Invoke-WebRequest -Uri $uri -OutFile $archive -UseBasicParsing

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $bundle = $null
        $required = @('model.onnx', 'tokenizer.json', 'onnxruntime.dll',
                      'Bekko-LICENSE.txt', 'ONNX-LICENSE.txt', 'ThirdPartyNotices.txt')
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName -ceq 'den.exe') {
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $candidate)
                continue
            }
            if ($entry.FullName -cnotmatch '\A(den-assets-[a-zA-Z0-9_.-]+)[/\\]([^/\\]+)\z' -or
                $required -cnotcontains $Matches[2]) {
                throw "den: unexpected entry in $asset"
            }
            if (!$bundle) {
                $bundle = $Matches[1]
                $source = Join-Path $stage $bundle
                [void][IO.Directory]::CreateDirectory($source)
            }
            if ($bundle -cne $Matches[1]) { throw "den: multiple asset directories in $asset" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $source $Matches[2]))
        }
        if ($bundle -and $zip.Entries.Count -ne ($required.Count + 1)) {
            throw "den: incomplete offline bundle in $asset"
        }
    } finally {
        $zip.Dispose()
    }

    $reported = & $candidate --version
    if ($LASTEXITCODE -ne 0 -or "$reported" -cne "den $($Version.Substring(1))") {
        throw "den: $asset did not report the expected version $Version"
    }

    if (!$bundle -and $Version -cnotmatch '^v0\.(1\.\d+|2\.\d+|3\.[01])$') {
        $helpText = & $candidate --help
        if ($LASTEXITCODE -ne 0 -or $helpText -cnotcontains 'Embedded encoder') {
            throw "den: missing offline model in $asset"
        }
    }
    if ($bundle) {
        $models = & $candidate model list --data-dir (Join-Path $stage 'empty')
        if ($LASTEXITCODE -ne 0 -or !$models) { throw "den: invalid offline bundle in $asset" }
        $assets = Join-Path $InstallDir $bundle
        $directory = [IO.Directory]::CreateDirectory($assets)
        if ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "den: refusing to install into a linked directory $assets"
        }
        foreach ($name in $required) {
            $from = Join-Path $source $name
            $to = Join-Path $assets $name
            if (![IO.File]::Exists($to)) {
                [IO.File]::Move($from, $to)
            } elseif ((Get-FileHash -LiteralPath $from).Hash -ne (Get-FileHash -LiteralPath $to).Hash) {
                [IO.File]::Replace($from, $to, [NullString]::Value)
            }
        }
    }

    if (-not [IO.File]::Exists($destination)) {
        [IO.File]::Move($candidate, $destination)
    } elseif ((Get-FileHash -LiteralPath $candidate).Hash -ne (Get-FileHash -LiteralPath $destination).Hash) {
        # Windows can briefly keep either executable open after a process exits.
        # Retry only sharing and lock violations, without deleting the old binary.
        for ($attempt = 0; ; $attempt++) {
            try {
                [IO.File]::Replace($candidate, $destination, [NullString]::Value)
                break
            } catch {
                $cause = $_.Exception.GetBaseException()
                if ($cause -isnot [IO.IOException] -or ($cause.HResult -band 0xffff) -notin 32, 33) {
                    throw
                }
                if ($attempt -ge 20) {
                    throw "den: could not replace $destination. Run 'den daemon stop' in each active repository and retry. $_"
                }
                Start-Sleep -Milliseconds 250
            }
        }
    }
    Write-Output "Installed den $Version at $destination"
    if (($env:PATH -split ';') -notcontains $InstallDir) {
        Write-Output "Add $InstallDir to PATH."
    }
    # A standalone skill is not an opt-in. Let den validate its receipt and files.
    if ([IO.File]::Exists((Join-Path $CodexHome 'skills\den\.install.json'))) {
        try {
            & $destination codex install --codex-home $CodexHome
            if ($LASTEXITCODE -ne 0) { throw "den codex install exited with $LASTEXITCODE" }
        } catch {
            Write-Warning "CLI installed, but Codex update failed. Resolve the error and rerun the installer. $_"
        }
    }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
