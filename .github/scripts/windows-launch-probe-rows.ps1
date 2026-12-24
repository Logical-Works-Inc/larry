# More rows of windows-launch-probe.ps1, which loads this file and says what a row means: path forms, the
# network, pipes, what is left behind, and the second run as a standard account.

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
    $seen = foreach ($grant in $null, $folder, "\\?\$folder") {
        $write = @($script:Box.Tree, $script:Box.Scratch) + @($grant | Where-Object { $_ })
        $run = Invoke-Box "echo x>`"$file`"" (New-Policy $write @(Get-Above $script:Box.Tree))
        if ($run.Refused) { "refused: $($run.Refused)"; continue }
        Assert-Confined $run
        (Test-Path -LiteralPath $file) ? 'written' : 'not written'
        Remove-Item -LiteralPath $file -ErrorAction SilentlyContinue
    }
    if ($seen[0] -ne 'not written' -or $seen[1] -ne 'written') { throw "the control does not hold; no grant: $($seen[0]); plain grant: $($seen[1])" }
    Set-Row 'verbatim' ($seen[2] -eq 'written' ? 'WORKS' : 'FAILS') "a file in the folder; no grant: $($seen[0]); plain grant: $($seen[1]); \\?\ grant: $($seen[2])"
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
    if ($seen[0] -ne 'open' -or $seen[1] -ne 'closed') { throw "the control does not hold; no denial: $($seen[0]); plain denial: $($seen[1])" }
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
            @{
                Control = $heard; Open = $open
                Text = "${door}: from outside the listener heard $($heard ? 'the client' : 'nothing') (client: $(Format-Evidence $control.Out 60)); " +
                    "from inside it heard $($open ? 'the client' : 'nothing') (client: $said)"
            }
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
        # An accepted send says nothing: only the listeners of the next rows see whether a packet arrives.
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

# What Windows records of the sandboxes made here: an AppContainer whose SID this script saw, or one
# with the name Windows gives them, sandbox.{guid}. An app of the system that appears meanwhile is not ours.
function Get-Leftovers {
    $map = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings'
    foreach ($key in @(Get-ChildItem -LiteralPath $map -ErrorAction SilentlyContinue)) {
        $moniker = "$($key.GetValue('Moniker'))"
        if ([LarryProbe.Child]::Containers.Contains($key.PSChildName) -or $moniker -like 'sandbox.{*') { "mapping $($key.PSChildName) $moniker" }
    }
    foreach ($place in $env:LOCALAPPDATA, (Join-Path $script:Box.Scratch 'AppData\Local')) {
        Get-ChildItem -LiteralPath (Join-Path $place 'Packages') -Directory -Filter 'sandbox.{*' -ErrorAction SilentlyContinue | ForEach-Object { "folder $($_.FullName)" }
    }
}

function Test-Leftovers {
    $used = [LarryProbe.Child]::Containers.Count
    if (-not $used) { throw 'no confined child was seen, so nothing could be left' }
    $new = @(Get-Leftovers | Where-Object { $_ -notin $script:Already })
    Set-Row 'leftovers' ($new ? 'FAILS' : 'WORKS') "AppContainer SIDs seen: $used; mappings and package folders of theirs: $($new.Count) $(@($new | Select-Object -First 4) -join ', ')"
}

# Builds the program with the compiler of the .NET Framework that Windows carries.
function Build-Program([string]$Folder) {
    $made = Join-Path $Folder 'probe.exe'
    $said = 'there is no csc.exe'
    foreach ($framework in 'FrameworkArm64', 'Framework64') {
        $compiler = Join-Path $env:SystemRoot "Microsoft.NET\$framework\v4.0.30319\csc.exe"
        if (-not (Test-Path -LiteralPath $compiler)) { continue }
        # This compiler has no ARM64 target, and Windows runs what it makes there as emulated AMD64.
        $said = & $compiler /nologo /optimize /platform:anycpu "/out:$made" $script:Sources 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) { continue }
        $about = & $made about 2>&1 | Out-String
        if ($LASTEXITCODE -eq 0) { Write-Host "program: ${framework}: $($about.Trim())"; return $made }
        $said = "the program does not start: $about"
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
    if (Find-Account $Name) { Write-Host "::error::the account $Name is still there"; $script:AccountLeft = $true }
}

# Runs this script again as the account, in the account's own profile and with its own environment.
function Invoke-Standard([string]$Name, [securestring]$Password, [string]$Answers) {
    $file = Join-Path $script:Share 'windows-launch-probe.ps1'
    $info = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path,
        "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`" -Standard -OutDir `"$Answers`" -Launches $Launches -Program `"$script:Program`" -Tie $script:Best -Other `"$script:StandardOther`" -System `"$(Join-Path $script:Share 'standard')`"")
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
    # The whole probe stays under ten minutes, its table and its clean-up included.
    $seconds = [Math]::Min(200, 560 - $script:Clock.Elapsed.TotalSeconds)
    if ($seconds -lt 60) { throw "no time is left for the second run after $([int]$script:Clock.Elapsed.TotalSeconds) s" }
    $process = [Diagnostics.Process]::Start($info)
    try {
        $out = $process.StandardOutput.ReadToEndAsync()
        $err = $process.StandardError.ReadToEndAsync()
        $deadline = [DateTime]::UtcNow.AddSeconds($seconds)
        while (-not $process.WaitForExit(250)) {
            $prompts = [Math]::Max($prompts, @(Get-Process -Name 'consent' -ErrorAction SilentlyContinue).Count)
            if ([DateTime]::UtcNow -gt $deadline) { $process.Kill($true); Write-Host "the standard run took over $([int]$seconds) s and was ended"; break }
        }
        [void]$process.WaitForExit(10000)
        [void][Threading.Tasks.Task]::WhenAll($out, $err).Wait(5000)
        $said = @(foreach ($stream in $out, $err) { $stream.IsCompletedSuccessfully ? $stream.Result : 'the pipe stayed open' })
        $exit = $process.HasExited ? $process.ExitCode : 'none'
        Write-Host "$($said[0])`nstandard run: exit $exit; its standard error:`n$($said[1])"
    } finally {
        $process.Dispose()
    }
    @{ Prompts = $prompts; Exit = $exit; Tail = Format-Evidence $said[1] 500 }
}

function Test-StandardAccount {
    $name = "larry$($Token.Substring(0, 8))"
    $answers = Join-Path $script:Share 'answers'
    $place = Join-Path $script:Share 'standard'
    New-Item -ItemType Directory -Path $answers, $place | Out-Null
    Copy-Item -LiteralPath (@($script:Self) + $script:MoreRows + $script:Sources) -Destination $script:Share
    $random = [Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(30))
    $secret = "aA1!$random"
    try {
        $sid = New-StandardAccount $name $secret
        & icacls.exe $script:Share /grant "*${sid}:(OI)(CI)RX" /Q | Out-Null
        foreach ($folder in $answers, $place, $script:StandardOther) { & icacls.exe $folder /grant "*${sid}:(OI)(CI)F" /Q | Out-Null }
        $answer = Invoke-Standard $name (ConvertTo-SecureString $secret -AsPlainText -Force) $answers
        $file = Join-Path $answers 'rows.json'
        if (-not (Test-Path -LiteralPath $file)) { throw "the standard run left no answers: exit $($answer.Exit); its standard error: $($answer.Tail)" }
        Copy-Item -LiteralPath $file -Destination (Join-Path $OutDir 'standard-rows.json')
        $found = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json -AsHashtable
        foreach ($id in @('account', 'tied') + $Repeated) { if ($found.Contains($id)) { Set-Row "std_$id" $found[$id].Status $found[$id].Evidence } }
        if (-not $found.Contains('account') -or $found.account.Status -ne 'WORKS') { throw 'the account is not shown to be a standard one' }
        if ($found['token'].Status -eq 'NOT RUN') { throw "nothing started: $($found['token'].Evidence)" }
        if (-not $found.Contains('held')) { throw "the run stopped early: exit $($answer.Exit); its standard error: $($answer.Tail)" }
        $good = $found['held'].Status -eq 'WORKS' -and $answer.Prompts -eq 0
        Set-Row 'std_prompt' ($good ? 'WORKS' : 'FAILS') "consent windows seen: $($answer.Prompts); the launch: $($found['held'].Status); $($found['held'].Evidence)"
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
