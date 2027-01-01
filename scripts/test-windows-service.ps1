# Sets up the health service like docs/health.md, with a stand-in for the hub, and
# checks that it reports, stops and starts again. For CI: it needs an administrator
# and a machine that has no such service.
param([Parameter(Mandatory)][string]$Program)
$ErrorActionPreference = 'Stop'
$name = 'entrepot-health'
$exe = 'C:\Program Files\entrepot\entrepot.exe'
$dir = 'C:\ProgramData\entrepot'
if ((Get-Service $name -ErrorAction SilentlyContinue) -or (Test-Path $dir)) { throw 'this machine has the service already' }
function Check($what, $ok) { if (-not $ok) { throw "failed: $what" }; Write-Output "ok: $what" }
function Native { if ($LASTEXITCODE -ne 0) { throw "exit code $LASTEXITCODE" } }
function Get-Id { (Get-CimInstance Win32_Service -Filter "Name='$name'").ProcessId }
function Wait-For([scriptblock]$what) {
    foreach ($i in 1..60) { if (& $what) { return $true }; Start-Sleep -Milliseconds 250 }
    return $false
}
function Receive($listener) {
    $next = $listener.GetContextAsync()
    if (-not $next.Wait(45000)) { throw 'no report came' }
    $request = $next.Result.Request
    (New-Object IO.StreamReader($request.InputStream, [Text.Encoding]::UTF8)).ReadToEnd() | ConvertFrom-Json
    $next.Result.Response.StatusCode = 200
    $next.Result.Response.Close()
}

New-Item -ItemType Directory (Split-Path $exe) | Out-Null
Copy-Item $Program $exe
New-Service $name "`"$exe`" health run" | Out-Null
sc.exe config $name obj= "NT SERVICE\$name"; Native
sc.exe privs $name SeChangeNotifyPrivilege; Native
sc.exe failure $name reset= 86400 actions= restart/1000/restart/1000; Native
sc.exe failureflag $name 1; Native
New-EventLog -LogName Application -Source $name
New-Item -ItemType Directory $dir | Out-Null
icacls $dir /inheritance:r /grant '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' "NT SERVICE\${name}:(OI)(CI)RX"; Native
Start-Process $exe 'health new-key' -NoNewWindow -Wait -RedirectStandardOutput "$dir\health-key" -RedirectStandardError "$dir\health-key.pub"
$config = "send_to = 'http://localhost:18999'`nmachine = 'oak'`nkey = '$dir\health-key'`n[memory]`n[disk.'C:\']`n[service.log]`nunit = 'EventLog'`n[failed_services]`n[updates]`n"
[IO.File]::WriteAllText("$dir\health.toml", $config)

$listener = New-Object Net.HttpListener
$listener.Prefixes.Add('http://localhost:18999/')
$listener.Start()
try {
    # Windows Update requires membership in the local Users group.
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member "NT SERVICE\$name"
    Start-Service $name
    $report = Receive $listener
    Check 'it reports as Windows' ($report.figures.system -eq 'windows')
    Check 'all checks are there' (($report.checks.name -join ', ') -ceq 'memory, disk C:\, service log, failed services, OS updates')
    ($report.checks | Where-Object name -eq 'OS updates').text
    Check 'its account can check everything' (-not ($report.checks | Where-Object { $_.text -like "*can't be checked*" -or $_.text -like "*doesn't say*" }))
    $first = Get-Id
    Stop-Process -Id $first -Force
    Check 'it starts again after it was killed' (Wait-For { $id = Get-Id; $id -and $id -ne $first })
    Receive $listener | Out-Null
    $second = Get-Process -Id (Get-Id)
    Stop-Service $name
    Check 'its program ends when it is stopped' ($second.WaitForExit(5000))
    Check 'it stopped without an error' ((Get-CimInstance Win32_Service -Filter "Name='$name'").ExitCode -eq 0)

    sc.exe failureflag $name 0; Native
    [IO.File]::WriteAllText("$dir\health.toml", 'nonsense = 1')
    Start-Service $name -ErrorAction SilentlyContinue
    Check 'it ends with a broken configuration' (Wait-For { (Get-Service $name).Status -eq 'Stopped' })
    $events = (Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = $name }).Message -join "`n"
    Check 'the event log says that reports are accepted' ($events.Contains('reports are accepted'))
    Check 'the event log says what is broken' ($events.Contains('unknown field `nonsense`'))
} finally { $listener.Stop() }
