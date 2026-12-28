# Installs the package for the Microsoft Store, uses it, and uninstalls it.
# Only for GitHub's machines: it trusts a certificate that it makes itself. Shows windows.
# With -Installer it also checks that the version from GitHub isn't disturbed.
param([Parameter(Mandatory)][string]$Package, [string]$Installer)

$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'This is only for the machines of GitHub' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
[ComImport, Guid("a08ce4d0-fa25-44ab-b57c-c7b1c323e0b9"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IExplorerCommand {
    void GetTitle(IntPtr items, [MarshalAs(UnmanagedType.LPWStr)] out string text);
    void GetIcon(IntPtr items, [MarshalAs(UnmanagedType.LPWStr)] out string text);
    void GetToolTip(IntPtr items, [MarshalAs(UnmanagedType.LPWStr)] out string text);
    void GetCanonicalName(out Guid name);
    void GetState(IntPtr items, bool slow, out int state);
    void Invoke(IntPtr items, IntPtr context);
    void GetFlags(out int flags);
    void EnumSubCommands(out IEnumExplorerCommand all);
}
[ComImport, Guid("a88826f8-186f-4987-aade-ea0cef8fbfe8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IEnumExplorerCommand {
    [PreserveSig] int Next(uint wanted, out IExplorerCommand one, out uint got);
}
[ComImport, Guid("973810ae-9599-4b88-9e4d-6ee98c9552da"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IEnumAssocHandlers { [PreserveSig] int Next(uint wanted, out IAssocHandler handler, out uint got); }
[ComImport, Guid("F04061AC-1659-4a3f-A954-775AA57FC083"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAssocHandler {
    [PreserveSig] int GetName([MarshalAs(UnmanagedType.LPWStr)] out string name);
    [PreserveSig] int GetUIName([MarshalAs(UnmanagedType.LPWStr)] out string name);
}
public static class Shell {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern int SHAssocEnumHandlers(string type, int filter, out IEnumAssocHandlers all);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern IntPtr ILCreateFromPath(string path);
    [DllImport("shell32.dll")] static extern int SHCreateShellItemArrayFromIDLists(uint count, IntPtr[] ids, out IntPtr array);
    // The programs that "Open with" offers.
    public static string[] OpenWith(string type) {
        var names = new List<string>(); IEnumAssocHandlers all; IAssocHandler one; uint got; string name;
        if (SHAssocEnumHandlers(type, 0, out all) == 0)
            while (all.Next(1, out one, out got) == 0 && got == 1) if (one.GetUIName(out name) == 0) names.Add(name);
        return names.ToArray();
    }
    // What Explorer does: shows the entries that fit, and presses one of them.
    public static string[] Menu(string id, string[] files, string press) {
        var ids = new List<IntPtr>();
        foreach (var file in files) ids.Add(ILCreateFromPath(file));
        IntPtr array; Marshal.ThrowExceptionForHR(SHCreateShellItemArrayFromIDLists((uint)ids.Count, ids.ToArray(), out array));
        var menu = (IExplorerCommand)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid(id), true));
        IEnumExplorerCommand all; IExplorerCommand one; uint got; int state; string text;
        var shown = new List<string>();
        menu.EnumSubCommands(out all);
        while (all.Next(1, out one, out got) == 0 && got == 1) {
            one.GetState(array, true, out state);
            if (state != 0) continue;
            one.GetTitle(array, out text); shown.Add(text);
            if (text == press) one.Invoke(array, IntPtr.Zero);
        }
        return shown.ToArray();
    }
}
'@
$script:failed = 0
function Test-That($what, $ok, $detail) {
    if ($ok) { Write-Host "ok      $what" } else { $script:failed++; Write-Host "FAILED  $what  $detail" }
}
function Wait-For($what, [scriptblock]$check, $seconds = 40) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        $found = & $check
        if ($found) { return $found }
        Start-Sleep -Milliseconds 200
    }
    Write-Host "        waited too long for: $what"
}
function Get-Windows { @(Get-Process zipit-app -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 }) }
function Find-Part($process, $name) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    foreach ($part in $window.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)) {
        if ($part.Current.Name -like $name) { return $part }
    }
}
function Wait-Window($name) {
    $found = Wait-For "a window with '$name'" { foreach ($w in Get-Windows) { if (Find-Part $w $name) { return $w } } }
    if (-not $found) {
        foreach ($w in Get-Windows) {
            $window = [Windows.Automation.AutomationElement]::FromHandle($w.MainWindowHandle)
            $all = $window.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition) | ForEach-Object { $_.Current.Name }
            Write-Host "        there is: $(($all | Where-Object { $_ } | Select-Object -Unique) -join ' / ')"
        }
    }
    $found
}
function Close-Windows {
    Get-Process zipit-app -ErrorAction SilentlyContinue | Stop-Process -Force
    [void](Wait-For 'zipit to end' { -not (Get-Process zipit-app -ErrorAction SilentlyContinue) })
}
function Invoke-Step($what, [scriptblock]$step) {
    # One thing that goes wrong must not hide the others.
    try { & $step } catch { Test-That $what $false "$_ $($_.InvocationInfo.PositionMessage)" }
}

$work = Join-Path $env:RUNNER_TEMP 'zipit check'
New-Item -ItemType Directory $work | Out-Null
$copy = "$work\zipit.msix"
Copy-Item $Package $copy
$cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=zipit-test' -KeyUsage DigitalSignature `
    -CertStoreLocation Cert:\CurrentUser\My -TextExtension '2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}'
Export-Certificate -Cert $cert -FilePath "$work\test.cer" | Out-Null
Import-Certificate -FilePath "$work\test.cer" -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null
$tool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" | Select-Object -Last 1
& $tool.FullName sign /q /fd SHA256 /sha1 $cert.Thumbprint $copy
if ($LASTEXITCODE -ne 0) { throw 'signing for the test failed' }

$app = "$env:LOCALAPPDATA\zipit"
if ($Installer) {
    Start-Process $Installer '/S' -Wait
    Test-That 'the version from GitHub is installed first' (Test-Path "$app\zipit-app.exe")
}
Add-AppxPackage $copy
$info = Get-AppxPackage SimPaulD.zipit
Test-That 'the package is installed' ($info.Status -eq 'Ok') "$($info.Status)"
$id = "$($info.PackageFamilyName)!zipit"
[xml]$manifest = Get-Content "$($info.InstallLocation)\AppxManifest.xml"
$menu = $manifest.GetElementsByTagName('com:Class')[0].Id
$types = @($manifest.GetElementsByTagName('uap:FileType') | ForEach-Object InnerText)
$zipit = "$env:LOCALAPPDATA\Microsoft\WindowsApps\zipit.exe"

Invoke-Step 'types' {
    $not = @($types | Where-Object { [Shell]::OpenWith($_) -notcontains 'zipit' })
    Test-That "'Open with' offers zipit for all $($types.Count) types" ($types.Count -eq 24 -and -not $not) "$not"
}
Invoke-Step 'command line' {
    New-Item -ItemType Directory "$work\My Game" | Out-Null
    Set-Content "$work\My Game\a.txt" ('hello ' * 1000)
    & $zipit pack "$work\My Game" | Out-Null
    Test-That 'the command line packs' ($LASTEXITCODE -eq 0 -and (Test-Path "$work\My Game.zipit")) $LASTEXITCODE
    & $zipit pack "$work\My Game" -o "$work\self.exe" --exe | Out-Null
    & $zipit test "$work\self.exe" | Out-Null
    Test-That 'also archives that extract themselves' ($LASTEXITCODE -eq 0) $LASTEXITCODE
    & $zipit extract "$work\My Game.zipit" -o "$work\out" | Out-Null
    $same = (Get-ChildItem "$work\out" -Recurse -Filter a.txt | Get-Content -Raw) -eq (Get-Content "$work\My Game\a.txt" -Raw)
    Test-That 'and extracts' $same
}
Invoke-Step 'window' {
    Start-Process explorer.exe "shell:AppsFolder\$id"
    $window = Wait-Window 'Drop files or a folder*'
    Test-That 'it starts from the Start menu' $window
    $question = 'Open .zip, .7z, .rar*'
    $button = Find-Part $window 'Choose in Windows'
    Test-That 'it asks about other archives' ((Find-Part $window $question) -and $button)
    $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
    [void](Wait-For 'the question to go' { -not (Find-Part $window $question) })
    $page = Wait-For "zipit's page in Windows' settings" {
        $root = [Windows.Automation.AutomationElement]::RootElement
        foreach ($one in $root.FindAll('Children', [Windows.Automation.Condition]::TrueCondition)) {
            if ($one.Current.ClassName -ne 'ApplicationFrameWindow') { continue }
            $all = $one.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition) | ForEach-Object { $_.Current.Name }
            # The first types on the app's own page. The others are further down.
            if ($all -contains 'zipit' -and $all -contains '.7z' -and $all -contains '.arj') { return $true }
        }
    }
    Test-That "Windows' settings open on zipit's own page" $page
    Get-Process SystemSettings -ErrorAction SilentlyContinue | Stop-Process -Force
    Close-Windows
    Start-Process explorer.exe "shell:AppsFolder\$id"
    $window = Wait-Window 'Drop files or a folder*'
    Test-That 'it remembers the answer' ($window -and -not (Find-Part $window $question))
    Close-Windows
}
Invoke-Step 'menu' {
    $archive = 'Extract here, Extract to folder, Test, Pack with zipit, Pack as .zip, Checksum'
    $shown = [Shell]::Menu($menu, @("$work\My Game.zipit"), 'Test') -join ', '
    Test-That 'the menu of an archive' ($shown -eq $archive) $shown
    Test-That 'an entry works' (Wait-Window 'Everything in this archive is fine')
    Close-Windows
    $shown = [Shell]::Menu($menu, @("$work\My Game"), '') -join ', '
    Test-That 'the menu of a folder' ($shown -eq 'Pack with zipit, Pack as .zip') $shown
    New-Item -ItemType Directory "$work\many" | Out-Null
    $files = 1..500 | ForEach-Object { $file = "$work\many\$_ $('x' * 100).txt"; Set-Content $file $_; $file }
    [void][Shell]::Menu($menu, $files, 'Pack with zipit')
    Test-That '500 selected files are one job' (Wait-Window '500 items')
    Test-That 'in one window' (@(Get-Windows).Count -eq 1) @(Get-Windows).Count
    Close-Windows
}
Invoke-Step 'files for other programs' {
    # What the app does with a file that is viewed: writes it into the temporary folder.
    $probe = "zipit-probe-$PID"
    Invoke-CommandInDesktopPackage -PackageFamilyName $info.PackageFamilyName -AppId zipit -Command cmd.exe `
        -Args "/c mkdir `"%TEMP%\$probe`" & echo x>`"%TEMP%\$probe\a.txt`" & echo %TEMP%>`"$work\temp.txt`""
    [void](Wait-For 'the command in the package' { Test-Path "$work\temp.txt" })
    Start-Sleep 1
    $temp = (Get-Content "$work\temp.txt").Trim()
    $private = Get-ChildItem "$env:LOCALAPPDATA\Packages\$($info.PackageFamilyName)" -Recurse -Filter a.txt -ErrorAction SilentlyContinue
    Test-That 'another program sees a viewed file' (Test-Path "$temp\$probe\a.txt") "in $temp, private: $($private.FullName)"
    Remove-Item "$temp\$probe" -Recurse -ErrorAction SilentlyContinue
}
Invoke-Step 'uninstalling' {
    Remove-AppxPackage $info.PackageFullName
    Test-That 'it is uninstalled' (-not (Get-AppxPackage SimPaulD.zipit) -and -not (Test-Path $zipit))
    Test-That 'and leaves no settings' (-not (Test-Path "$env:LOCALAPPDATA\Packages\$($info.PackageFamilyName)"))
}
if ($Installer) {
    Invoke-Step 'the version from GitHub' {
        & "$app\zipit.exe" test "$work\My Game.zipit" | Out-Null
        Test-That 'the version from GitHub still works' ($LASTEXITCODE -eq 0)
        $folder = (New-Object -ComObject Shell.Application).Namespace($work)
        $entries = @($folder.ParseName('My Game.zipit').Verbs() | ForEach-Object { $_.Name -replace '&' })
        $not = @('Extract here', 'Extract to folder', 'Test', 'Pack with zipit' | Where-Object { $entries -notcontains $_ })
        Test-That 'and has its menu' (-not $not) "missing: $not"
        $key = (Get-Item 'HKCU:\Software\Classes\zipit.archive\shell\open\command').GetValue('')
        Test-That 'and opens its files' ($key -like "*$app\zipit-app.exe*") $key
    }
}
Write-Host "done, $($script:failed) failed"
exit [int]($script:failed -gt 0)
