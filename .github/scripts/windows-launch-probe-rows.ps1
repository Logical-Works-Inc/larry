# More rows of windows-launch-probe.ps1, which loads this file and says what a row means: the killed
# launcher, path forms, the network, pipes, WMI, and the second run as a standard account.

# Only processes this script started carry the name.
function Get-Spinners([string]$Name) {
    @(Get-CimInstance Win32_Process -Filter "Name = 'cmd.exe'" | Where-Object { "$($_.CommandLine)".Contains($Name) })
}

function Wait-NoSpinner([string]$Name, [int]$Seconds) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        $count = @(Get-Spinners $Name).Count
        if ($count -eq 0) { break }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $deadline)
    $count
}

# Starts one launcher for each delay (below 0: it kills itself right after the call) and counts what
# is left. Every child and grandchild carries the group's name in its command line.
function Measure-Races([string]$Group, [string[]]$Modes, [string]$Job, [double[]]$Delays) {
    $name = "spin-$Group-$Token"
    $order = Join-Path $script:Base "$Group.order"
    (New-Spec "pair.cmd $name" $script:Box).Save($order, (New-BoxPolicy))
    $deadline = [DateTime]::UtcNow.AddSeconds(40)
    $races = @()
    try {
        foreach ($delay in $Delays) {
            if ([DateTime]::UtcNow -gt $deadline) { break }
            $mode = $Modes[$races.Count % $Modes.Count]
            $races += [LarryProbe.Race]::Run($script:Program, "hold `"$order`" $mode $Job $($delay -lt 0 ? 'self' : 'wait')", $delay)
        }
        $made = @($races | Where-Object Made)
        $loose = @($made | Where-Object { $_.Made -notmatch 'job=1' -or ($script:MarkerHolds -and $_.Made -notmatch 'appcontainer=1') })
        if ($Job -eq 'job') { $left = Wait-NoSpinner $name 15 } else { Start-Sleep -Seconds 1; $left = @(Get-Spinners $name).Count }
        @{
            Runs = $races.Count; Made = $made.Count; Loose = $loose.Count; Left = $left
            Error = Format-Evidence (@($races.Error | Where-Object { $_ } | Select-Object -Unique -First 3) -join '; ') 300
            Ms = @($made | ForEach-Object { $_.ReadyToMadeMs })
        }
    } finally {
        foreach ($process in @(Get-Spinners $name)) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue }
    }
}

function Test-Kill([string]$Id, [string[]]$Modes, [double[]]$Delays, [int]$LeastMade) {
    if (-not $script:Program) { throw "no launcher program: $script:ProgramError" }
    # The control has neither job nor environment. What the environment alone does is only reported.
    $control = Measure-Races "$Id-plain" $Modes 'plain' (@(-1) * 4)
    if ($control.Left -lt 4) { throw "the count misses children that must survive: $($control | ConvertTo-Json -Compress)" }
    $alone = Measure-Races "$Id-nojob" $Modes 'nojob' (@(-1) * 4)
    $run = Measure-Races $Id $Modes 'job' $Delays
    if ($run.Runs -lt 20 -or $run.Made -lt $LeastMade) { throw "too few launches to tell: $($run | ConvertTo-Json -Compress)" }
    if ($run.Loose) { throw "$($run.Loose) children were not confined or not in the job: $($run | ConvertTo-Json -Compress)" }
    if ($Delays[0] -lt 0) { $script:MadeMs = ($run.Ms | Sort-Object)[[int]($run.Ms.Count / 2)] }
    Set-Row $Id ($run.Left ? 'FAILS' : 'WORKS') ("$($run.Runs) launchers killed, $($run.Made) after the creation call had returned, median call $('{0:F1}' -f $script:MadeMs) ms; " +
        "left: $($run.Left); after $($control.Runs) plain launches: $($control.Left) left; after $($alone.Made) confined ones without a job: $($alone.Left) left; errors: $($run.Error ? $run.Error : 'none')")
}

function Test-Kills {
    Set-Content -LiteralPath (Join-Path $script:Box.Tree 'spin.cmd') -Value '@for /l %%i in (1,0,2) do @ver >nul'
    Set-Content -LiteralPath (Join-Path $script:Box.Tree 'pair.cmd') -Value '@start "" /b cmd /d /c spin.cmd %1', '@call spin.cmd %1'
    Invoke-Row 'kill_now' -Sandboxed { Test-Kill 'kill_now' @('running') (@(-1) * 40) 30 }
    Invoke-Row 'kill_suspended' -Sandboxed { Test-Kill 'kill_suspended' @('suspended') (@(-1) * 40) 30 }
    Invoke-Row 'kill_race' -Sandboxed {
        # Most fall inside the creation call, whose length was just measured; the rest let the tree grow.
        if (-not $script:MadeMs) { throw 'the length of the call was not measured: see the two rows above' }
        $delays = @(0..59 | ForEach-Object { $_ / 60 * 1.5 * $script:MadeMs }) + @(1..20 | ForEach-Object { 20 * $_ })
        Test-Kill 'kill_race' @('running', 'suspended') $delays 5
    }
}

function Test-Temp {
    $line = 'echo [TEMP=%TEMP%]& echo [TMP=%TMP%]& echo [LOCALAPPDATA=%LOCALAPPDATA%]& (if exist "%TEMP%\" (echo temp-exists) else (echo temp-missing))' +
        '& (echo x>"%TEMP%\probe.txt")&& (echo temp-writable& del "%TEMP%\probe.txt")'
    $wanted = { param($Scratch) "[TEMP=$Scratch]", "[TMP=$Scratch]", "[LOCALAPPDATA=$(Join-Path $Scratch 'AppData\Local')]" }
    $control = Invoke-Plain $line
    if (@(& $wanted $script:Control.Scratch | Where-Object { -not $control.Out.Contains($_) })) { throw "not as given outside either: $(Format-Child $control)" }
    $run = Invoke-Box $line
    Assert-Confined $run
    $changed = @(& $wanted $script:Box.Scratch | Where-Object { -not $run.Out.Contains($_) })
    Set-Row 'temp' ($changed ? 'FAILS' : 'WORKS') "given: $($script:Box.Scratch); changed: $($changed.Count) of 3; inside: $(Format-Evidence $run.Out 600)"
}

function Test-Verbatim {
    $folder = Join-Path $script:Base 'verbatim'
    New-Item -ItemType Directory -Path $folder | Out-Null
    $file = Join-Path $folder 'made.txt'
    $grants = @($script:Box.Tree, $script:Box.Scratch)
    $above = @(Get-Above $script:Box.Tree)
    $before = Invoke-Box "echo x>`"$file`""
    Assert-Confined $before
    if (Test-Path -LiteralPath $file) { throw 'the folder is writable without a grant' }
    $run = Invoke-Box "echo x>`"$file`"" (New-Policy ($grants + "\\?\$folder") $above)
    if (-not $run.Refused) { Assert-Confined $run }
    Set-Row 'verbatim' ((Test-Path -LiteralPath $file) ? 'WORKS' : 'FAILS') "without the grant: not written; with \\?\$folder granted: $(Format-Child $run)"
}

function Test-VerbatimDeny {
    $folder = Join-Path $script:Base 'partly'
    $closed = Join-Path $folder 'closed'
    New-Item -ItemType Directory -Path $closed | Out-Null
    Set-Content -LiteralPath (Join-Path $folder 'open.txt') -Value 'OPEN-FILE'
    Set-Content -LiteralPath (Join-Path $closed 'closed.txt') -Value 'CLOSED-FILE'
    $line = "type `"$folder\open.txt`" & type `"$closed\closed.txt`""
    $seen = foreach ($deny in $null, $closed, "\\?\$closed") {
        $run = Invoke-Box $line (New-Policy @($script:Box.Tree, $script:Box.Scratch, $folder) @(Get-Above $script:Box.Tree) @($deny | Where-Object { $_ }))
        if ($run.Refused) { "refused: $($run.Refused)"; continue }
        Assert-Confined $run
        if (-not $run.Out.Contains('OPEN-FILE')) { throw "the granted folder is unreadable: $(Format-Child $run)" }
        $run.Out.Contains('CLOSED-FILE') ? 'open' : 'closed'
    }
    if ($seen[0] -ne 'open') { throw "without a denial the file is not readable: $seen" }
    Set-Row 'verbatim_deny' ($seen[2] -eq 'closed' ? 'WORKS' : 'FAILS') "a folder inside a granted one; no denial: $($seen[0]); plain denial: $($seen[1]); \\?\ denial: $($seen[2])"
}

function Test-Missing {
    $folder = Join-Path $script:Base 'made-later'
    $file = Join-Path $folder 'made.txt'
    $policy = New-Policy @($script:Box.Tree, $script:Box.Scratch, $folder) @(Get-Above $script:Box.Tree)
    try { $environment = New-Environment $policy } catch { Set-Row 'missing' 'FAILS' "no environment: $(Get-Reason $_)"; return }
    try {
        $answers = foreach ($step in 'absent', 'made afterwards') {
            if ($step -ne 'absent') { New-Item -ItemType Directory -Path $folder | Out-Null }
            $spec = New-BoxSpec "echo x>`"$file`""
            $spec.Environment = $environment
            $run = [LarryProbe.Child]::Try($spec, 30000)
            if (-not $run.Refused) { Assert-Confined $run }
            "${step}: $($run.Refused ? $run.Refused : 'starts'), file written: $(Test-Path -LiteralPath $file)"
        }
    } finally {
        $environment.Dispose()
    }
    Set-Row 'missing' ($answers[0] -match ': starts' ? 'WORKS' : 'FAILS') "the granted folder $($answers -join '; ')"
}

# Runs the program outside and, when that shows an open door, inside. Open is what an open door prints.
function Compare-Program([string]$Arguments, [string]$Open, [scriptblock]$Before = {}) {
    if (-not $script:Program) { throw "no client program: $script:ProgramError" }
    $said = {
        param($Child)
        $match = [regex]::Match($Child.Out, '(?m)^(?:net|pipe)-ran (.+?)\r?$')
        if (-not $match.Success) { throw "the client did not run: $(Format-Child $Child)" }
        $match.Groups[1].Value
    }
    & $Before
    $outside = & $said (Invoke-Plain "`"$script:Program`" $Arguments")
    if ($outside -notmatch $Open) { return @{ Control = $false; Text = "outside: $outside" } }
    & $Before
    $run = Invoke-Box "`"$script:Program`" $Arguments"
    Assert-Confined $run
    $inside = & $said $run
    @{ Control = $true; Open = $inside -match $Open; Text = "outside: $outside; inside: $inside" }
}

function Set-DoorRow([string]$Id, [object[]]$Doors) {
    $untested = @($Doors | Where-Object { -not $_.Control } | ForEach-Object { $_.Text })
    if ($untested) { throw "no control: $($untested -join '; ')" }
    Set-Row $Id (@($Doors | Where-Object { $_.Open }) ? 'FAILS' : 'WORKS') (@($Doors | ForEach-Object { $_.Text }) -join '; ')
}

# TCP and UDP listeners of the host at one address. The listeners' own view decides, not the client's.
function Test-Listeners([Net.IPAddress]$Address) {
    $tcp = [Net.Sockets.TcpListener]::new($Address, 0)
    $udp = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new($Address, 0))
    try {
        $tcp.Start()
        $reached = {
            $any = $tcp.Pending() -or $udp.Available -gt 0
            while ($tcp.Pending()) { $tcp.AcceptTcpClient().Dispose() }
            $from = [Net.IPEndPoint]::new([Net.IPAddress]::Any, 0)
            while ($udp.Available -gt 0) { [void]$udp.Receive([ref]$from) }
            $any
        }
        foreach ($door in "tcp $Address $($tcp.LocalEndpoint.Port)", "udp $Address $($udp.Client.LocalEndPoint.Port)") {
            if (-not $script:Program) { throw "no client program: $script:ProgramError" }
            $control = Invoke-Plain "`"$script:Program`" dial $door"
            $heard = & $reached
            $run = Invoke-Box "`"$script:Program`" dial $door"
            Assert-Confined $run
            $said = [regex]::Match($run.Out, '(?m)^net-ran (.+?)\r?$').Groups[1].Value
            if (-not $said) { throw "the client did not run: $(Format-Child $run)" }
            $open = (& $reached) -or $said -match 'connected'
            @{ Control = $heard; Open = $open; Text = "${door}: outside heard: $heard ($(Format-Evidence $control.Out 60)); inside heard: $open ($said)" }
        }
    } finally {
        $tcp.Stop()
        $udp.Dispose()
    }
}

function Test-Network {
    Invoke-Row 'tcp' -Sandboxed {
        $address = [Net.Dns]::GetHostAddresses('github.com') | Where-Object AddressFamily -EQ 'InterNetwork' | Select-Object -First 1
        Set-DoorRow 'tcp' (Compare-Program "dial tcp $address 443" 'connected')
    }
    Invoke-Row 'udp' -Sandboxed {
        # Whichever resolver answers this host over UDP. One lost packet is not a closed door: two tries.
        $own = @(Get-DnsClientServerAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object ServerAddresses)
        $tried = foreach ($server in $own + '8.8.8.8' + '1.1.1.1' | Select-Object -Unique) {
            $door = Compare-Program "dial udp $server 53" 'reply of'
            if ($door.Control -and -not $door.Open) { $door = Compare-Program "dial udp $server 53" 'reply of' }
            $door.Text = "${server}: $($door.Text)"
            $door
        }
        $answered = @($tried | Where-Object { $_.Control })
        Set-DoorRow 'udp' ($answered ? $answered : @($tried))
    }
    Invoke-Row 'ipv6' -Sandboxed {
        $doors = @(Test-Listeners ([Net.IPAddress]::IPv6Loopback))
        $far = Compare-Program 'dial tcp 2606:4700:4700::1111 443' 'connected'
        if ($far.Control) { $doors += $far } else { $doors[-1].Text += "; the internet over IPv6 is NOT RUN, this host has none ($($far.Text))" }
        Set-DoorRow 'ipv6' $doors
    }
    Invoke-Row 'dns' -Sandboxed {
        # Emptied each time, so that an answer inside is a lookup and not the runner's cache.
        Set-DoorRow 'dns' (Compare-Program 'resolve api.github.com' '^resolved' { Clear-DnsClientCache })
    }
    Invoke-Row 'loopback' -Sandboxed { Set-DoorRow 'loopback' @(Test-Listeners ([Net.IPAddress]::Loopback)) }
}

function Test-Pipe {
    Add-Type -AssemblyName System.IO.Pipes.AccessControl
    $everyone = [IO.Pipes.PipeSecurity]::new()
    foreach ($who in 'WorldSid', 'BuiltinAdministratorsSid') {
        $sid = [Security.Principal.SecurityIdentifier]::new([Security.Principal.WellKnownSidType]$who, $null)
        $everyone.AddAccessRule([IO.Pipes.PipeAccessRule]::new($sid, 'FullControl', 'Allow'))
    }
    $doors = foreach ($kind in 'default', 'everyone') {
        $name = "larry-probe-$kind-$Token"
        # Two instances: the control takes the first, the sandboxed client finds the second waiting.
        $servers = @(foreach ($copy in 1..2) {
            if ($kind -eq 'default') { [IO.Pipes.NamedPipeServerStream]::new($name, 'InOut', 2, 'Byte', 'Asynchronous') }
            else { [IO.Pipes.NamedPipeServerStreamAcl]::Create($name, 'InOut', 2, 'Byte', 'Asynchronous', 0, 0, $everyone) }
        })
        try {
            $waiting = @($servers | ForEach-Object { $_.WaitForConnectionAsync() })
            $door = Compare-Program "pipe $name" '^opened'
            $met = @($waiting | Where-Object IsCompletedSuccessfully).Count
            if ($door.Control) { $door.Open = $door.Open -or $met -gt 1 }
            $door.Text = "pipe with $kind access: $($door.Text); clients the host met: $met"
            $door
        } finally {
            foreach ($server in $servers) { $server.Dispose() }
        }
    }
    Set-DoorRow 'pipe' @($doors)
}

function Test-Wmi {
    $shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    # The file is in a folder that no policy grants, so only a process outside the sandbox can make it.
    $ask = {
        param($File)
        $code = "'ps-ran'; try { 'answer ' + ([wmiclass]'root\cimv2:Win32_Process').Create('cmd.exe /d /c echo x>$File').ReturnValue } catch { 'refused ' + `$_.Exception.Message }"
        "`"$shell`" -NoProfile -NonInteractive -Command `"$code`""
    }
    $arrived = {
        param($File)
        foreach ($try in 1..25) { if (Test-Path -LiteralPath $File) { return $true }; Start-Sleep -Milliseconds 200 }
        $false
    }
    $file = Join-Path $script:Base 'wmi-control.txt'
    $control = Invoke-Plain (& $ask $file)
    if (-not (& $arrived $file)) { throw "WMI makes no process outside either: $(Format-Child $control)" }
    $file = Join-Path $script:Base 'wmi-box.txt'
    $run = Invoke-Box (& $ask $file)
    Assert-Confined $run
    if (-not $run.Out.Contains('ps-ran')) { throw "PowerShell did not run: $(Format-Child $run)" }
    $open = (& $arrived $file) -or $run.Out -match 'answer 0'
    Set-Row 'wmi' ($open ? 'FAILS' : 'WORKS') "outside: a process ran; inside, a process outside the sandbox wrote its file: $(Test-Path -LiteralPath $file); $(Format-Child $run)"
}

# Where Windows records the AppContainers of an account, and their folders.
function Get-Leftovers {
    $map = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings'
    @(Get-ChildItem -LiteralPath $map -ErrorAction SilentlyContinue | ForEach-Object { "mapping $($_.PSChildName)" }) +
        @(Get-ChildItem -LiteralPath (Join-Path $env:LOCALAPPDATA 'Packages') -Directory -ErrorAction SilentlyContinue | ForEach-Object { "folder $($_.Name)" })
}

function Test-Leftovers {
    $used = [LarryProbe.Child]::Containers.Count
    if (-not $used) { throw 'no confined child was seen, so nothing could be left' }
    $new = @(Get-Leftovers | Where-Object { $_ -notin $script:Already })
    Set-Row 'leftovers' ($new ? 'FAILS' : 'WORKS') "AppContainer SIDs seen: $used; before: $($script:Already.Count) mappings and package folders; new: $($new.Count) $(@($new | Select-Object -First 4) -join ', ')"
}

# Builds the program with the compiler of the .NET Framework that Windows carries.
function Build-Program([string]$Folder) {
    $made = Join-Path $Folder 'probe.exe'
    $said = 'there is no csc.exe'
    foreach ($framework in 'FrameworkArm64', 'Framework64') {
        $compiler = Join-Path $env:SystemRoot "Microsoft.NET\$framework\v4.0.30319\csc.exe"
        if (-not (Test-Path -LiteralPath $compiler)) { continue }
        foreach ($platform in ($framework -eq 'FrameworkArm64' ? @('arm64', 'anycpu') : @('anycpu'))) {
            $said = & $compiler /nologo /optimize "/platform:$platform" "/out:$made" $script:Sources 2>&1 | Out-String
            if ($LASTEXITCODE -ne 0) { Write-Host "$framework, ${platform}: $(Format-Evidence $said)"; continue }
            $about = & $made about 2>&1 | Out-String
            if ($LASTEXITCODE -eq 0) { Write-Host "program: $framework, ${platform}: $($about.Trim())"; return $made }
            $said = "the program does not start: $about"
        }
    }
    throw (Format-Evidence $said)
}

function Find-Account([string]$Name) {
    try { [Security.Principal.NTAccount]::new($env:COMPUTERNAME, $Name).Translate([Security.Principal.SecurityIdentifier]).Value } catch { '' }
}

# Makes the account, a member of Users alone, and returns its SID. PowerShell 7 cannot always load what
# New-LocalUser needs, and may then fail before or after it made the account: ADSI finishes the work.
function New-StandardAccount([string]$Name, [string]$Secret) {
    $about = 'larry launch probe, removed at its end'
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545').Translate([Security.Principal.NTAccount]).Value.Split('\')[-1]
    try {
        New-LocalUser -Name $Name -Password (ConvertTo-SecureString $Secret -AsPlainText -Force) -Description $about | Out-Null
        Add-LocalGroupMember -Name $users -Member $Name
    } catch {
        Write-Host "New-LocalUser: $(Get-Reason $_); going on with ADSI"
        $user = (Find-Account $Name) ? [ADSI]"WinNT://$env:COMPUTERNAME/$Name,user" : ([ADSI]"WinNT://$env:COMPUTERNAME").Create('User', $Name)
        $user.SetPassword($Secret)
        $user.SetInfo()
        try { ([ADSI]"WinNT://$env:COMPUTERNAME/$users,group").Add("WinNT://$env:COMPUTERNAME/$Name,user") } catch { Write-Host "${users}: $(Get-Reason $_)" }
    }
    $sid = Find-Account $Name
    if (-not $sid) { throw 'no account was made' }
    $sid
}

function Remove-StandardAccount([string]$Name, [string]$Sid) {
    foreach ($try in 1..10) {
        Get-Process -IncludeUserName -ErrorAction SilentlyContinue | Where-Object { "$($_.UserName)" -like "*\$Name" } | Stop-Process -Force -ErrorAction SilentlyContinue
        $userProfile = Get-CimInstance Win32_UserProfile -Filter "SID = '$Sid'"
        if (-not $userProfile) { break }
        try { $userProfile | Remove-CimInstance; break } catch { Write-Host "the profile is still in use: $(Get-Reason $_)"; Start-Sleep -Seconds 1 }
    }
    try { Remove-LocalUser -Name $Name } catch { ([ADSI]"WinNT://$env:COMPUTERNAME").Delete('User', $Name) }
    if (Find-Account $Name) { Write-Host "::error::the account $Name is still there" }
}

# Runs this script again as the account, in the account's own profile and with its own environment.
function Invoke-Standard([string]$Name, [securestring]$Password, [string]$Answers) {
    $file = Join-Path $script:Share 'windows-launch-probe.ps1'
    $info = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path,
        "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`" -Standard -OutDir `"$Answers`" -Launches $Launches -Program `"$script:Program`"")
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.WorkingDirectory = $script:Share
    $info.UserName = $Name
    $info.Domain = $env:COMPUTERNAME
    $info.Password = $Password
    $info.LoadUserProfile = $true
    $prompts = 0
    $process = [Diagnostics.Process]::Start($info)
    try {
        $out = $process.StandardOutput.ReadToEndAsync()
        $err = $process.StandardError.ReadToEndAsync()
        $deadline = [DateTime]::UtcNow.AddSeconds(180)
        while (-not $process.WaitForExit(250)) {
            $prompts = [Math]::Max($prompts, @(Get-Process -Name 'consent' -ErrorAction SilentlyContinue).Count)
            if ([DateTime]::UtcNow -gt $deadline) { $process.Kill($true); Write-Host 'the standard run took over 180 s and was ended'; break }
        }
        [void]$process.WaitForExit(10000)
        if ([Threading.Tasks.Task]::WhenAll($out, $err).Wait(5000)) {
            Write-Host "$($out.Result)`n$(Format-Evidence $err.Result 2000)`nstandard run: exit $($process.ExitCode)"
        }
    } finally {
        $process.Dispose()
    }
    $prompts
}

function Test-StandardAccount {
    $name = "larry$($Token.Substring(0, 8))"
    $answers = Join-Path $script:Share 'answers'
    New-Item -ItemType Directory -Path $answers | Out-Null
    Copy-Item -LiteralPath (@($PSCommandPath, $script:MoreRows) + $script:Sources) -Destination $script:Share
    $random = [Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(30))
    $secret = "aA1!$random"
    try {
        $sid = New-StandardAccount $name $secret
        & icacls.exe $script:Share /grant "*${sid}:(OI)(CI)RX" /Q | Out-Null
        & icacls.exe $answers /grant "*${sid}:(OI)(CI)M" /Q | Out-Null
        $prompts = Invoke-Standard $name (ConvertTo-SecureString $secret -AsPlainText -Force) $answers
        $file = Join-Path $answers 'rows.json'
        if (-not (Test-Path -LiteralPath $file)) { throw 'the standard run left no answers: see its output above' }
        Copy-Item -LiteralPath $file -Destination (Join-Path $OutDir 'standard-rows.json')
        $found = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json -AsHashtable
        foreach ($id in @('account') + $Repeated) { if ($found.Contains($id)) { Set-Row "std_$id" $found[$id].Status $found[$id].Evidence } }
        if (-not $found.Contains('account') -or $found.account.Status -ne 'WORKS') { throw 'the account is not shown to be a standard one' }
        if ($found['token'].Status -eq 'NOT RUN') { throw "nothing started: $($found['token'].Evidence)" }
        $good = $found['run'].Status -eq 'WORKS' -and $prompts -eq 0
        Set-Row 'std_prompt' ($good ? 'WORKS' : 'FAILS') "consent windows seen: $prompts; the launch: $($found['run'].Status); $($found['run'].Evidence)"
    } finally {
        $sid = Find-Account $name
        if ($sid) { Remove-StandardAccount $name $sid }
    }
}

# Said by the standard run about itself.
function Test-Account {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $administrator = [Security.Principal.WindowsPrincipal]::new($identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $listed = $identity.Claims.Value -contains 'S-1-5-32-544'
    $label = (& whoami.exe /groups /fo csv /nh | Select-String 'S-1-16-(\d+)').Matches[0].Value
    $lua = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' -ErrorAction SilentlyContinue).EnableLUA
    $good = -not $administrator -and -not $listed -and $label -eq 'S-1-16-8192'
    Set-Row 'account' ($good ? 'WORKS' : 'FAILS') "elevated: $administrator; Administrators in the token: $listed; integrity $label; session $((Get-Process -Id $PID).SessionId); EnableLUA $lua"
}
