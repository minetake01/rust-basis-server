param([string]$Only = '', [int]$Seconds = 300, [int]$Lines = 60, [int]$Jobs = 4)
Set-Location $PSScriptRoot
$p = Start-Process dotnet -ArgumentList 'bin/Release/net10.0/Parity.dll','--rust=../target/release/basis-server-rs.exe',"--jobs=$Jobs","`"--only=$Only`"" -PassThru -WindowStyle Hidden -RedirectStandardOutput work\out.txt -RedirectStandardError work\err.txt
if (-not $p.WaitForExit($Seconds * 1000)) { $p.Kill($true); 'TIMEOUT' } else { "exit $($p.ExitCode)" }
Get-Content work\out.txt, work\err.txt | Select-Object -First $Lines | ForEach-Object { $_.Substring(0, [Math]::Min(300, $_.Length)) }
