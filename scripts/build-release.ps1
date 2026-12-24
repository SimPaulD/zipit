# Checks everything and puts the installer, the command line and their checksums into dist.
#
# To sign them, set ZIPIT_SIGN_COMMAND to a command that signs one file, with %1 where the
# file belongs. Without it, the last line says NOT SIGNED.
param([switch]$SkipChecks)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$release = 'target\release'

function Invoke-Step($what, [scriptblock]$step) {
    Write-Host "== $what"
    & $step
    if ($LASTEXITCODE -ne 0) { throw "$what failed" }
}
function Invoke-Sign($file) {
    $command = $env:ZIPIT_SIGN_COMMAND.Replace('%1', "`"$file`"")
    # The outer quotes are for cmd, which removes them.
    Invoke-Step "sign $(Split-Path $file -Leaf)" { cmd /d /s /c "`"$command`"" }
}

if ($SkipChecks) { Write-Host 'CHECKS SKIPPED' }
else {
    Invoke-Step 'tests' { cargo test --workspace --quiet }
    Invoke-Step 'code check' { cargo clippy --workspace --all-targets --quiet -- -D warnings }
}
# Otherwise the programs, and so every self-extracting archive, would tell where they were
# built, with the name of the user. Added to what .cargo\config.toml says.
$flags = "--remap-path-prefix=$HOME=~", '-Clink-arg=/PDBALTPATH:%_PDB%'
$flags = 'target.x86_64-pc-windows-msvc.rustflags=[' + (($flags | ForEach-Object { "'$_'" }) -join ',') + ']'
function Test-Private($file) {
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($file))
    if ($text -match "(?i)Users[\\/]+$([regex]::Escape((Split-Path $HOME -Leaf)))") {
        throw "$file tells who built it"
    }
}
Invoke-Step 'programs' {
    cargo --config $flags build --release --locked -p zipit-app -p zipit-cli --features zipit-app/custom-protocol
}
# In front of self-extracting archives, so it has settings of its own to stay small. It isn't
# signed: an archive behind it would make the signature invalid.
Invoke-Step 'program for self-extracting archives' {
    cargo --config $flags build --profile small --locked -p zipit-sfx
}
Copy-Item target\small\zipit-sfx.exe "$release\zipit-sfx.exe"
foreach ($name in 'zipit-app', 'zipit', 'zipit-sfx') { Test-Private (Resolve-Path "$release\$name.exe").Path }
# Stops if a library has a licence that isn't allowed in about.toml.
Invoke-Step 'licence notices' {
    cargo about generate --workspace --locked --fail about.hbs -o "$release\THIRD-PARTY-NOTICES.html"
}

$sign = [bool]$env:ZIPIT_SIGN_COMMAND
$windows = @{}
if ($sign) {
    # This one is also handed out by itself. Tauri signs everything in the installer.
    Invoke-Sign (Resolve-Path "$release\zipit.exe").Path
    $windows.signCommand = $env:ZIPIT_SIGN_COMMAND
}
$extra = "$((Resolve-Path $release).Path)\signing.conf.json"
# Out-File and Set-Content would add a mark that Tauri can't read.
[IO.File]::WriteAllText($extra, (@{ bundle = @{ windows = $windows } } | ConvertTo-Json -Depth 5))
Remove-Item "$release\bundle\nsis\*.exe" -ErrorAction SilentlyContinue
Push-Location crates\zipit-app
try {
    Invoke-Step 'installer' {
        cargo tauri bundle --config tauri.release.conf.json --config $extra
    }
}
finally {
    Pop-Location
    # The command may contain a password.
    Remove-Item $extra
}

New-Item -ItemType Directory dist -Force | Out-Null
Copy-Item "$release\bundle\nsis\*-setup.exe" dist\zipit-setup.exe
Copy-Item "$release\zipit.exe" dist\zipit.exe
Copy-Item "$release\zipit-sfx.exe" dist\zipit-sfx.exe
$sums = foreach ($name in 'zipit-setup.exe', 'zipit.exe', 'zipit-sfx.exe') {
    "$((Get-FileHash "dist\$name").Hash.ToLower())  $name"
}
Set-Content dist\SHA256SUMS.txt $sums -Encoding ascii
$sums
if ($sign) { Write-Host 'SIGNED' } else { Write-Host 'NOT SIGNED' }
