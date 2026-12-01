[CmdletBinding()]
param(
    [string]$PlatformTools,
    [string]$ReleaseDirectory = (Join-Path $PSScriptRoot '..\target\release'),
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\dist')
)

$ErrorActionPreference = 'Stop'

if ($PlatformTools) {
    $candidates = @($PlatformTools, (Join-Path $PlatformTools 'platform-tools'))
} else {
    $candidates = @(
        foreach ($sdk in @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT)) {
            if ($sdk) { Join-Path $sdk 'platform-tools' }
        }
        if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'Android\Sdk\platform-tools' }
        $adb = Get-Command adb.exe -CommandType Application -ErrorAction SilentlyContinue
        if ($adb) { Split-Path -Parent $adb.Source }
    )
}
$toolsDirectory = $candidates | Where-Object {
    Test-Path -LiteralPath (Join-Path $_ 'adb.exe') -PathType Leaf
} | Select-Object -First 1
if (-not $toolsDirectory) {
    throw 'Cannot find Android SDK Platform-Tools. Pass -PlatformTools with the SDK or platform-tools directory.'
}

# Resolve all inputs before touching the output. Keep the SDK notice with its binaries.
$companion = Get-Item -LiteralPath (Join-Path $ReleaseDirectory 'wlan-adb-companion.exe')
$files = @($companion) + @(foreach ($name in 'adb.exe', 'AdbWinApi.dll', 'AdbWinUsbApi.dll', 'NOTICE.txt') {
    Get-Item -LiteralPath (Join-Path $toolsDirectory $name)
})

$loader = Join-Path $ReleaseDirectory 'WebView2Loader.dll'
if (Test-Path -LiteralPath $loader -PathType Leaf) {
    $files += Get-Item -LiteralPath $loader
} elseif (Get-Command objdump.exe -CommandType Application -ErrorAction SilentlyContinue) {
    # GNU builds import the loader dynamically. MSVC normally links it statically.
    $imports = & objdump.exe -p $companion.FullName | Select-String 'DLL Name:\s+WebView2Loader\.dll\s*$'
    if ($LASTEXITCODE -ne 0) { throw "Could not inspect $($companion.FullName)." }
    if ($imports) { throw "This companion requires $loader. Rebuild it before packaging." }
}

$output = [System.IO.Directory]::CreateDirectory($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory))
foreach ($file in $files) {
    $destination = Join-Path $output.FullName $file.Name
    if ((Test-Path -LiteralPath $destination -PathType Leaf) -and
        (Get-FileHash -LiteralPath $destination).Hash -eq (Get-FileHash -LiteralPath $file.FullName).Hash) {
        continue
    }
    Copy-Item -LiteralPath $file.FullName -Destination $destination -Force
}
Write-Output "Packaged the Windows companion and ADB in $($output.FullName)."
