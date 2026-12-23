# Installs zipit, uses it like Explorer does, uninstalls it, and compares what is left.
# Shows windows for about a minute. Run it in a normal PowerShell window.
param([Parameter(Mandatory)][string]$Setup, [string]$Log = "$env:TEMP\zipit-check.txt",
    # Only clicks through the installer.
    [switch]$OnlyPages)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
Add-Type -Namespace Zipit -Name Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr canvas, uint flags);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr w, System.Text.StringBuilder l);
'@
$Setup = (Resolve-Path $Setup).Path
$app = "$env:LOCALAPPDATA\zipit"
$settings = "$env:APPDATA\zipit"
$work = Join-Path $env:TEMP ("zipit check " + [guid]::NewGuid().ToString('N').Substring(0, 6))
$script:failed = 0
Set-Content $Log "zipit install check" -Encoding utf8

function Write-Line($text) { Write-Host $text; Add-Content $Log $text -Encoding utf8 }
function Test-That($what, $ok, $detail) {
    if ($ok) { Write-Line "ok      $what" }
    else { $script:failed++; Write-Line "FAILED  $what  $detail" }
}
function Wait-For($what, [scriptblock]$check, $seconds = 20) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        $found = & $check
        if ($found) { return $found }
        Start-Sleep -Milliseconds 100
    }
    Write-Line "        waited too long for: $what"
}

# Everything an installer could change, one line each.
function Get-State {
    $keys = 'HKCU\Software\Classes', 'HKCU\Software\RegisteredApplications', 'HKCU\Software\zipit',
        'HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall',
        'HKCU\Software\Microsoft\Windows\CurrentVersion\Run'
    foreach ($key in $keys) {
        $file = "$work\export.reg"
        # Not every key exists.
        cmd /c "reg export `"$key`" `"$file`" /y >nul 2>nul"
        if ($LASTEXITCODE -ne 0) { continue }
        $at = ''
        foreach ($line in [IO.File]::ReadAllLines($file)) {
            if ($line.StartsWith('[')) { $at = $line }
            # Windows itself keeps notes about started programs here.
            if ($line -and $at -notmatch 'Local Settings\\') { "$at $line" }
        }
        Remove-Item $file
    }
    $places = $env:LOCALAPPDATA, $env:APPDATA, "$env:LOCALAPPDATA\Programs", $env:TEMP,
        "$env:APPDATA\Microsoft\Windows\Start Menu\Programs", [Environment]::GetFolderPath('Desktop')
    foreach ($place in $places) {
        Get-ChildItem $place -Filter '*zipit*' -Force | Where-Object { $_.FullName -ne $work -and $_.FullName -ne $Log } |
            ForEach-Object { "file $($_.FullName)" }
    }
}
function Get-Handlers {
    foreach ($type in 'zip', '7z', 'rar') {
        $choice = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.$type\UserChoice"
        "$type $((Get-ItemProperty $choice -ErrorAction SilentlyContinue).ProgId) $(cmd /c "assoc .$type 2>nul")"
    }
}

function Get-Windows { @(Get-Process zipit-app -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 }) }
# All texts and buttons of a window.
function Get-Parts($process) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    $window.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)
}
function Find-Part($process, $name) {
    foreach ($part in Get-Parts $process) { if ($part.Current.Name -like $name) { return $part } }
}
function Invoke-Part($part) { $part.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke() }
# Next, I Agree and Finish are the same button. A click would need the window in front.
function Step-Wizard($wizard) { [void][Zipit.Native]::PostMessage($wizard.MainWindowHandle, 0x111, 1, 0) }
function Get-Text($part) {
    $text = New-Object Text.StringBuilder 20000
    [void][Zipit.Native]::SendMessage([IntPtr]$part.Current.NativeWindowHandle, 0xD, 20000, $text)
    "$text"
}
function Wait-Window($name) {
    Wait-For "a window with '$name'" { foreach ($w in Get-Windows) { if (Find-Part $w $name) { return $w } } }
}
function Save-Picture($process, $name) {
    $at = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle).Current.BoundingRectangle
    $picture = New-Object Drawing.Bitmap ([int]$at.Width), ([int]$at.Height)
    $graphics = [Drawing.Graphics]::FromImage($picture)
    $canvas = $graphics.GetHdc()
    # Draws only this window, whatever is in front of it.
    [void][Zipit.Native]::PrintWindow($process.MainWindowHandle, $canvas, 2)
    $graphics.ReleaseHdc($canvas)
    $picture.Save([IO.Path]::ChangeExtension($Log, "$name.png"))
}
function Close-Windows {
    Get-Process zipit-app -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$app\*" } | Stop-Process
    [void](Wait-For 'zipit to end' { -not (Get-Process zipit-app -ErrorAction SilentlyContinue) })
}
# Does what Explorer does with these selected files.
function Invoke-Menu($folder, $filter, $verb) {
    $items = (New-Object -ComObject Shell.Application).Namespace($folder).Items()
    $items.Filter(0x40 -bor 0x20, $filter)
    $items.InvokeVerbEx($verb)
}
function Get-Menu($path) {
    $folder = (New-Object -ComObject Shell.Application).Namespace((Split-Path $path))
    @($folder.ParseName((Split-Path $path -Leaf)).Verbs() | ForEach-Object { $_.Name -replace '&' })
}
# Which app opens .zipit files by default.
function Get-Handler { (Get-Item 'HKCU:\Software\Classes\.zipit' -ErrorAction SilentlyContinue).GetValue('') }
function Uninstall-App($options) {
    Start-Process "$app\uninstall.exe" $options -Wait
    # The uninstaller goes on in a copy of itself.
    [void](Wait-For 'the uninstaller' { -not (Test-Path "$app\zipit-app.exe") })
    Start-Sleep 2
}

if (Test-Path $app) { throw "$app already exists. Uninstall zipit first." }
if (Test-Path $settings) { throw "$settings already exists. This check would delete it." }
if (Get-Process zipit-app -ErrorAction SilentlyContinue) { throw 'zipit is running. Close it first.' }
New-Item -ItemType Directory $work | Out-Null
try {
    $before = @(Get-State); $handlers = @(Get-Handlers)
    Write-Line "before: $($before.Count) lines"

    if (-not $OnlyPages) {
    Start-Process $Setup '/S' -Wait
    foreach ($file in 'zipit-app.exe', 'zipit.exe', 'file.ico', 'uninstall.exe') {
        Test-That "$file is installed" (Test-Path "$app\$file")
    }
    $link = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\zipit.lnk"
    Test-That 'Start menu entry' (Test-Path $link)
    Test-That 'other archive types keep their app' (-not (Compare-Object $handlers @(Get-Handlers)))
    $changes = Compare-Object $before @(Get-State) | Where-Object SideIndicator -eq '=>'
    Write-Line "installed, new lines:"
    $changes | ForEach-Object { Write-Line "        $($_.InputObject)" }

    Start-Process $link
    Test-That 'starts from the Start menu' (Wait-Window 'Drop files or a folder*')
    Close-Windows

    New-Item -ItemType Directory "$work\My Game" | Out-Null
    Set-Content "$work\My Game\a.txt" ('hello ' * 1000)
    & "$app\zipit.exe" pack "$work\My Game" | Out-Null
    Test-That 'the command line packs' ($LASTEXITCODE -eq 0 -and (Test-Path "$work\My Game.zipit"))
    Remove-Item "$work\My Game" -Recurse

    Start-Process "$work\My Game.zipit"
    $window = Wait-Window 'My Game.zipit'
    Test-That 'a double click opens an archive' $window
    if ($window) {
        Invoke-Part (Wait-For 'the button' { Find-Part $window 'Extract all' })
        Test-That 'and it can be extracted' (Wait-For 'the file' { Test-Path "$work\My Game\a.txt" })
    }
    Close-Windows

    $menu = Get-Menu "$work\My Game.zipit"
    foreach ($entry in 'Extract here', 'Extract to folder', 'Pack with zipit') {
        Test-That "menu entry: $entry" ($menu -contains $entry) ($menu -join ', ')
    }
    Test-That 'folders can be packed' ((Get-Menu "$work\My Game") -contains 'Pack with zipit')

    Remove-Item "$work\My Game" -Recurse
    Invoke-Menu $work '*.zipit' 'zipit.folder'
    Test-That 'Extract to folder works' (Wait-For 'the file' { Test-Path "$work\My Game\a.txt" })
    Close-Windows
    Remove-Item "$work\My Game" -Recurse
    Invoke-Menu $work '*.zipit' 'zipit.here'
    Test-That 'Extract here works' (Wait-For 'the file' { Get-ChildItem $work -Recurse -Filter a.txt })
    Close-Windows

    New-Item -ItemType Directory "$work\archives" | Out-Null
    1..5 | ForEach-Object { Copy-Item "$work\My Game.zipit" "$work\archives\$_.zipit" }
    Invoke-Menu "$work\archives" '*.zipit' 'zipit.folder'
    Test-That '5 selected archives are extracted' (Wait-Window '*from 5 archives')
    $windows = @(Get-Windows).Count
    $files = @(Get-ChildItem "$work\archives\*\a.txt").Count
    Test-That 'in one window' ($windows -eq 1 -and $files -eq 5) "$windows windows, $files files"
    Close-Windows

    New-Item -ItemType Directory "$work\many" | Out-Null
    1..20 | ForEach-Object { Set-Content "$work\many\$_.txt" $_ }
    Invoke-Menu "$work\many" '*.txt' 'zipit.pack'
    Test-That '20 selected files are one job' (Wait-Window '20 items')
    Start-Sleep 2
    $windows = @(Get-Windows).Count
    Test-That 'in one window' ($windows -eq 1) "$windows windows"
    Close-Windows

    # An update that is cancelled, because zipit is still open, must change nothing.
    Start-Process $link
    [void](Wait-Window 'Drop files or a folder*')
    $installed = @(Get-State)
    $wizard = Start-Process $Setup -PassThru
    $question = Wait-For 'the question about the open window' {
        $wizard.Refresh()
        if ($wizard.MainWindowHandle -ne 0) {
            $found = Find-Part $wizard '*is running*'
            if ($found) { $found } else { Step-Wizard $wizard; Start-Sleep -Milliseconds 400 }
        }
    }
    Test-That 'an update asks before it closes zipit' $question
    if ($question) {
        $box = [Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($question)
        [void][Zipit.Native]::PostMessage([IntPtr]$box.Current.NativeWindowHandle, 0x111, 2, 0)
        [void](Wait-For 'the end of it' { -not (Find-Part $wizard '*OK to kill*') })
        Start-Sleep 1
    }
    $changes = @(Compare-Object $installed @(Get-State) | ForEach-Object InputObject)
    Test-That 'and changes nothing if it is cancelled' ($changes.Count -eq 0) ($changes -join "`n        ")
    if (-not $wizard.HasExited) { Stop-Process $wizard }
    Close-Windows

    New-Item -ItemType Directory $settings -Force | Out-Null
    Set-Content "$settings\settings.json" '{"theme":"pine"}' -Encoding ascii
    Start-Process $Setup '/S' -Wait
    Test-That 'installing again keeps the theme' ((Get-Content "$settings\settings.json" -Raw) -match 'pine')

    Uninstall-App '/S'
    $left = @(Compare-Object $before @(Get-State) | ForEach-Object InputObject)
    Test-That 'uninstalling leaves only the theme' ("$left" -eq "file $settings") ($left -join "`n        ")
    Start-Process $Setup '/S' -Wait
    Uninstall-App '/S /DELETEAPPDATA'
    Test-That 'the archive is still there' (Test-Path "$work\My Game.zipit")
    $left = @(Compare-Object $before @(Get-State))
    Test-That 'or nothing, if the box is ticked' ($left.Count -eq 0)
    $left | ForEach-Object { Write-Line "        $($_.SideIndicator) $($_.InputObject)" }

    # Another app that opened .zipit files before gets them back, also after an update.
    if (-not (Test-Path 'HKCU:\Software\Classes\.zipit')) {
        New-Item 'HKCU:\Software\Classes\.zipit' -Value 'zipit.check' | Out-Null
        1..2 | ForEach-Object { Start-Process $Setup '/S' -Wait }
        Test-That 'zipit opens .zipit files' ((Get-Handler) -eq 'zipit.archive') (Get-Handler)
        Uninstall-App '/S /DELETEAPPDATA'
        Test-That 'and gives them back' ((Get-Handler) -eq 'zipit.check') (Get-Handler)
        Remove-Item 'HKCU:\Software\Classes\.zipit'
    }
    }

    # The same with the mouse.
    $wizard = Start-Process $Setup -PassThru
    [void](Wait-For 'the installer' { $wizard.Refresh(); $wizard.MainWindowHandle -ne 0 })
    [void](Wait-For 'the first page' { Find-Part $wizard 'Next*' })
    Step-Wizard $wizard
    [void](Wait-For 'the terms' { Find-Part $wizard 'I Agree*' })
    $terms = Get-Parts $wizard | Where-Object { $_.Current.ClassName -like 'RichEdit*' }
    $text = Get-Text $terms
    Test-That 'the terms are shown' ($text -match '^zipit is free and open source' -and $text -match 'MIT License') $text
    Test-That 'and must be accepted' (-not (Find-Part $wizard 'Next*') -and -not (Test-Path $app))
    Save-Picture $wizard 'terms'
    Step-Wizard $wizard
    [void](Wait-For 'the folder page' { Find-Part $wizard 'Destination Folder' })
    Step-Wizard $wizard
    [void](Wait-For 'the installation' { Find-Part $wizard 'Installation Complete*' } 60)
    Step-Wizard $wizard
    [void](Wait-For 'the last page' { Find-Part $wizard 'Finish' })
    Save-Picture $wizard 'finish'
    Test-That 'it can start zipit at the end' (Find-Part $wizard 'Run zipit')
    Test-That 'and make a desktop shortcut' (Find-Part $wizard '*desktop shortcut*')
    Step-Wizard $wizard
    $window = Wait-Window 'Drop files or a folder*'
    Test-That 'the installer closes' $wizard.HasExited
    Test-That 'zipit starts after installing' $window
    Close-Windows
    Uninstall-App '/S /DELETEAPPDATA'
    $left = @(Compare-Object $before @(Get-State))
    Test-That 'and nothing is left again' ($left.Count -eq 0) ($left.InputObject -join "`n        ")

    Test-That 'other archive types still keep their app' (-not (Compare-Object $handlers @(Get-Handlers)))
}
catch {
    $script:failed++
    if ($wizard -and -not $wizard.HasExited) { Save-Picture $wizard 'failed' }
    Write-Line "FAILED  $_ $($_.InvocationInfo.PositionMessage)"
}
finally {
    if ($wizard -and -not $wizard.HasExited) { Stop-Process $wizard }
    Close-Windows
    if (Test-Path "$app\uninstall.exe") { Uninstall-App '/S /DELETEAPPDATA' }
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Line "done, $($script:failed) failed"
