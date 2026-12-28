# Runs Microsoft's own check for apps in the Store (the Windows App Certification Kit).
param([Parameter(Mandatory)][string]$Package)

$ErrorActionPreference = 'Stop'
$tool = "${env:ProgramFiles(x86)}\Windows Kits\10\App Certification Kit\appcert.exe"
$report = Join-Path $env:TEMP 'zipit-store-rules.xml'
Remove-Item $report -ErrorAction SilentlyContinue
& $tool reset | Out-Null
& $tool test -appxpackagepath (Resolve-Path $Package).Path -reportoutputpath $report | Select-Object -Last 5
if (-not (Test-Path $report)) { throw 'There is no report' }
[xml]$result = Get-Content $report
foreach ($test in $result.SelectNodes('//TEST')) {
    $outcome = $test.SelectSingleNode('RESULT').InnerText.Trim()
    $optional = $(if ($test.OPTIONAL -eq 'TRUE') { ' (optional)' })
    Write-Host "$outcome  $($test.NAME)$optional"
    if ($outcome -ne 'PASS') { $test.SelectNodes('MESSAGES/MESSAGE') | ForEach-Object { Write-Host "        $($_.TEXT)" } }
}
$overall = $result.REPORT.OVERALL_RESULT
Write-Host "overall: $overall"
exit [int]($overall -ne 'PASS')
