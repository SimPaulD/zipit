# Checks everything and puts the installer, the command line and their checksums into dist.
#
# To sign them, set ZIPIT_SIGN_COMMAND to a command that signs one file, with %1 where the
# file belongs. Without it, the last line says NOT SIGNED.
# For the Microsoft Store, -ProgramsOnly stops before the installer. build-store.ps1 goes on.
param([switch]$SkipChecks, [switch]$ProgramsOnly)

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
    cargo --config $flags build --release --locked -p zipit-app -p zipit-cli -p zipit-shell --features zipit-app/custom-protocol
}
# It shows them itself, because it is handed out alone.
$notices = (Join-Path (Get-Location) "$release\sfx-notices.txt")
Invoke-Step 'licences of self-extracting archives' {
    cargo about generate --manifest-path crates\zipit-sfx\Cargo.toml --locked --fail about-text.hbs -o $notices
}
$env:ZIPIT_NOTICES = $notices
# In front of self-extracting archives, so it has settings of its own to stay small. It isn't
# signed: an archive behind it would make the signature invalid.
Invoke-Step 'program for self-extracting archives' {
    cargo --config $flags build --profile small --locked -p zipit-sfx
}
Remove-Item Env:ZIPIT_NOTICES
Copy-Item target\small\zipit-sfx.exe "$release\zipit-sfx.exe"
foreach ($name in 'zipit-app.exe', 'zipit.exe', 'zipit-sfx.exe', 'zipit_shell.dll') {
    Test-Private (Resolve-Path "$release\$name").Path
}
# Stops if a library has a licence that isn't allowed in about.toml.
Invoke-Step 'licence notices' {
    cargo about generate --workspace --locked --fail about.hbs -o "$release\THIRD-PARTY-NOTICES.html"
}
if ($ProgramsOnly) { return }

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
# The command line without the installer. Whoever hands it out also hands out the licences.
$folder = "$release\zipit-command-line"
Remove-Item $folder, dist\zipit-command-line.zip -Recurse -ErrorAction SilentlyContinue
New-Item -ItemType Directory $folder | Out-Null
Copy-Item "$release\zipit.exe", "$release\zipit-sfx.exe", "$release\THIRD-PARTY-NOTICES.html" $folder
Copy-Item LICENSE "$folder\LICENSE.txt"
Invoke-Step 'command line' { & "$release\zipit.exe" pack $folder -o dist\zipit-command-line.zip }
# What is meant for others. The two programs are only there for checks on this PC.
$sums = foreach ($name in 'zipit-setup.exe', 'zipit-command-line.zip') {
    "$((Get-FileHash "dist\$name").Hash.ToLower())  $name"
}
Set-Content dist\SHA256SUMS.txt $sums -Encoding ascii
$sums
if ($sign) { Write-Host 'SIGNED' } else { Write-Host 'NOT SIGNED' }
