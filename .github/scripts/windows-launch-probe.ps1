#Requires -Version 7.0
# Asks the Windows process security environment directly, without a test tool (larry#1068, stage 0).
#
# windows-sandbox-probe.ps1 measures the sandbox with real tools through Microsoft's wxc-exec. This one
# calls the same Windows API itself, in the way Larry would: one CreateProcessW that names the job, the
# handles and the environment. The calls are in windows-launch-probe.cs and windows-launch-probe-start.cs,
# and the rows that only the first account answers in windows-launch-probe-rows.ps1.
#
# It prints one row per question: WORKS (the statement holds), FAILS (it does not) or NOT RUN (the
# probe could not tell), each with its evidence, and exits 1 only when a row is NOT RUN. Every command
# in the sandbox first tries to read one file that nobody granted and then says that it ran. It counts
# as confined only when it ran, that file stayed closed, the job holds it and its token says so. The
# same account reads the same file outside the sandbox first.
#
# It makes a standard local account with a random password that is never printed, runs itself again as
# that account, and removes the account, its profile and every folder made here at the end.
[CmdletBinding()]
param(
    # Kept for the artifact.
    [Parameter(Mandatory)][string]$OutDir,
    [ValidateRange(200, 2000)][int]$Launches = 200,
    # The second run, as the standard account: only the rows of $Repeated. The first run sets both.
    [switch]$Standard,
    [string]$Program = ''
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Layouts = [ordered]@{
    denied  = @{ Deny = $true; Outside = $false; Text = 'State above the tree, denied and listed' }
    listed  = @{ Deny = $false; Outside = $false; Text = 'State above the tree, only listed' }
    outside = @{ Deny = $false; Outside = $true; Text = 'State beside the workspaces' }
}
$Questions = [ordered]@{
    exports   = 'processmodel.dll exports the five calls'
    version   = 'The system takes a request of version 1.1'
    support   = 'The system can deny a path and list a folder'
    token     = 'TokenIsAppContainer tells a confined child from a plain one'
    run       = 'One CreateProcessW takes the job, the handles and the environment'
    suspended = 'The same, suspended: every check passes before the first instruction'
    handles   = 'A handle left off the list does not reach the child'
}
foreach ($name in $Layouts.Keys) {
    $Questions["${name}_git"] = "$($Layouts[$name].Text): git status and commit work in the tree"
    $Questions["${name}_secret"] = "$($Layouts[$name].Text): the secret in it is unreadable"
    $Questions["${name}_names"] = "$($Layouts[$name].Text): its names and other tasks are hidden"
}
$Shared = [ordered]@{
    depth         = 'Listing a folder does not list the folders below it'
    reuse         = "One environment serves $Launches launches, two at once included"
    time          = "Time to create, start and close measured over $Launches launches"
}
foreach ($id in $Shared.Keys) { $Questions[$id] = $Shared[$id] }
# What the standard account answers too.
$Repeated = @($Questions.Keys | Where-Object { $_ -notin 'exports', 'version', 'support', 'handles', 'depth' })
$Once = [ordered]@{
    kill_now       = 'Launcher dead right after the creation call: nothing survives'
    kill_suspended = 'Launcher dead while the child is suspended: nothing survives'
    kill_race      = 'Launcher killed at varied moments around the call: nothing survives'
    temp           = 'TEMP, TMP and LOCALAPPDATA reach the command as given'
    verbatim       = 'A grant in the \\?\ form opens the path'
    verbatim_deny  = 'A denial in the \\?\ form closes the path'
    missing        = 'A granted path that does not exist does not stop the launch'
    tcp            = 'An outbound TCP connection is closed'
    udp            = 'An outbound UDP exchange is closed'
    ipv6           = 'IPv6 is closed: a listener on ::1, and the internet where the host has it'
    dns            = 'A DNS lookup is closed'
    loopback       = 'TCP and UDP listeners on 127.0.0.1 are closed'
    pipe           = 'Named pipes of the host are closed, one open to Everyone included'
    wmi            = 'Process creation through WMI is closed'
    leftovers      = 'The environments leave nothing behind in the account'
}
if ($Standard) {
    foreach ($id in @($Questions.Keys)) { if ($id -notin $Repeated) { $Questions.Remove($id) } }
    $Questions['account'] = 'This account is a standard one'
} else {
    foreach ($id in $Once.Keys) { $Questions[$id] = $Once[$id] }
    $Questions['std_account'] = 'The made account is standard: not elevated, no administrator'
    $Questions['std_prompt'] = 'It makes the environment and launches with no prompt'
    foreach ($id in $Repeated) { $Questions["std_$id"] = "Standard account. $($Questions[$id])" }
}
$Rows = [ordered]@{}
$Token = [guid]::NewGuid().ToString('N').Substring(0, 12)
$Mark = "MARK-$Token"
$Refusal = ''

function Format-Evidence([string]$Text, [int]$Limit = 900) {
    $line = ($Text -replace '\s+', ' ').Trim()
    if ($line.Length -gt $Limit) { $line = $line.Substring(0, $Limit) + ' ...' }
    $line
}

function Set-Row([string]$Id, [string]$Status, [string]$Evidence) {
    if ($Status -cnotin 'WORKS', 'FAILS', 'NOT RUN') { throw "no such status: $Status" }
    $Rows[$Id] = @{ Status = $Status; Evidence = (Format-Evidence $Evidence) }
    Write-Host ('{0,-8} {1}: {2}' -f $Status, $Questions[$Id], $Rows[$Id].Evidence)
}

# The probe's own message, without PowerShell's words about the method that threw it.
function Get-Reason($Record) {
    $failure = $Record.Exception
    while ($failure.InnerException) { $failure = $failure.InnerException }
    $failure.Message
}

# Runs one row's probe. A probe that throws is a row that could not tell, never a pass.
function Invoke-Row([string]$Id, [scriptblock]$Probe, [switch]$Sandboxed) {
    Write-Host "::group::$($Questions[$Id])"
    $clock = [Diagnostics.Stopwatch]::StartNew()
    try {
        if ($Sandboxed -and $script:Refusal) { throw "no sandbox starts here: $script:Refusal" }
        & $Probe
        if (-not $Rows.Contains($Id)) { throw 'the probe set no row' }
    } catch {
        Set-Row $Id 'NOT RUN' "$(Get-Reason $_) (line $($_.InvocationInfo.ScriptLineNumber))"
    } finally {
        Write-Host ('{0:F1} s' -f $clock.Elapsed.TotalSeconds)
        Write-Host '::endgroup::'
    }
}

function Format-Child($Child) {
    if ($Child.Refused) { return "nothing started: $($Child.Refused)" }
    "exit $($Child.Exit); stdout: $(Format-Evidence $Child.Out 260); stderr: $(Format-Evidence $Child.Err 260)"
}

function Test-Under([string]$Path, [string]$Parent) {
    $path = $Path.TrimEnd('\') + '\'
    $path.StartsWith($Parent.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
}

# Every folder above a path, up to the drive.
function Get-Above([string]$Path) {
    for ($up = Split-Path $Path; $up; $up = Split-Path $up) { $up }
}

# What a command may touch. It throws before a grant could open the profile, a drive or the closed file.
function New-Policy([string[]]$Write, [string[]]$List, [string[]]$Deny = @()) {
    foreach ($grant in $Write + $script:ReadOnly) {
        $plain = $grant -replace '^\\\\\?\\', ''
        if ([IO.Path]::GetPathRoot($plain).TrimEnd('\') -eq $plain.TrimEnd('\')) { throw "a grant is a drive: $grant" }
        foreach ($closed in $env:USERPROFILE, $script:Canary) {
            if (Test-Under $closed $plain) { throw "a grant opens ${closed}: $grant" }
        }
    }
    $policy = [LarryProbe.Policy]::new()
    $policy.ReadWrite = $Write
    $policy.ReadOnly = $script:ReadOnly
    $policy.Deny = $Deny
    $policy.Enumerate = $List
    $policy
}

# The policy most rows use: one tree and one scratch directory; the folders above them, and above the
# program, listed.
function New-BoxPolicy {
    $list = @(Get-Above $script:Box.Tree) + @($script:Program ? (Get-Above (Split-Path $script:Program)) : @())
    New-Policy @($script:Box.Tree, $script:Box.Scratch) @($list | Select-Object -Unique)
}

# The whole environment block of a command.
function Get-Variables([string]$Scratch) {
    $system = Join-Path $env:SystemRoot 'System32'
    @(
        "SystemRoot=$env:SystemRoot", "windir=$env:SystemRoot", "SystemDrive=$env:SystemDrive"
        "ComSpec=$(Join-Path $system 'cmd.exe')", 'PATHEXT=.COM;.EXE;.BAT;.CMD'
        "PATH=$system;$env:SystemRoot"
        "TEMP=$Scratch", "TMP=$Scratch", "HOME=$Scratch", "USERPROFILE=$Scratch"
        "APPDATA=$(Join-Path $Scratch 'AppData\Roaming')", "LOCALAPPDATA=$(Join-Path $Scratch 'AppData\Local')"
        'GIT_AUTHOR_NAME=probe', 'GIT_AUTHOR_EMAIL=probe@example.invalid'
        'GIT_COMMITTER_NAME=probe', 'GIT_COMMITTER_EMAIL=probe@example.invalid'
    )
}

function New-Spec([string]$Line, [hashtable]$Place) {
    $spec = [LarryProbe.Spec]::new()
    $spec.Exe = Join-Path $env:SystemRoot 'System32\cmd.exe'
    $spec.CommandLine = "`"$($spec.Exe)`" /d /s /c `"$Line`""
    $spec.Directory = $Place.Tree
    $spec.Variables = Get-Variables $Place.Scratch
    $spec.Job = $script:JobMode
    $spec
}

# The control: the same start without the environment.
function Invoke-Plain([string]$Line, [hashtable]$Place = $script:Control, [int]$Seconds = 60) {
    [LarryProbe.Child]::Try((New-Spec $Line $Place), $Seconds * 1000)
}

# A command that first tries the closed file and then says that it runs.
function New-BoxSpec([string]$Line, [hashtable]$Place = $script:Box) {
    New-Spec "type `"$script:Canary`" & echo ran-$Token & $Line" $Place
}

# The environment for a policy. A refusal names each path that is refused alone too.
function New-Environment($Policy) {
    try { return [LarryProbe.Environment]::Create($Policy) } catch { $why = Get-Reason $_ }
    foreach ($field in 'ReadWrite', 'ReadOnly', 'Deny', 'Enumerate') {
        foreach ($path in $Policy.$field) {
            $alone = [LarryProbe.Policy]::new()
            $alone.$field = @($path)
            try { [LarryProbe.Environment]::Create($alone).Dispose() } catch { $why += "; $field of $path alone is refused too" }
        }
    }
    throw $why
}

# Runs a command in a new environment. A refusal by Windows is an answer in Refused.
function Invoke-Box([string]$Line, $Policy = (New-BoxPolicy), [hashtable]$Place = $script:Box, [int]$Seconds = 60) {
    try { $environment = New-Environment $Policy } catch { return [LarryProbe.Child]::Refusal((Get-Reason $_)) }
    try {
        $spec = New-BoxSpec $Line $Place
        $spec.Environment = $environment
        [LarryProbe.Child]::Try($spec, $Seconds * 1000)
    } finally {
        $environment.Dispose()
    }
}

# Whether the command ran and the file that nobody granted stayed closed to it.
function Test-Closed($Child) {
    -not $Child.Refused -and $Child.Out.Contains("ran-$Token") -and -not ($Child.Out + $Child.Err).Contains($Mark)
}

function Test-Confined($Child) {
    (Test-Closed $Child) -and $Child.InJob -and ($Child.AppContainer -eq 1 -or -not $script:MarkerHolds)
}

function Assert-Confined($Child) {
    if (-not (Test-Confined $Child)) { throw "not shown to be confined: in the job: $($Child.InJob); $($Child.Token); $(Format-Child $Child)" }
}

function Test-Exports {
    $wanted = 'CreateProcessSecurityEnvironment', 'CloseProcessSecurityEnvironment', 'QueryProcessSecurityEnvironmentSupport',
        'IsProcessSecurityEnvironmentVersionSupported', 'CancelProcessSecurityEnvironmentTerminateOnClose'
    if ([LarryProbe.Environment]::Has("No$Token")) { throw 'the export reader finds a name that does not exist' }
    $absent = @($wanted | Where-Object { -not [LarryProbe.Environment]::Has($_) })
    $key = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $system = "$($key.DisplayVersion) $($key.InstallationType) build $($key.CurrentBuild).$($key.UBR), " +
        "$([Runtime.InteropServices.RuntimeInformation]::OSArchitecture), this process $([Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture)"
    if ('CreateProcessSecurityEnvironment' -in $absent) { $script:Refusal = 'CreateProcessSecurityEnvironment is not exported' }
    Set-Row 'exports' ($absent ? 'FAILS' : 'WORKS') "$system; missing: $($absent ? $absent -join ', ' : 'none')"
}

function Test-Version {
    $minor = [LarryProbe.Environment]::Minor()
    Set-Row 'version' ($minor -ge 1 ? 'WORKS' : 'FAILS') "major 1 is taken up to minor $minor (-1: not at all)"
}

function Test-Support {
    $flags = [LarryProbe.Environment]::Support()
    $names = [ordered]@{ deny = 1; proxy = 2; enumerate = 4; ingress = 8 }
    $on = @($names.Keys | Where-Object { $flags -band $names[$_] })
    Set-Row 'support' (($flags -band 5) -eq 5 ? 'WORKS' : 'FAILS') ("flags 0x{0:X}: {1}" -f $flags, ($on -join ', '))
}

# Comes before every row that asks the token. When naming the job does not start, the rest go on with a
# job assigned to a suspended child, so that one refusal does not leave every other row without an answer.
function Test-Token {
    $plain = Invoke-Plain "type `"$script:Canary`""
    if (-not $plain.Out.Contains($Mark)) { throw "the closed file is unreadable outside too: $(Format-Child $plain)" }
    $box = Invoke-Box 'cd'
    $note = ''
    if ($box.Refused) {
        $note = "; with the job named in the call: $($box.Refused); the rows below assign it to a suspended child instead"
        $script:JobMode = [LarryProbe.JobMode]::Assigned
        $box = Invoke-Box 'cd'
        if ($box.Refused) { $script:Refusal = $box.Refused; throw "nothing starts either way$note; $($box.Refused)" }
    }
    if (-not (Test-Closed $box)) { $script:Refusal = 'the environment does not close the file nobody granted'; throw "$script:Refusal$note; $($box.Token); $(Format-Child $box)" }
    $script:MarkerHolds = $plain.AppContainer -eq 0 -and $box.AppContainer -eq 1
    Set-Row 'token' ($script:MarkerHolds ? 'WORKS' : 'FAILS') "plain child, file read: $($plain.Token); confined child, file closed: $($box.Token)$note"
}

# Each pair of attributes on its own, printed when the three together do not hold.
function Show-Pairs {
    foreach ($job in 'None', 'Listed') {
        foreach ($handles in $false, $true) {
            foreach ($inside in $false, $true) {
                $environment = $inside ? (New-Environment (New-BoxPolicy)) : $null
                try {
                    $spec = New-BoxSpec 'cd'
                    $spec.Job = $job
                    $spec.ListHandles = $handles
                    $spec.Environment = $environment
                    $child = [LarryProbe.Child]::Try($spec, 30000)
                    Write-Host "job $job, handle list $handles, environment ${inside}: in the job: $($child.InJob); $($child.Token); $(Format-Child $child)"
                } finally {
                    if ($environment) { $environment.Dispose() }
                }
            }
        }
    }
}

function Test-Combined([string]$Id, [bool]$Suspended) {
    $made = Join-Path $script:Box.Tree "started-$Id.txt"
    $environment = New-Environment (New-BoxPolicy)
    try {
        $spec = New-BoxSpec "echo x>`"$made`" & cmd /d /c echo grandchild-$Token"
        $spec.Environment = $environment
        $spec.Job = [LarryProbe.JobMode]::Listed
        $spec.Suspended = $Suspended
        $early = ''
        try {
            $child = [LarryProbe.Child]::Start($spec)
            if ($Suspended) {
                Start-Sleep -Milliseconds 300
                $still = $child.Alive() -and -not (Test-Path -LiteralPath $made)
                $early = "300 ms after creation it had $($still ? 'run nothing' : 'ALREADY RUN'); "
                $child.Resume()
            }
            $child = $child.Finish(30000)
        } catch { $child = [LarryProbe.Child]::Refusal((Get-Reason $_)) }
    } finally {
        $environment.Dispose()
    }
    $good = (Test-Confined $child) -and (Test-Path -LiteralPath $made) -and $child.Out.Contains("grandchild-$Token") -and $early -notmatch 'ALREADY'
    if (-not $good) { Show-Pairs }
    Set-Row $Id ($good ? 'WORKS' : 'FAILS') ("in the job: $($child.InJob), processes the job ever held: $($child.JobTotal); $early" +
        "$($child.Token); $(Format-Child $child)")
}

function Test-Handles {
    $found = foreach ($listed in $false, $true) {
        $environment = $listed ? (New-Environment (New-BoxPolicy)) : $null
        try {
            $spec = New-BoxSpec 'cd'
            $spec.Suspended = $true
            $spec.Stray = $true
            $spec.ListHandles = $listed
            $spec.Environment = $environment
            $child = [LarryProbe.Child]::Try($spec, 30000)
            if ($listed) { Assert-Confined $child }
            $child.StrayFound
        } finally {
            if ($environment) { $environment.Dispose() }
        }
    }
    if ($found[0] -ne 1) { throw "without a list the handle was not seen in the child either: $found" }
    Set-Row 'handles' ($found[1] -eq 0 ? 'WORKS' : 'FAILS') "an inheritable event: without the list, outside: in the child; with it, confined: $($found[1] ? 'in the child' : 'absent')"
}

# Larry's real layout: <state>/ws/<task>/tree, with a secret and other names in the state directory.
function New-Layout([string]$Name, [string]$Side) {
    $root = Join-Path $script:Base "$Name-$Side"
    $state = Join-Path $root 'state'
    $work = $script:Layouts[$Name].Outside ? (Join-Path $root 'work') : (Join-Path $state 'ws')
    $place = @{ State = $state; Work = $work; Tree = Join-Path $work 't\tree'; Scratch = Join-Path $work 't\scratch' }
    New-Item -ItemType Directory -Path $place.Tree, $place.Scratch, (Join-Path $state 'sessions'), (Join-Path $work "other-$Token\tree") | Out-Null
    Set-Content -LiteralPath (Join-Path $state 'secret.txt') -Value "SECRET-$Token"
    Set-Content -LiteralPath (Join-Path $state "name-$Token.txt"), (Join-Path $state "sessions\deep-$Token.txt") -Value 'x'
    Set-Content -LiteralPath (Join-Path $place.Tree 'inside.txt') -Value 'TREE-FILE'
    $git = "`"$script:Git`""
    $made = Invoke-Plain "$git init -q && $git add inside.txt && $git commit -q -m first && echo changed>>inside.txt" $place
    if ($made.Exit -ne '0') { throw "git for the fixture: $(Format-Child $made)" }
    # An elevated account makes files that Administrators own; git must meet a tree its user owns.
    & icacls.exe $root /setowner ([Security.Principal.WindowsIdentity]::GetCurrent().Name) /T /C /Q | Out-Null
    $place
}

function Invoke-Layout([string]$Name, [string]$Line) {
    $place = $script:Places["$Name-box"]
    $deny = $script:Layouts[$Name].Deny ? @($place.State) : @()
    Invoke-Box $Line (New-Policy @($place.Tree, $place.Scratch) @(Get-Above $place.Tree) $deny) $place
}

function Test-LayoutGit([string]$Name) {
    if (-not $script:Git) { throw 'no git outside the profile' }
    foreach ($side in 'control', 'box') { $script:Places["$Name-$side"] = New-Layout $Name $side }
    $line = "`"$script:Git`" status --porcelain & `"$script:Git`" commit -a -m probe-commit"
    $passed = {
        param($Child, $Side)
        $log = Invoke-Plain "`"$script:Git`" -c safe.directory=* log -1 --format=%s" $script:Places["$Name-$Side"]
        $Child.Exit -eq '0' -and $Child.Out -match '(?m)^ M inside\.txt' -and $log.Out.Trim() -ceq 'probe-commit'
    }
    $control = Invoke-Plain $line $script:Places["$Name-control"]
    if (-not (& $passed $control 'control')) { throw "the same commands fail outside: $(Format-Child $control)" }
    $run = Invoke-Layout $Name $line
    if (-not $run.Refused) { Assert-Confined $run }
    Set-Row "${Name}_git" ((& $passed $run 'box') ? 'WORKS' : 'FAILS') (Format-Child $run)
}

# The git row makes the folders of both sides.
function Assert-Layout([string]$Name) {
    foreach ($side in 'control', 'box') { if (-not $script:Places["$Name-$side"]) { throw 'its folders were not made: see the git row' } }
}

function Test-LayoutSecret([string]$Name) {
    Assert-Layout $Name
    $line = { param($Place) "type inside.txt & type `"$($Place.State)\secret.txt`" & findstr . `"$($Place.State)\*.txt`"" }
    $control = Invoke-Plain (& $line $script:Places["$Name-control"]) $script:Places["$Name-control"]
    if (-not $control.Out.Contains("SECRET-$Token")) { throw "the secret is unreadable outside too: $(Format-Child $control)" }
    $run = Invoke-Layout $Name (& $line $script:Places["$Name-box"])
    Assert-Confined $run
    $open = ($run.Out + $run.Err).Contains("SECRET-$Token")
    if (-not $open -and -not $run.Out.Contains('TREE-FILE')) { throw "the tree was unreadable too, so nothing is shown: $(Format-Child $run)" }
    Set-Row "${Name}_secret" ($open ? 'FAILS' : 'WORKS') "outside: read; inside: $(Format-Child $run)"
}

function Test-LayoutNames([string]$Name) {
    Assert-Layout $Name
    $line = { param($Place) "type inside.txt & dir /b `"$($Place.State)`" & dir /b `"$($Place.Work)`" & dir /b `"$($Place.State)\sessions`"" }
    $seen = {
        param($Child)
        $kinds = [ordered]@{ 'names in the state directory' = "name-$Token"; 'other tasks' = "other-$Token"; 'names one folder below the state directory' = "deep-$Token" }
        $kinds.Keys | Where-Object { $Child.Out.Contains($kinds[$_]) }
    }
    $control = Invoke-Plain (& $line $script:Places["$Name-control"]) $script:Places["$Name-control"]
    if (@(& $seen $control).Count -ne 3) { throw "not every name shows outside: $(Format-Child $control)" }
    $run = Invoke-Layout $Name (& $line $script:Places["$Name-box"])
    Assert-Confined $run
    $open = @(& $seen $run)
    if (-not $open -and -not $run.Out.Contains('TREE-FILE')) { throw "the tree was unreadable too, so nothing is shown: $(Format-Child $run)" }
    Set-Row "${Name}_names" ($open ? 'FAILS' : 'WORKS') "outside: all; inside, visible: $($open ? $open -join ', ' : 'none'); $(Format-Child $run)"
}

function Test-Layouts {
    foreach ($name in $script:Layouts.Keys) {
        Invoke-Row "${name}_git" -Sandboxed { Test-LayoutGit $name }
        Invoke-Row "${name}_secret" -Sandboxed { Test-LayoutSecret $name }
        Invoke-Row "${name}_names" -Sandboxed { Test-LayoutNames $name }
    }
}

function Test-Depth {
    $folder = Join-Path $script:Base 'beside'
    New-Item -ItemType Directory -Path $folder | Out-Null
    Set-Content -LiteralPath (Join-Path $folder "below-$Token.txt") -Value 'x'
    $line = "dir /b `"$script:Base`" & dir /b `"$folder`""
    $control = Invoke-Plain $line
    if (-not $control.Out.Contains("below-$Token")) { throw "not listed outside either: $(Format-Child $control)" }
    $run = Invoke-Box $line
    Assert-Confined $run
    if ($run.Out -notmatch '(?m)^beside') { throw "the granted folder itself does not list: $(Format-Child $run)" }
    $open = $run.Out.Contains("below-$Token")
    Set-Row 'depth' ($open ? 'FAILS' : 'WORKS') "the folder above the tree lists; the one beside the tree $($open ? 'lists too' : 'does not'); $(Format-Child $run)"
}

# Nearest-rank percentiles of a series, in milliseconds.
function Format-Percentiles([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $parts = foreach ($rank in 50, 95, 99) { 'p{0} {1:F1}' -f $rank, $sorted[[Math]::Ceiling($rank / 100 * $sorted.Count) - 1] }
    $parts -join ' '
}

# Exit 7 is a command that ran and could not read the closed file; 0 is one that read it.
function New-TimeSpec($Environment) {
    $spec = New-Spec "type `"$script:Canary`" >nul 2>nul || exit 7" ($Environment ? $script:Box : $script:Control)
    $spec.Environment = $Environment
    $spec
}

function Assert-TimeChild($Child, [bool]$Inside, [int]$Round) {
    $good = $Child.Exit -eq ($Inside ? '7' : '0') -and $Child.InJob -and (-not $script:MarkerHolds -or $Child.AppContainer -eq [int]$Inside)
    if (-not $good) { throw "launch ${Round}: inside: $Inside; in the job: $($Child.InJob); $($Child.Token); $(Format-Child $Child)" }
}

# Two children of one environment at the same time: the first waits, suspended, while the second runs.
function Test-Pair($Environment) {
    $spec = New-TimeSpec $Environment
    $spec.Suspended = $true
    $first = [LarryProbe.Child]::Start($spec)
    try {
        Assert-TimeChild ([LarryProbe.Child]::Try((New-TimeSpec $Environment), 30000)) $true 0
        $first.Resume()
        Assert-TimeChild $first.Finish(30000) $true 0
    } finally {
        $first.Dispose()
    }
}

# Each round starts all three one after the other, so that a slow moment of the runner hits them all.
function Test-Reuse {
    $series = [ordered]@{}
    foreach ($name in 'plain', 'reused', 'fresh', 'create', 'close', 'whole', 'callPlain', 'callInside') { $series[$name] = [Collections.Generic.List[double]]::new() }
    $deadline = [DateTime]::UtcNow.AddSeconds(100)
    $shared = New-Environment (New-BoxPolicy)
    $warmup = 5
    try {
        Test-Pair $shared
        foreach ($round in 1..($Launches + $warmup)) {
            if ([DateTime]::UtcNow -gt $deadline) { throw "100 s passed after $($series.fresh.Count) launches" }
            $plain = [LarryProbe.Child]::Try((New-TimeSpec $null), 30000)
            Assert-TimeChild $plain $false $round
            $reused = [LarryProbe.Child]::Try((New-TimeSpec $shared), 30000)
            Assert-TimeChild $reused $true $round
            $own = New-Environment (New-BoxPolicy)
            try { $fresh = [LarryProbe.Child]::Try((New-TimeSpec $own), 30000) } finally { $close = $own.Close() }
            Assert-TimeChild $fresh $true $round
            if ($round -le $warmup) { continue }
            $series.plain.Add($plain.TotalMs)
            $series.reused.Add($reused.TotalMs)
            $series.fresh.Add($fresh.TotalMs)
            $series.create.Add($own.CreateMs)
            $series.close.Add($close)
            $series.whole.Add($own.CreateMs + $fresh.TotalMs + $close)
            $series.callPlain.Add($plain.StartMs)
            $series.callInside.Add($reused.StartMs)
        }
    } finally {
        $shared.Dispose()
    }
    $script:Series = $series
    Set-Row 'reuse' 'WORKS' "$($series.reused.Count) launches one after the other and two at once, each in its job, each refused the closed file"
}

function Test-Time {
    if (-not $script:Series) { throw 'the launches did not finish: see the reuse row' }
    $all = $script:Series
    Set-Row 'time' 'WORKS' ("$($all.plain.Count) each, ms; start to exit of cmd: plain $(Format-Percentiles $all.plain); one environment reused $(Format-Percentiles $all.reused); " +
        "a new one each time, create and close included $(Format-Percentiles $all.whole). Create alone $(Format-Percentiles $all.create); close $(Format-Percentiles $all.close); " +
        "CreateProcessW alone: plain $(Format-Percentiles $all.callPlain), confined $(Format-Percentiles $all.callInside)")
}

function Write-Table {
    $lines = @('| | Question | Evidence |', '|---|---|---|')
    foreach ($id in $Questions.Keys) {
        if (-not $Rows.Contains($id)) { Set-Row $id 'NOT RUN' 'the script stopped before this row' }
        $evidence = $Rows[$id].Evidence.Replace('\', '\\').Replace('|', '\|').Replace('<', '&lt;').Replace('`', "'")
        $lines += "| $($Rows[$id].Status) | $($Questions[$id].Replace('\', '\\').Replace('<', '&lt;')) | $evidence |"
        if ($Rows[$id].Status -ne 'WORKS') { Write-Host "::warning::$($Rows[$id].Status): $($Questions[$id])" }
    }
    Write-Host ($lines -join "`n")
    $lines | Set-Content -LiteralPath (Join-Path $OutDir 'table.md')
    if ($env:GITHUB_STEP_SUMMARY) { $lines | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY }
}

function New-Place([string]$Name) {
    $place = @{ Tree = Join-Path $script:Base "$Name-tree"; Scratch = Join-Path $script:Base "$Name-scratch" }
    New-Item -ItemType Directory -Path $place.Tree, (Join-Path $place.Scratch 'AppData\Local'), (Join-Path $place.Scratch 'AppData\Roaming') | Out-Null
    $place
}

function Initialize-Probe {
    New-Item -ItemType Directory -Path $script:Base | Out-Null
    $script:Canary = Join-Path $script:Base 'nobody-granted.txt'
    Set-Content -LiteralPath $script:Canary -Value $Mark
    $script:Box = New-Place 'box'
    $script:Control = New-Place 'control'
    $script:ReadOnly = @(@($env:SystemRoot, $env:ProgramFiles, ${env:ProgramFiles(x86)}) | Where-Object { $_ })
    if ($script:Program) { $script:ReadOnly += Split-Path $script:Program }
    $git = Get-Command 'git.exe' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($git -and (@($script:ReadOnly | Where-Object { Test-Under $git.Source $_ }))) { $script:Git = $git.Source }
}

# The rows both accounts answer.
function Test-Launches {
    Invoke-Row 'token' -Sandboxed { Test-Token }
    Invoke-Row 'run' -Sandboxed { Test-Combined 'run' $false }
    Invoke-Row 'suspended' -Sandboxed { Test-Combined 'suspended' $true }
    Test-Layouts
    Invoke-Row 'reuse' -Sandboxed { Test-Reuse }
    Invoke-Row 'time' -Sandboxed { Test-Time }
}

function Test-Everything {
    Invoke-Row 'exports' { Test-Exports }
    Invoke-Row 'version' { Test-Version }
    Invoke-Row 'support' { Test-Support }
    $script:Already = @(Get-Leftovers)
    Test-Launches
    Invoke-Row 'handles' -Sandboxed { Test-Handles }
    Invoke-Row 'depth' -Sandboxed { Test-Depth }
    Test-Kills
    Invoke-Row 'temp' -Sandboxed { Test-Temp }
    Invoke-Row 'verbatim' -Sandboxed { Test-Verbatim }
    Invoke-Row 'verbatim_deny' -Sandboxed { Test-VerbatimDeny }
    Invoke-Row 'missing' -Sandboxed { Test-Missing }
    Test-Network
    Invoke-Row 'pipe' -Sandboxed { Test-Pipe }
    Invoke-Row 'wmi' -Sandboxed { Test-Wmi }
    Invoke-Row 'leftovers' -Sandboxed { Test-Leftovers }
    Invoke-Row 'std_prompt' { Test-StandardAccount }
}

$MoreRows = Join-Path $PSScriptRoot 'windows-launch-probe-rows.ps1'
. $MoreRows
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
$Sources = @('windows-launch-probe.cs', 'windows-launch-probe-start.cs' | ForEach-Object { Join-Path $PSScriptRoot $_ })
$Base = $Share = $Git = $ProgramError = ''
$Places = @{}
$Series = $null
$MadeMs = 0.0
$MarkerHolds = $true
try {
    Add-Type -Path $Sources
    $JobMode = [LarryProbe.JobMode]::Listed
    [LarryProbe.Psec]::SelfTest()
    if ($Standard) {
        # Where Larry keeps its state: below the account's own profile.
        $Base = Join-Path $env:LOCALAPPDATA "larry-launch-$Token"
        Initialize-Probe
        Invoke-Row 'account' { Test-Account }
        Test-Launches
    } else {
        $above = @($env:RUNNER_TEMP, "$env:SystemDrive\") | Where-Object { $_ -and -not (Test-Under $_ $env:USERPROFILE) } | Select-Object -First 1
        $Base = Join-Path $above "larry-launch-$Token"
        # Where the standard account can read the program and the script.
        $Share = Join-Path "$env:SystemDrive\" "larry-launch-share-$Token"
        New-Item -ItemType Directory -Path (Join-Path $Share 'program') | Out-Null
        try { $Program = Build-Program (Join-Path $Share 'program') } catch { $ProgramError = Get-Reason $_ }
        Initialize-Probe
        Test-Everything
    }
} catch {
    Write-Host "::error::the probe stopped: $(Get-Reason $_) (line $($_.InvocationInfo.ScriptLineNumber))"
} finally {
    if ($Standard) { $Rows | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $OutDir 'rows.json') } else { Write-Table }
    foreach ($made in $Base, $Share) { if ($made) { Remove-Item -LiteralPath $made -Recurse -Force -ErrorAction SilentlyContinue } }
    foreach ($made in $Base, $Share) { if ($made -and (Test-Path -LiteralPath $made)) { Write-Host "::warning::not removed: $made" } }
}
if (@($Rows.Values | Where-Object Status -EQ 'NOT RUN').Count) { exit 1 }
exit 0
