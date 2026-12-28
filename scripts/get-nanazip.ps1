# For GitHub's machines: puts NanaZip in front of the 7-Zip they have, as the command 7z. The
# tests compare zipit with it, and 7-Zip can't create all types they need.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$version = '7.0.1935.0'
$hash = 'dae6eafa1acc8a03b31a6add81b81bebe705589bfa95cdbf2a881e7415bc1917'
$folder = Join-Path $env:RUNNER_TEMP 'nanazip'
$zip = "$folder.zip"
Invoke-WebRequest "https://github.com/M2Team/NanaZip/releases/download/$version/NanaZipPreview_${version}_Binaries.zip" -OutFile $zip
if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $hash) { throw 'This is another file than expected' }
Expand-Archive $zip $folder
Copy-Item "$folder\x64\NanaZip.Universal.Console.exe" "$folder\x64\7z.exe"
Add-Content $env:GITHUB_PATH "$folder\x64"
