$ErrorActionPreference = 'Stop'
if (-not (Get-Command ninja -ErrorAction SilentlyContinue)) {
  choco install -y --no-progress ninja
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
if (-not (Get-Command nasm -ErrorAction SilentlyContinue)) {
  choco install -y --no-progress nasm
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
foreach ($dir in @("C:\Program Files\NASM", "C:\ProgramData\chocolatey\bin")) {
  if (Test-Path -LiteralPath $dir) {
    $dir | Out-File -FilePath $env:GITHUB_PATH -Encoding utf8 -Append
    $env:PATH = "$dir;$env:PATH"
  }
}
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) { throw "Visual Studio C++ x64 build tools not found" }
$vcvars = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" && set" | ForEach-Object {
  if ($_ -match '^([^=]+)=(.*)$') {
    [System.Environment]::SetEnvironmentVariable($matches[1], $matches[2], 'Process')
  }
}
