param(
    [Parameter(Mandatory = $true)]
    [string]$LibraryPrefix,
    [string]$BuildRoot = (Join-Path $PSScriptRoot '..\target\moonlight'),
    [string]$Generator = 'Visual Studio 17 2022'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$prefix = (Resolve-Path -LiteralPath $LibraryPrefix).Path
$build = [IO.Path]::GetFullPath($BuildRoot)
New-Item -ItemType Directory -Force -Path $build | Out-Null

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "$Program failed with exit code $LASTEXITCODE" }
}

function Get-Source([string]$Name, [string]$Uri, [string]$Revision) {
    $path = Join-Path $build $Name
    if (!(Test-Path -LiteralPath $path)) {
        Invoke-Checked git @('clone', '--no-checkout', '--filter=blob:none', $Uri, $path)
        Invoke-Checked git @('-C', $path, 'checkout', '--detach', $Revision)
    }
    $head = & git -C $path rev-parse HEAD
    if ($LASTEXITCODE -ne 0 -or $head -ne $Revision) { throw "Unexpected revision in $path" }
    if (& git -C $path status --porcelain --untracked-files=no) { throw "Modified source in $path" }
    Invoke-Checked git @('-C', $path, 'submodule', 'update', '--init', '--recursive')
    return $path
}

$core = Get-Source 'moonlight-common-c' 'https://github.com/moonlight-stream/moonlight-common-c.git' 'b9260364ceec3cdf41cd617aab11a7a0bdbdbc6c'
$curl = Get-Source 'curl' 'https://github.com/curl/curl.git' 'e84766b621302deca6061aa5687a24e73bfaabbe'
$output = Join-Path $build 'build'
Invoke-Checked cmake @('-S', (Join-Path $root 'native\moonlight'), '-B', $output, '-G', $Generator, '-A', 'x64',
    "-DMOONLIGHT_CORE_SOURCE=$core", "-DCURL_SOURCE=$curl", "-DCMAKE_PREFIX_PATH=$prefix", "-DOPENSSL_ROOT_DIR=$prefix")
Invoke-Checked cmake @('--build', $output, '--config', 'Release', '--parallel')
Write-Host "Helper built at $output\Release\macbridge-moonlight.exe"
