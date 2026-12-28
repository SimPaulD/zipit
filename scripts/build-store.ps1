# Puts the finished programs into dist\zipit.msix, the package for the Microsoft Store.
# Run build-release.ps1 first. The package isn't signed: the Store does that itself, and
# without a signature Windows doesn't install it.
#
# The Store gives out the real name and publisher. These are for tests.
param([string]$Name = 'SimPaulD.zipit', [string]$Publisher = 'CN=zipit-test',
    [string]$Author = 'SimPaulD', [string]$Title = 'zipit')

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$release = 'target\release'
$tools = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $tools) { throw 'The Windows SDK is missing' }
function Invoke-Tool($tool, $options) {
    $said = & "$($tools.DirectoryName)\$tool" @options
    if ($LASTEXITCODE -ne 0) { $said | Write-Host; throw "$tool failed" }
}

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+)"').Matches[0].Groups[1].Value
# The number of the menu, as the library has it.
$found = Select-String -Path crates\zipit-shell\src\lib.rs -Pattern 'from_u128\(0x([0-9a-f]{8})_([0-9a-f]{4})_([0-9a-f]{4})_([0-9a-f]{4})_([0-9a-f]{12})\)'
$menu = ($found.Matches[0].Groups[1..5] | ForEach-Object Value) -join '-'
# The installer's list of types and their names, so that there is only one.
$types = @(@{ Ext = 'zipit'; Text = 'zipit archive' })
$types += Select-String -Path crates\zipit-app\installer\hooks.nsh -Pattern '^\s*!insertmacro \$\{DO\} "(.+)" "(.+)"' |
    ForEach-Object { @{ Ext = $_.Matches[0].Groups[1].Value; Text = $_.Matches[0].Groups[2].Value } }
if ($types.Count -lt 20) { throw 'The list of types was not found' }
$types = $types | ForEach-Object { @"
        <uap3:Extension Category="windows.fileTypeAssociation">
          <uap3:FileTypeAssociation Name="zipit.$($_.Ext)">
            <uap:DisplayName>$($_.Text)</uap:DisplayName>
            <uap:Logo>pictures\File.png</uap:Logo>
            <uap:SupportedFileTypes><uap:FileType>.$($_.Ext)</uap:FileType></uap:SupportedFileTypes>
          </uap3:FileTypeAssociation>
        </uap3:Extension>
"@ }

$folder = "$release\store"
Remove-Item $folder -Recurse -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$folder\pictures" | Out-Null
Copy-Item "$release\zipit-app.exe", "$release\zipit.exe", "$release\zipit-sfx.exe", "$release\zipit_shell.dll",
    "$release\THIRD-PARTY-NOTICES.html" $folder
Copy-Item LICENSE "$folder\LICENSE.txt"
Copy-Item store\pictures\* "$folder\pictures"
$text = [IO.File]::ReadAllText((Resolve-Path store\AppxManifest.xml))
$text = $text -replace '(?s)<!--.*?-->\s*'
$values = @{ NAME = $Name; PUBLISHER = $Publisher; AUTHOR = $Author; TITLE = $Title
    VERSION = "$version.0"; MENU = $menu; TYPES = $types -join "`r`n" }
foreach ($key in $values.Keys) { $text = $text.Replace("{$key}", $values[$key]) }
if ($text -match '\{[A-Z]+\}') { throw "Nothing was filled in for $($Matches[0])" }
$full = (Resolve-Path $folder).Path
[IO.File]::WriteAllText("$full\AppxManifest.xml", $text)

# Lets Windows choose among the sizes of a picture.
Invoke-Tool makepri.exe @('createconfig', '/cf', "$release\store-pri.xml", '/dq', 'en-US', '/o')
Invoke-Tool makepri.exe @('new', '/pr', $full, '/cf', "$release\store-pri.xml", '/of', "$full\resources.pri", '/o')
New-Item -ItemType Directory dist -Force | Out-Null
Invoke-Tool makeappx.exe @('pack', '/d', $full, '/p', 'dist\zipit.msix', '/o')
Write-Host "dist\zipit.msix: version $version.0, $($types.Count) file types, $([math]::Round((Get-Item dist\zipit.msix).Length / 1MB, 1)) MB, NOT SIGNED"
