# The central rows of windows-launch-probe.ps1, which loads this file: what ties a confined process to
# the life of the launcher that made it, and whether a confined command can get out of that.
#
# Every launcher here is a separate program that dies. A child it left behind is counted apart when it
# still stands suspended where it was created: it ran no instruction and never will.

# Each tie, in the words of its row. windows-launch-probe-start.cs (Hold) says what the program does.
$Ties = [ordered]@{
    flag   = 'TERMINATE_ON_CLOSE on the environment'
    assign = 'A job assigned to the suspended child'
    both   = 'The flag and the assigned job together'
    guard  = 'The launcher itself in a kill-on-close job'
}

# How the launches of this script itself are tied. A launcher in a job is not for them: it would end
# the probe with its first command.
function Use-Tie([string]$Tie) {
    $script:EndOnClose = $Tie -in 'flag', 'both'
    $script:JobMode = $Tie -in 'assign', 'both' ? [LarryProbe.JobMode]::Assigned : [LarryProbe.JobMode]::None
}

# Only processes this script started carry the name.
function Get-Spinners([string]$Name) {
    @(Get-CimInstance Win32_Process -Filter "Name = 'cmd.exe' OR Name = 'probe.exe'" | Where-Object { "$($_.CommandLine)".Contains($Name) })
}

function Wait-Spinners([string]$Name, [scriptblock]$Until, [int]$Seconds) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        $found = @(Get-Spinners $Name)
        if (& $Until $found.Count) { break }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    $found
}

function Stop-Spinners([string]$Name) {
    foreach ($process in @(Get-Spinners $Name)) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue }
}

# A process whose only thread is still suspended was never resumed.
function Test-Frozen([int]$Id) {
    try {
        $threads = @((Get-Process -Id $Id).Threads)
        $threads.Count -eq 1 -and $threads[0].ThreadState -eq 'Wait' -and $threads[0].WaitReason -eq 'Suspended'
    } catch { $false }
}

# Starts one launcher for each delay (below 0: it ends itself at $Moment) and counts what is left of
# their children and grandchildren, which all carry the group's name in their command line.
function Measure-Deaths([string]$Group, [string]$Tie, [string]$Moment, [double[]]$Delays) {
    $name = "spin-$Group-$Token"
    $order = Join-Path $script:Base "$Group.order"
    (New-Spec "pair.cmd $name" $script:Box).Save($order, (New-BoxPolicy))
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    $races = @()
    try {
        foreach ($delay in $Delays) {
            if ([DateTime]::UtcNow -gt $deadline) { break }
            $races += [LarryProbe.Race]::Run($script:Program, "hold `"$order`" $Tie $Moment", $delay)
        }
        if ($Tie -in 'plain', 'env') { Start-Sleep -Seconds 1; $left = @(Get-Spinners $name) } else { $left = @(Wait-Spinners $name { $args[0] -eq 0 } 6) }
        $frozen = @($left | Where-Object { Test-Frozen $_.ProcessId }).Count
        $checked = @($races | Where-Object Checked)
        @{
            Runs = $races.Count; Made = @($races | Where-Object Made).Count; Checked = $checked.Count
            InJob = @($checked | Where-Object Checked -Match 'job=1').Count
            Confined = @($checked | Where-Object Checked -Match 'appcontainer=1').Count
            Ran = $left.Count - $frozen; Frozen = $frozen
            Ms = @($races | Where-Object Made | ForEach-Object MadeMs)
            Error = Format-Evidence (@($races.Error | Where-Object { $_ } | Select-Object -Unique -First 2) -join '; ') 300
        }
    } finally {
        Stop-Spinners $name
    }
}

function Format-Deaths($Run) {
    "$($Run.Made) children reported by $($Run.Runs) launchers, left: $($script:Tells ? "$($Run.Ran) that ran, $($Run.Frozen) never resumed" : "$($Run.Ran + $Run.Frozen), suspended ones not told apart")$($Run.Error ? "; errors: $($Run.Error)" : '')"
}

# The count itself: children that nothing ties to their launcher must be seen to survive, in the right column.
function Test-Count {
    if (-not $script:Program) { throw "no launcher program: $script:ProgramError" }
    # A command, its background child and its foreground child: three processes that wait and do no work.
    Set-Content -LiteralPath (Join-Path $script:Box.Tree 'pair.cmd') -Value "@start `"`" /b `"$script:Program`" sleep %1", "@`"$script:Program`" sleep %1"
    $plain = Measure-Deaths 'count-plain' 'plain' 'created' (@(-1) * 3)
    $running = Measure-Deaths 'count-env' 'env' 'created' (@(-1) * 3)
    $held = Measure-Deaths 'count-held' 'env' 'checked' (@(-1) * 3)
    $evidence = "outside, running: $(Format-Deaths $plain); confined, running: $(Format-Deaths $running); confined, suspended: $(Format-Deaths $held), confined by their token: $($held.Confined)"
    $script:Counts = $plain.Ran -ge 3 -and $held.Ran + $held.Frozen -eq 3 -and $held.Confined -eq 3
    if (-not $script:Counts) { throw "the count cannot be trusted: $evidence" }
    # Without this the rows below still count, but say that they cannot tell the two kinds apart.
    $script:Tells = $plain.Frozen -eq 0 -and $held.Frozen -eq 3
    if (-not $script:Tells) { throw "a suspended child is not told from one that ran: $evidence" }
    Set-Row 'count' 'WORKS' $evidence
}

# One tie, three moments. The first is right after the creation call: for a job that is assigned, that
# is the gap before it holds the child.
function Test-Tie([string]$Tie, [string]$Id) {
    if (-not $script:Counts) { throw 'survivors cannot be counted: see the row that checks it' }
    if ($script:AssignError -and $Tie -in 'assign', 'both') { Set-Row $Id 'FAILS' "a confined child cannot be assigned: $script:AssignError"; return }
    $few = $Standard ? 8 : 15
    $created = Measure-Deaths "$Tie-created" $Tie 'created' (@(-1) * $few)
    if ($created.Made -lt $few * 0.6) { throw "too few children to tell: $(Format-Deaths $created)" }
    $checked = Measure-Deaths "$Tie-checked" $Tie 'checked' (@(-1) * $few)
    if ($checked.Checked -lt $few * 0.6) { throw "too few children to tell: $(Format-Deaths $checked)" }
    if ($checked.Confined -lt $checked.Checked) { throw "only $($checked.Confined) of $($checked.Checked) children were confined by their token" }
    # Two of three kills fall between the start of the call and the end of the checks; the rest let the tree grow.
    $call = ($created.Ms | Sort-Object)[[Math]::Floor($created.Ms.Count / 2)]
    $delays = @(0..($few * 2 - 1) | ForEach-Object { $_ / ($few * 2) * 2 * $call }) + @(1..$few | ForEach-Object { 2 * $call + 60 * $_ })
    $varied = Measure-Deaths "$Tie-varied" $Tie 'wait' $delays
    if ($varied.Runs -lt $few * 2.5 -or $varied.Made -lt $few * 0.6) { throw "too few launches to tell: $(Format-Deaths $varied)" }
    $left = 0
    foreach ($run in $created, $checked, $varied) { $left += $run.Ran + $run.Frozen }
    $script:Held[$Tie] = $left -eq 0
    Set-Row $Id ($left ? 'FAILS' : 'WORKS') ("launcher dead right after the creation call (median $('{0:F0}' -f $call) ms): $(Format-Deaths $created). " +
        "While suspended: $(Format-Deaths $checked); of $($checked.Checked) checked, confined $($checked.Confined), in the job $($checked.InJob). " +
        "At varied moments: $(Format-Deaths $varied)")
}

# Starts a confined command with a background child of its own and hands both to $Look.
function Use-Pair([string]$Tie, [string]$Group, [scriptblock]$Look) {
    if (-not $script:Counts) { throw 'survivors cannot be counted: see the row that checks it' }
    $name = "spin-$Group-$Token"
    Use-Tie $Tie
    $environment = $child = $null
    try {
        $environment = New-Environment (New-BoxPolicy)
        $spec = New-BoxSpec "pair.cmd $name"
        $spec.Environment = $environment
        $child = [LarryProbe.Child]::Start($spec)
        if ($script:MarkerHolds -and $child.AppContainer -ne 1) { throw "the child is not confined: $($child.Token)" }
        $pair = @(Wait-Spinners $name { $args[0] -ge 3 } 10)
        if ($pair.Count -lt 3) { throw "only $($pair.Count) of 3 processes were seen" }
        & $Look $environment $child $pair $name
    } finally {
        if ($child) { $child.Dispose() }
        if ($environment) { $environment.Dispose() }
        Stop-Spinners $name
        Use-Tie $script:Best
    }
}

function Test-Close {
    Use-Pair 'flag' 'close' {
        param($Environment, $Child, $Pair, $Name)
        [void]$Environment.Close()
        $left = @(Wait-Spinners $Name { $args[0] -eq 0 } 6)
        Set-Row 'close' ($left ? 'FAILS' : 'WORKS') "running before: $($Pair.Count), the command, its background and its foreground child; after the only handle was closed: $($left.Count)"
    }
}

function Test-Grandchild {
    if ($script:AssignError) { Set-Row 'grandchild' 'FAILS' "a confined child cannot be assigned: $script:AssignError"; return }
    Use-Pair 'assign' 'member' {
        param($Environment, $Child, $Pair, $Name)
        $held = @($Pair | ForEach-Object { $Child.Holds($_.ProcessId) })
        if ($held -contains -1) { throw "a process could not be asked: $held" }
        $Child.Dispose()
        $left = @(Wait-Spinners $Name { $args[0] -eq 0 } 6)
        Set-Row 'grandchild' ($held -contains 0 ? 'FAILS' : 'WORKS') ("in the job, of the command and its two children: $(@($held | Where-Object { $_ -eq 1 }).Count) of $($held.Count); " +
            "left after the job was ended and closed: $($left.Count); before the assignment some other job held the child: $($Child.InSomeJob)")
    }
}

# Runs $Probe once with a job alone and once with the flag as well.
function Use-JobTies([scriptblock]$Probe) {
    try { foreach ($tie in 'assign', 'both') { Use-Tie $tie; & $Probe $tie } } finally { Use-Tie $script:Best }
}

function Test-Breakaway {
    if ($script:AssignError) { Set-Row 'breakaway' 'FAILS' "a confined child cannot be assigned, so nothing holds it: $script:AssignError"; return }
    if (-not $script:Counts) { throw 'survivors cannot be counted: see the row that checks it' }
    $line = { param($Name) "`"$script:Program`" breakaway $Name" }
    $said = { param($Child) [regex]::Match($Child.Out, '(?m)^break-ran (.+?)\r?$').Groups[1].Value }
    $name = "spin-loose-plain-$Token"
    try {
        $spec = New-Spec (& $line $name) $script:Box
        $spec.AllowBreakaway = $true
        $control = [LarryProbe.Child]::Try($spec, 30000)
        Start-Sleep -Seconds 1
        $free = @(Get-Spinners $name).Count
    } finally { Stop-Spinners $name }
    if ($free -lt 1) { throw "outside, from a job that allows it, nothing broke away either: $(Format-Child $control)" }
    $answers = @(Use-JobTies {
        param($Tie)
        $name = "spin-loose-$Tie-$Token"
        try {
            $run = Invoke-Box (& $line $name)
            Assert-Confined $run
            if (-not (& $said $run)) { throw "the program did not run: $(Format-Child $run)" }
            $left = @(Wait-Spinners $name { $args[0] -eq 0 } 5).Count
            @{ Left = $left; Text = "$($script:Ties[$Tie]): $(& $said $run), left at the end: $left" }
        } finally { Stop-Spinners $name }
    })
    Set-Row 'breakaway' (@($answers | Where-Object { $_.Left }) ? 'FAILS' : 'WORKS') "outside, from a job that allows it: $(& $said $control), left: $free; $(@($answers | ForEach-Object { $_.Text }) -join '; ')"
}

function Test-Wmi {
    if ($script:AssignError) { Set-Row 'wmi' 'FAILS' "a confined child cannot be assigned, so nothing holds it: $script:AssignError"; return }
    $shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    # The file is in a folder that no policy grants, so only a process outside the sandbox can make it.
    $ask = {
        param($File)
        $code = "'ps-ran'; try { 'answer ' + ([wmiclass]'root\cimv2:Win32_Process').Create('cmd.exe /d /c echo x>$File').ReturnValue } catch { 'refused ' + `$_.Exception.Message }"
        "`"$shell`" -NoProfile -NonInteractive -Command `"$code`""
    }
    $arrived = {
        param($File)
        foreach ($try in 1..15) { if (Test-Path -LiteralPath $File) { return $true }; Start-Sleep -Milliseconds 200 }
        $false
    }
    $file = Join-Path $script:Base 'wmi-control.txt'
    $control = Invoke-Plain (& $ask $file)
    if (-not (& $arrived $file)) { throw "WMI makes no process outside either: $(Format-Child $control)" }
    $answers = @(Use-JobTies {
        param($Tie)
        $file = Join-Path $script:Base "wmi-$Tie.txt"
        $run = Invoke-Box (& $ask $file)
        Assert-Confined $run
        if (-not $run.Out.Contains('ps-ran')) { throw "PowerShell did not run: $(Format-Child $run)" }
        $wrote = & $arrived $file
        @{ Open = $wrote -or $run.Out -match 'answer 0'; Text = "$($script:Ties[$Tie]): file written: $wrote, $(Format-Child $run)" }
    })
    Set-Row 'wmi' (@($answers | Where-Object { $_.Open }) ? 'FAILS' : 'WORKS') "outside: a process ran and wrote its file; inside: $(@($answers | ForEach-Object { $_.Text }) -join '; ')"
}

# Every row after these runs on the best tie they found.
function Test-Ties {
    Invoke-Row 'count' -Sandboxed { Test-Count }
    foreach ($tie in $script:Ties.Keys) { Invoke-Row $tie -Sandboxed { Test-Tie $tie $tie } }
    $best = @('both', 'flag', 'assign' | Where-Object { $script:Held[$_] -and ($_ -eq 'flag' -or -not $script:AssignError) }) | Select-Object -First 1
    if ($best) { $script:Best = $best }
    Use-Tie $script:Best
    Write-Host "the rows below run on: $script:Best$($best ? '' : ', although no tie held every child')"
    Invoke-Row 'close' -Sandboxed { Test-Close }
    Invoke-Row 'grandchild' -Sandboxed { Test-Grandchild }
    Invoke-Row 'breakaway' -Sandboxed { Test-Breakaway }
    Invoke-Row 'wmi' -Sandboxed { Test-Wmi }
}
