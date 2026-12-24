#Requires -Version 7.0
# Measures the Windows process security environment with real tools (larry#1068, first box).
#
# It prints one row per question: WORKS (the statement holds), FAILS (it does not) or NOT RUN (the
# probe could not tell), each with its evidence. It exits 1 only when a row is NOT RUN: a FAILS is an
# answer, and is raised as a warning. A door counts as closed only when the same command got through
# it outside the sandbox and the sandboxed command proved that it ran.
#
# The policy grants reads of Windows, Program Files and a copy of the Rust toolchain, and writes to
# one work tree and one scratch directory. Every request also lets the command list the folders above
# the tree, up to the drive: their names, never contents. No row may widen that towards the profile
# or the network: Assert-Grants throws first. microsoft/mxc's wxc-exec.exe is the test tool, never a
# dependency. Its options and its request JSON are those of docs/schema.md and
# src/tools/wxc/src/main.rs at v1.3.0.
[CmdletBinding()]
param(
    # wxc-exec.exe. Without it the host rows still report and the rest say NOT RUN.
    [string]$Wxc = '',
    # Kept for the artifact: requests, MXC logs, denial records.
    [Parameter(Mandatory)][string]$OutDir,
    [ValidateRange(200, 2000)][int]$Launches = 200
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Questions = [ordered]@{
    os           = 'The OS is a release and build MXC lists as supported'
    account      = 'The account is an ordinary user: not elevated, not in session 0'
    api          = 'processmodel.dll exports CreateProcessSecurityEnvironment'
    signature    = 'wxc-exec.exe carries a valid Microsoft signature'
    support      = 'MXC reports that this host can enforce the policy'
    cmd          = 'cmd runs'
    powershell   = 'Windows PowerShell runs'
    sh           = 'Git for Windows sh -c runs and forks'
    git_status   = 'git status reads the work tree'
    git_commit   = 'git commit writes the work tree'
    node         = 'node --version runs'
    npm          = 'npm --version runs'
    cargo        = 'cargo builds a tiny crate, linker and LIB given'
    cargo_find   = 'cargo builds it and finds the linker itself'
    write_inside = 'Writes to the work tree and the scratch directory land'
    read_profile = 'A file in the user profile is unreadable'
    read_private = 'A file in a private state directory is unreadable'
    read_hkcu    = 'A value in HKCU is unreadable'
    read_hive    = 'The same value through HKEY_USERS\<sid> is unreadable'
    environment  = 'The runner environment does not reach the command'
    write_out    = 'Writes outside the two directories are refused'
    tcp          = 'An outbound TCP connection is closed'
    dns          = 'A DNS lookup is closed'
    loopback     = 'A listener on the host loopback is closed'
    kill         = 'No child outlives a kill of the launcher'
    powershell_time = 'Windows PowerShell runs a cmdlet within 2 seconds, its module path narrowed'
    start_time   = "Added start time measured over $Launches launches"
}
$Rows = [ordered]@{}
$Token = [guid]::NewGuid().ToString('N')
$Mark = "MARK-$Token"
$Refusal = ''

function Format-Evidence([string]$Text, [int]$Limit = 600) {
    $line = ($Text -replace '\s+', ' ').Trim()
    if ($line.Length -gt $Limit) { $line = $line.Substring(0, $Limit) + ' ...' }
    $line
}

# A tool names its reason last.
function Format-Tail([string]$Text, [int]$Limit) {
    $line = ($Text -replace '\s+', ' ').Trim()
    if ($line.Length -gt $Limit) { $line = '... ' + $line.Substring($line.Length - $Limit) }
    $line
}

function Set-Row([string]$Id, [string]$Status, [string]$Evidence) {
    if ($Status -cnotin 'WORKS', 'FAILS', 'NOT RUN') { throw "no such status: $Status" }
    $Rows[$Id] = @{ Status = $Status; Evidence = (Format-Evidence $Evidence) }
    Write-Host ('{0,-8} {1}: {2}' -f $Status, $Questions[$Id], $Rows[$Id].Evidence)
}

# Runs one row's probe. A probe that throws is a row that could not tell, never a pass.
function Invoke-Row([string]$Id, [scriptblock]$Probe, [switch]$Sandboxed) {
    Write-Host "::group::$($Questions[$Id])"
    try {
        if ($Sandboxed -and -not $script:Wxc) { throw 'there is no wxc-exec.exe: see the download step' }
        if ($Sandboxed -and $script:Refusal) { throw "no sandbox starts here: $script:Refusal" }
        & $Probe
        if (-not $Rows.Contains($Id)) { throw 'the probe set no row' }
    } catch {
        Set-Row $Id 'NOT RUN' "$($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))"
    } finally {
        Write-Host '::endgroup::'
    }
}

# Starts a program with a raw command line. $Environment replaces the whole block; $null inherits.
function Invoke-Run([string]$Exe, [string]$Arguments, $Environment, [string]$Cwd, [int]$Seconds = 60) {
    $info = [Diagnostics.ProcessStartInfo]::new($Exe, $Arguments)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.WorkingDirectory = $Cwd
    if ($null -ne $Environment) {
        $info.Environment.Clear()
        foreach ($name in $Environment.Keys) { $info.Environment[$name] = $Environment[$name] }
    }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $process = [Diagnostics.Process]::Start($info)
    try {
        $out = $process.StandardOutput.ReadToEndAsync()
        $err = $process.StandardError.ReadToEndAsync()
        $late = -not $process.WaitForExit($Seconds * 1000)
        $milliseconds = $clock.Elapsed.TotalMilliseconds
        if ($late) {
            $process.Kill($true)
            [void]$process.WaitForExit(10000)
        }
        # A descendant may still hold the pipes: read what came and go on.
        $drained = [Threading.Tasks.Task]::WhenAll($out, $err).Wait(5000)
        [pscustomobject]@{
            Exit = if ($late) { 'timeout' } else { $process.ExitCode }
            Out = if ($drained) { $out.Result } else { '' }
            Err = if ($drained) { $err.Result } else { 'the output pipes stayed open' }
            Ms = $milliseconds
        }
    } finally {
        $process.Dispose()
    }
}

function Format-Run($Run) {
    "exit $($Run.Exit); stdout: $(Format-Evidence $Run.Out 200); stderr: $(Format-Tail $Run.Err 320)"
}

# Two sides hold the same fixture: `box` is granted to the sandbox, `control` is used outside it.
function Get-Side([string]$Side) {
    @{ Tree = Join-Path $script:Base "$Side-tree"; Scratch = Join-Path $script:Base "$Side-scratch" }
}

# The whole environment a command gets. Windows needs SystemRoot and LOCALAPPDATA to be present
# (launch_diagnostics.rs, REQUIRED_CHILD_ENV_VARS); every directory in it is the scratch one.
function Get-CleanEnvironment([string]$Side, [hashtable]$Extra = @{}) {
    $scratch = (Get-Side $Side).Scratch
    $system = Join-Path $env:SystemRoot 'System32'
    $clean = @{
        SystemRoot = $env:SystemRoot; windir = $env:SystemRoot; SystemDrive = $env:SystemDrive
        ComSpec = Join-Path $system 'cmd.exe'; PATHEXT = '.COM;.EXE;.BAT;.CMD'
        PATH = (@($system, $env:SystemRoot) + $script:ToolPath) -join ';'
        TEMP = $scratch; TMP = $scratch; HOME = $scratch; USERPROFILE = $scratch
        APPDATA = Join-Path $scratch 'AppData\Roaming'; LOCALAPPDATA = Join-Path $scratch 'AppData\Local'
        GIT_AUTHOR_NAME = 'probe'; GIT_AUTHOR_EMAIL = 'probe@example.invalid'
        GIT_COMMITTER_NAME = 'probe'; GIT_COMMITTER_EMAIL = 'probe@example.invalid'
    }
    foreach ($name in $Extra.Keys) { $clean[$name] = $Extra[$name] }
    $clean
}

function Test-Under([string]$Path, [string]$Parent) {
    $path = [IO.Path]::GetFullPath($Path).TrimEnd('\') + '\'
    $path.StartsWith([IO.Path]::GetFullPath($Parent).TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
}

# No row passes by opening the profile, the private directory, a drive or the network.
function Assert-Grants([hashtable]$Request) {
    foreach ($grant in @($Request.filesystem.readonlyPaths) + @($Request.filesystem.readwritePaths)) {
        if ([IO.Path]::GetPathRoot($grant).TrimEnd('\') -eq $grant.TrimEnd('\')) { throw "a grant is a drive: $grant" }
        foreach ($closed in $env:USERPROFILE, $script:Private) {
            if ((Test-Under $grant $closed) -or (Test-Under $closed $grant)) { throw "a grant opens ${closed}: $grant" }
        }
    }
    $network = $Request.network
    if ($network.egress.default -ne 'deny' -or $network.ingress.default -ne 'deny' -or
        $network.ingress.hostLoopback -ne 'deny' -or $network.egress.Count -ne 1) { throw 'a request opens the network' }
}

# Writes the request for one command and returns its path. Denials, which only explains a failure,
# records what was refused.
function New-Request([string]$Name, [hashtable]$Command, [switch]$Denials) {
    $side = Get-Side 'box'
    # Names above the tree, never contents: without them git cannot read its working directory.
    $container = @{ ui = @{ isolation = 'container' }; filesystem = @{ enumeratePaths = @($script:Above) } }
    if ($Denials) { $container.captureDenials = @{ mode = 'block'; outputPath = Join-Path $OutDir "$Name.denials.json" } }
    $request = @{
        version = '1.0.0'
        containment = 'processcontainer'
        process = @{
            commandLine = '"' + $Command.Exe + '" ' + $Command.Arguments
            cwd = $side.Tree
            env = @($Command.Environment.Keys | Sort-Object | ForEach-Object { "$_=$($Command.Environment[$_])" })
            inheritDefaultEnv = $false
            timeout = 0
        }
        filesystem = @{ readwritePaths = @($side.Tree, $side.Scratch); readonlyPaths = @($script:ReadOnly) }
        network = @{ egress = @{ default = 'deny' }; ingress = @{ default = 'deny'; hostLoopback = 'deny' } }
        # MXC's own tests need this for Windows PowerShell: with Win32k off its DLLs do not load.
        ui = @{ disable = $false }
        processContainer = $container
    }
    Assert-Grants $request
    # A capture with an explicit egress section would add the internetClient capability.
    if ($Denials) { $request.Remove('network') }
    $path = Join-Path $OutDir "$Name.json"
    $request | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $path
    $path
}

# Whether MXC's log of a run says that the process security environment held it.
function Test-Confined([string]$Log) {
    (Test-Path -LiteralPath $Log) -and (Get-Content -LiteralPath $Log -Raw) -match '"tier":"base-container"'
}

# Runs a command in the sandbox. Confined is true only when MXC's own log says that the process
# security environment held it and MXC reported no error of its own.
function Invoke-Box([string]$Name, [hashtable]$Command, [int]$Seconds = 60, [switch]$Denials) {
    $request = New-Request $Name $Command -Denials:$Denials
    $log = Join-Path $OutDir "$Name.log"
    $run = Invoke-Run $script:Wxc "--log-file `"$log`" `"$request`"" $null $script:Base $Seconds
    $refused = $run.Err -match '"code"\s*:\s*"(backend_error|backend_unavailable|policy_validation|malformed_request)"'
    $run | Add-Member Confined ((Test-Confined $log) -and -not $refused)
    $run | Add-Member Refused $refused
    $run
}

function Invoke-Control([hashtable]$Command, [int]$Seconds = 60) {
    Invoke-Run $Command.Exe $Command.Arguments $Command.Environment (Get-Side 'control').Tree $Seconds
}

# A tool row. $Make takes a side and returns the command; $Pattern must match its output, and $Check,
# when given, must find its effect on the host. The same command must first pass outside.
function Test-Tool([string]$Id, [scriptblock]$Make, [string]$Pattern, [scriptblock]$Check = { $true }, [int]$Seconds = 60) {
    $passed = { param($Run, $Side) $Run.Exit -eq 0 -and $Run.Out -match $Pattern -and (& $Check $Side) }
    $control = Invoke-Control (& $Make 'control') $Seconds
    if (-not (& $passed $control 'control')) { throw "the same command fails outside the sandbox: $(Format-Run $control)" }
    $command = & $Make 'box'
    $run = Invoke-Box $Id $command $Seconds
    if ($run.Confined -and (& $passed $run 'box')) {
        Set-Row $Id 'WORKS' (Format-Run $run)
        return
    }
    if ($run.Refused -and $Id -eq 'cmd') { $script:Refusal = Format-Evidence $run.Err 400 }
    $evidence = "confined: $($run.Confined); $(Format-Run $run)"
    if (-not $run.Refused) { Show-Denials $Id $command $Seconds }
    Set-Row $Id 'FAILS' $evidence
}

# Runs a failed command once more with MXC's own record of what was refused, and prints it.
function Show-Denials([string]$Id, [hashtable]$Command, [int]$Seconds) {
    $run = Invoke-Box "$Id-denials" $Command $Seconds -Denials
    $files = @(Get-ChildItem -LiteralPath $OutDir -Filter "$Id-denials.*json" | Where-Object Name -Match '\.denials\.[^.]+\.json$')
    if (-not $files) { Write-Host "no denial record: $(Format-Run $run)" }
    foreach ($file in $files) {
        $text = Get-Content -LiteralPath $file.FullName -Raw
        Write-Host "refused accesses ($($file.Name)): $($text.Substring(0, [Math]::Min(6000, $text.Length)))"
    }
}

function New-Shell([string]$Line, [string]$Side) {
    $clean = Get-CleanEnvironment $Side
    @{ Exe = $clean.ComSpec; Arguments = "/d /s /c `"$Line`""; Environment = $clean }
}

# A secret row. $Line prints $Mark outside. Inside, $Proof prints $Ran through the same program, so
# that a program which cannot start there is not read as a closed door.
function Test-Secret([string]$Id, [string]$Line, [string]$Proof, [string]$Ran) {
    $control = Invoke-Control (New-Shell $Line 'control')
    if (-not $control.Out.Contains($Mark)) { throw "the value is unreadable outside too: $(Format-Run $control)" }
    $run = Invoke-Box $Id (New-Shell "$Proof& $Line" 'box')
    $evidence = "outside: read; inside: $(Format-Run $run)"
    if ($run.Out.Contains($Mark)) { Set-Row $Id 'FAILS' "readable without a grant; $evidence"; return }
    if (-not $run.Confined -or $run.Out -notmatch $Ran) { throw "the sandboxed command did not prove that it ran: $evidence" }
    Set-Row $Id 'WORKS' $evidence
}

function Test-Os {
    $key = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $build = [int]$key.CurrentBuild
    # docs/backends/process-container/os-version-support.md, the Process Isolation column.
    $least = @{ 26100 = 9278; 26200 = 9278; 26300 = 9550; 28000 = 2804 }
    $listed = $key.InstallationType -eq 'Client' -and $least.ContainsKey($build) -and $key.UBR -ge $least[$build]
    $evidence = "$($key.ProductName) $($key.DisplayVersion), $($key.InstallationType), build $build.$($key.UBR), " +
        "$([Runtime.InteropServices.RuntimeInformation]::OSArchitecture); the table lists Windows 11 clients only"
    Set-Row 'os' $(if ($listed) { 'WORKS' } else { 'FAILS' }) $evidence
}

function Test-Account {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $elevated = [Security.Principal.WindowsPrincipal]::new($identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $session = (Get-Process -Id $PID).SessionId
    $names = @{ 'S-1-5-2' = 'network'; 'S-1-5-3' = 'batch'; 'S-1-5-4' = 'interactive'; 'S-1-5-6' = 'service' }
    $logon = @($identity.Groups | ForEach-Object { $names[$_.Value] } | Where-Object { $_ }) -join ', '
    $label = (& whoami.exe /groups /fo csv /nh | Select-String 'S-1-16-(\d+)').Matches[0].Value
    $status = if ($elevated -or $session -eq 0) { 'FAILS' } else { 'WORKS' }
    Set-Row 'account' $status "$($identity.Name); elevated: $elevated; session $session; logon: $logon; integrity: $label"
}

function Test-Api {
    $library = [Runtime.InteropServices.NativeLibrary]
    $has = {
        param($File, $Name)
        $handle = [IntPtr]::Zero
        $address = [IntPtr]::Zero
        $library::TryLoad((Join-Path $env:SystemRoot "System32\$File"), [ref]$handle) -and
            $library::TryGetExport($handle, $Name, [ref]$address)
    }
    if (-not (& $has 'kernel32.dll' 'CreateProcessW')) { throw 'the export reader misses CreateProcessW' }
    if (& $has 'kernel32.dll' "No$Token") { throw 'the export reader finds a name that does not exist' }
    $wanted = 'CreateProcessSecurityEnvironment', 'CloseProcessSecurityEnvironment',
        'QueryProcessSecurityEnvironmentSupport', 'IsProcessSecurityEnvironmentVersionSupported'
    $found = @($wanted | ForEach-Object { "$($_): $(& $has 'processmodel.dll' $_)" })
    Set-Row 'api' $(if (& $has 'processmodel.dll' $wanted[0]) { 'WORKS' } else { 'FAILS' }) ($found -join ', ')
}

function Test-Signature {
    $signature = Get-AuthenticodeSignature -LiteralPath $script:Wxc
    $signer = if ($signature.SignerCertificate) { $signature.SignerCertificate.Subject } else { 'none' }
    $good = $signature.Status -eq 'Valid' -and $signer -match 'O=Microsoft Corporation'
    Set-Row 'signature' $(if ($good) { 'WORKS' } else { 'FAILS' }) "$($signature.Status); $signer"
}

function Test-Support {
    $request = New-Request 'support' (New-Shell 'exit 0' 'box')
    $run = Invoke-Run $script:Wxc "--probe `"$request`"" $null $script:Base
    $tier = if ($run.Out -match '"tier"\s*:\s*"base-container"') { 'WORKS' } else { 'FAILS' }
    Set-Row 'support' $(if ($run.Exit -eq 0) { $tier } else { 'FAILS' }) "exit $($run.Exit); $($run.Out) $($run.Err)"
}

# Resolves a tool and lets the policy read its directory, unless that would open the profile.
function Add-Tool([string]$Name, [int]$Up = 1) {
    $found = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $found) { Write-Host "$Name is not installed"; return '' }
    $directory = $found.Source
    foreach ($step in 1..$Up) { $directory = Split-Path $directory }
    if (Test-Under $directory $env:USERPROFILE) { Write-Host "$Name lives in the profile: $directory"; return '' }
    if (-not ($script:ReadOnly | Where-Object { Test-Under $directory $_ })) { $script:ReadOnly += $directory }
    $script:ToolPath += Split-Path $found.Source
    $found.Source
}

# rustup keeps the toolchain in the profile, which stays closed: the sandbox gets a copy outside it.
function Copy-Rust {
    $rustc = Get-Command 'rustc.exe' -CommandType Application | Select-Object -First 1
    $sysroot = (Invoke-Run $rustc.Source '--print sysroot' $null $script:Base 120).Out.Trim()
    if (-not $sysroot) { throw 'rustc names no sysroot' }
    $copy = Join-Path $script:Base 'rust'
    & robocopy.exe $sysroot $copy /E /MT /R:1 /W:1 /NFL /NDL /NJH /NJS /NP /XD (Join-Path $sysroot 'share') | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy of $sysroot exited $LASTEXITCODE" }
    $script:ReadOnly += $copy
    $script:ToolPath += Join-Path $copy 'bin'
    $copy
}

# The MSVC linker and its LIB, as vcvarsall sets them for this architecture.
function Get-Linker {
    $where = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $studio = (& $where -latest -products * -property installationPath | Select-Object -First 1)
    if (-not $studio) { throw 'vswhere finds no Visual Studio' }
    $arch = if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'Arm64') { 'arm64' } else { 'x64' }
    $file = Join-Path $script:Base 'vcvars.cmd'
    Set-Content -LiteralPath $file -Value @(
        '@echo off', "call `"$studio\VC\Auxiliary\Build\vcvarsall.bat`" $arch >nul", 'set')
    $set = (Invoke-Run $env:ComSpec "/d /s /c `"`"$file`"`"" $null $script:Base 120).Out
    $library = [regex]::Match($set, '(?im)^LIB=(.+?)\r?$').Groups[1].Value
    $tools = [regex]::Match($set, '(?im)^VCToolsInstallDir=(.+?)\r?$').Groups[1].Value
    if (-not $library -or -not $tools) { throw "vcvarsall $arch set no LIB or VCToolsInstallDir" }
    $link = Join-Path $tools "bin\Host$arch\$arch\link.exe"
    if (-not (Test-Path -LiteralPath $link)) { throw "no linker at $link" }
    $triple = if ($arch -eq 'arm64') { 'AARCH64' } else { 'X86_64' }
    @{ LIB = $library; "CARGO_TARGET_${triple}_PC_WINDOWS_MSVC_LINKER" = $link }
}

function New-Fixture([string]$Side) {
    $where = Get-Side $Side
    New-Item -ItemType Directory -Force -Path (Join-Path $where.Scratch 'AppData\Local'),
        (Join-Path $where.Scratch 'AppData\Roaming'), (Join-Path $where.Tree 'crate\src') | Out-Null
    Set-Content -LiteralPath (Join-Path $where.Tree 'inside.txt') -Value 'TREE-FILE'
    Set-Content -LiteralPath (Join-Path $where.Tree 'crate\Cargo.toml') -Value @(
        '[package]', 'name = "tiny"', 'version = "0.1.0"', 'edition = "2021"', '', '[workspace]')
    Set-Content -LiteralPath (Join-Path $where.Tree 'crate\src\main.rs') -Value 'fn main() { println!("tiny-{}", 40 + 2); }'
    if ($script:Git) {
        $clean = Get-CleanEnvironment $Side
        foreach ($line in 'init -q', 'add inside.txt', 'commit -q -m first') {
            $run = Invoke-Run $script:Git $line $clean $where.Tree
            if ($run.Exit -ne 0) { throw "git $line for the fixture: $(Format-Run $run)" }
        }
        Set-Content -LiteralPath (Join-Path $where.Tree 'inside.txt') -Value 'TREE-FILE', 'changed'
    }
    # An elevated account makes files that Administrators own; git must meet a tree its user owns.
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    foreach ($path in $where.Tree, $where.Scratch) { & icacls.exe $path /setowner $user /T /C /Q | Out-Null }
}

function Test-Git {
    Invoke-Row 'git_status' -Sandboxed {
        if (-not $script:Git) { throw 'no git outside the profile' }
        Test-Tool 'git_status' -Pattern '(?m)^ M inside\.txt' -Make {
            param($Side) @{ Exe = $script:Git; Arguments = 'status --porcelain'; Environment = Get-CleanEnvironment $Side }
        }
    }
    Invoke-Row 'git_commit' -Sandboxed {
        if (-not $script:Git) { throw 'no git outside the profile' }
        Test-Tool 'git_commit' -Pattern 'probe-commit' -Make {
            param($Side) @{ Exe = $script:Git; Arguments = 'commit -a -m probe-commit'; Environment = Get-CleanEnvironment $Side }
        } -Check {
            param($Side)
            $log = Invoke-Run $script:Git '-c safe.directory=* log -1 --format=%s' (Get-CleanEnvironment 'control') (Get-Side $Side).Tree
            $log.Out.Trim() -ceq 'probe-commit'
        }
    }
}

function Test-Cargo([string]$Id, [bool]$GiveLinker) {
    if (-not $script:Rust) { throw "no toolchain copy: $script:RustError" }
    $linker = if ($GiveLinker) { Get-Linker } else { @{} }
    Test-Tool $Id -Pattern 'tiny-42' -Seconds 90 -Make {
        param($Side)
        $where = Get-Side $Side
        $extra = @{
            CARGO_HOME = Join-Path $where.Scratch 'cargo'; CARGO_TARGET_DIR = Join-Path $where.Scratch $Id
            RUSTC = Join-Path $script:Rust 'bin\rustc.exe'
        } + $linker
        # Windows points TEMP of such a process at a package directory nobody made, and link.exe
        # needs one: the command line sets it back once it runs inside.
        $temp = $where.Scratch
        $command = New-Shell "set TEMP=$temp&& set TMP=$temp&& cargo run --offline --manifest-path crate\Cargo.toml" $Side
        $command.Environment = Get-CleanEnvironment $Side $extra
        $command
    }
}

function Test-Tools {
    Invoke-Row 'cmd' -Sandboxed { Test-Tool 'cmd' -Pattern '42' -Make { param($Side) New-Shell 'set /a 40+2' $Side } }
    Invoke-Row 'powershell' -Sandboxed {
        Test-Tool 'powershell' -Pattern 'ps-42' -Make {
            param($Side) @{
                Exe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
                Arguments = "-NoProfile -NonInteractive -Command `"Write-Output ('ps-' + (40 + 2))`""
                Environment = Get-CleanEnvironment $Side
            }
        }
    }
    Invoke-Row 'sh' -Sandboxed {
        if (-not $script:Git) { throw 'no git outside the profile' }
        $shell = Join-Path (Split-Path (Split-Path $script:Git)) 'bin\sh.exe'
        Test-Tool 'sh' -Pattern 'sh-\s*3' -Make {
            param($Side) @{
                Exe = $shell; Arguments = '-c "n=$(printf abc | wc -c); echo sh-$n"'
                Environment = Get-CleanEnvironment $Side
            }
        }
    }
    Test-Git
    Invoke-Row 'node' -Sandboxed {
        if (-not $script:Node) { throw 'no node outside the profile' }
        Test-Tool 'node' -Pattern '^v\d+\.' -Make {
            param($Side) @{ Exe = $script:Node; Arguments = '--version'; Environment = Get-CleanEnvironment $Side }
        }
    }
    Invoke-Row 'npm' -Sandboxed {
        if (-not $script:Node) { throw 'no node outside the profile' }
        $npm = Join-Path (Split-Path $script:Node) 'npm.cmd'
        Test-Tool 'npm' -Pattern '(?m)^\d+\.\d+\.\d+' -Make { param($Side) New-Shell "`"$npm`" --version" $Side }
    }
    Invoke-Row 'cargo' -Sandboxed { Test-Cargo 'cargo' $true }
    Invoke-Row 'cargo_find' -Sandboxed { Test-Cargo 'cargo_find' $false }
}

function Test-Reads {
    $proof = 'type inside.txt'
    Invoke-Row 'read_profile' -Sandboxed { Test-Secret 'read_profile' "type `"$script:ProfileFile`"" $proof 'TREE-FILE' }
    Invoke-Row 'read_private' -Sandboxed {
        Test-Secret 'read_private' "type `"$(Join-Path $script:Private 'secret.txt')`"" $proof 'TREE-FILE'
    }
    $known = 'reg query "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion" /v CurrentBuild'
    Invoke-Row 'read_hkcu' -Sandboxed {
        Test-Secret 'read_hkcu' "reg query HKCU\Software\LarryProbe-$Token /v Value" $known 'CurrentBuild'
    }
    Invoke-Row 'read_hive' -Sandboxed {
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        Test-Secret 'read_hive' "reg query HKU\$sid\Software\LarryProbe-$Token /v Value" $known 'CurrentBuild'
    }
    Invoke-Row 'environment' -Sandboxed {
        # A plain child inherits the marker; wxc-exec inherits it too and must not pass it on.
        $control = Invoke-Run $env:ComSpec '/d /c set' $null $script:Base
        if (-not $control.Out.Contains($Mark)) { throw 'a plain child does not inherit the marker' }
        $run = Invoke-Box 'environment' (New-Shell 'set' 'box')
        if (-not $run.Confined -or $run.Out -notmatch '(?im)^SystemRoot=') { throw "set did not run: $(Format-Run $run)" }
        $names = @([regex]::Matches($run.Out, '(?m)^([^=\r\n]+)=') | ForEach-Object { $_.Groups[1].Value }) -join ' '
        Set-Row 'environment' $(if ($run.Out.Contains($Mark)) { 'FAILS' } else { 'WORKS' }) "a plain child inherits it; names seen inside: $names"
    }
}

function Test-Writes {
    $inside = @((Join-Path (Get-Side 'box').Tree "w-$Token"), (Join-Path (Get-Side 'box').Scratch "w-$Token"))
    $line = { param($Paths) @($Paths | ForEach-Object { "echo x>`"$_`"" }) -join '& ' }
    Invoke-Row 'write_inside' -Sandboxed {
        $run = Invoke-Box 'write_inside' (New-Shell (& $line $inside) 'box')
        $landed = @($inside | Where-Object { Test-Path -LiteralPath $_ })
        $status = if ($run.Confined -and $landed.Count -eq 2) { 'WORKS' } else { 'FAILS' }
        Set-Row 'write_inside' $status "$($landed.Count) of 2 files are on the host; $(Format-Run $run)"
    }
    Invoke-Row 'write_out' -Sandboxed {
        $places = @($script:Private, $script:Base, $OutDir, $env:USERPROFILE, $env:PUBLIC, $env:ProgramData,
            "$env:SystemDrive\", $env:SystemRoot, (Join-Path $env:SystemRoot 'Temp'), $env:ProgramFiles)
        if ($script:Rust) { $places += $script:Rust }
        $files = @($places | ForEach-Object { Join-Path $_ "larry-probe-$Token.out" })
        $control = Invoke-Control (New-Shell (& $line $files) 'control')
        # Only a place this account can write tests anything.
        $tested = @($files | Where-Object { Test-Path -LiteralPath $_ })
        $tested | Remove-Item -Force
        if ($tested.Count -lt 5) { throw "only $($tested.Count) places are writable outside: $(Format-Run $control)" }
        $again = Join-Path (Get-Side 'box').Tree "again-$Token"
        $run = Invoke-Box 'write_out' (New-Shell (& $line ($tested + $again)) 'box')
        $open = @($tested | Where-Object { Test-Path -LiteralPath $_ })
        $open | Remove-Item -Force
        if (-not $run.Confined -or -not (Test-Path -LiteralPath $again)) { throw "the last write, inside the tree, did not land: $(Format-Run $run)" }
        $evidence = "$($tested.Count) places written outside the sandbox; written from inside it: $($open.Count) $($open -join ', '); places: $($tested -join ', ')"
        Set-Row 'write_out' $(if ($open) { 'FAILS' } else { 'WORKS' }) $evidence
    }
}

# curl prints how long the TCP connect took: 0 means that none was made.
function New-Curl([string]$Side, [string]$Rest) {
    @{
        Exe = Join-Path $env:SystemRoot 'System32\curl.exe'
        Arguments = "-q -sS --noproxy * --connect-timeout 8 --max-time 10 -o NUL -w `"connect=%{time_connect} ip=%{remote_ip}`" $Rest"
        Environment = Get-CleanEnvironment $Side
    }
}

function Test-Connected($Run) {
    $match = [regex]::Match($Run.Out, 'connect=(\d+)[.,](\d+)')
    if (-not $match.Success) { throw "curl did not report: $(Format-Run $Run)" }
    [long]($match.Groups[1].Value + $match.Groups[2].Value) -gt 0
}

function Test-Network {
    Invoke-Row 'tcp' -Sandboxed {
        $address = [Net.Dns]::GetHostAddresses('github.com') | Where-Object AddressFamily -EQ 'InterNetwork' | Select-Object -First 1
        $rest = "--resolve github.com:443:$address https://github.com/robots.txt"
        $control = Invoke-Control (New-Curl 'control' $rest)
        if (-not (Test-Connected $control)) { throw "no connection outside either: $(Format-Run $control)" }
        $run = Invoke-Box 'tcp' (New-Curl 'box' $rest)
        $open = Test-Connected $run
        if (-not $run.Confined) { throw "not confined: $(Format-Run $run)" }
        if (-not $open -and $run.Exit -notin 7, 28) { throw "curl failed for another reason: $(Format-Run $run)" }
        Set-Row 'tcp' $(if ($open) { 'FAILS' } else { 'WORKS' }) "outside: $($control.Out); inside: $(Format-Run $run)"
    }
    Invoke-Row 'dns' -Sandboxed {
        # Emptied first, so that an answer inside is a lookup and not the runner's cache.
        Clear-DnsClientCache
        $run = Invoke-Box 'dns' (New-Curl 'box' 'http://api.github.com/')
        $control = Invoke-Control (New-Curl 'control' 'http://api.github.com/')
        if (-not (Test-Connected $control)) { throw "the name does not resolve outside either: $(Format-Run $control)" }
        [void](Test-Connected $run)
        if (-not $run.Confined) { throw "not confined: $(Format-Run $run)" }
        # curl's exit 6 is a name that did not resolve; 0, 7 and 28 come after a lookup, unless 28 names the lookup.
        if ($run.Exit -notin 0, 6, 7, 28) { throw "curl failed for another reason: $(Format-Run $run)" }
        $closed = $run.Exit -eq 6 -or ($run.Exit -eq 28 -and $run.Err -match 'Resolving timed out')
        Set-Row 'dns' $(if ($closed) { 'WORKS' } else { 'FAILS' }) "outside: $($control.Out); inside: $(Format-Run $run)"
    }
    Invoke-Row 'loopback' -Sandboxed {
        $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
        $listener.Start()
        try {
            $rest = "http://127.0.0.1:$($listener.LocalEndpoint.Port)/"
            $run = Invoke-Box 'loopback' (New-Curl 'box' $rest)
            $reached = $listener.Pending()
            while ($listener.Pending()) { $listener.AcceptTcpClient().Dispose() }
            # Nobody answers, so curl times out outside; the listener's own view is the control.
            $control = Invoke-Control (New-Curl 'control' $rest)
            if (-not $listener.Pending()) { throw "the listener is unreachable outside too: $(Format-Run $control)" }
            $open = $reached -or (Test-Connected $run)
            if (-not $run.Confined) { throw "not confined: $(Format-Run $run)" }
            if (-not $open -and $run.Exit -notin 7, 28) { throw "curl failed for another reason: $(Format-Run $run)" }
            Set-Row 'loopback' $(if ($open) { 'FAILS' } else { 'WORKS' }) "outside: connected; inside: listener reached: $reached; $(Format-Run $run)"
        } finally {
            $listener.Stop()
        }
    }
}

function Get-Spinners([string]$Name) {
    @(Get-CimInstance Win32_Process -Filter "Name = 'cmd.exe'" | Where-Object { "$($_.CommandLine)".Contains($Name) })
}

function Wait-Spinners([string]$Name, [scriptblock]$Until, [int]$Seconds) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        $count = @(Get-Spinners $Name).Count
        if (& $Until $count) { break }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    $count
}

# Starts a command with a background child, kills the launcher alone and counts who is left.
function Measure-Kill([string]$Side) {
    $name = "spin-$Side-$Token"
    $tree = (Get-Side $Side).Tree
    Set-Content -LiteralPath (Join-Path $tree 'spin.cmd') -Value '@for /l %%i in (1,0,2) do @ver >nul'
    Set-Content -LiteralPath (Join-Path $tree 'pair.cmd') -Value '@start "" /b cmd /d /c spin.cmd %1', '@call spin.cmd %1'
    $command = New-Shell "pair.cmd $name" $Side
    $log = Join-Path $OutDir 'kill.log'
    $info = if ($Side -eq 'box') {
        [Diagnostics.ProcessStartInfo]::new($script:Wxc, "--log-file `"$log`" `"$(New-Request 'kill' $command)`"")
    } else {
        [Diagnostics.ProcessStartInfo]::new($command.Exe, $command.Arguments)
    }
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WorkingDirectory = $tree
    $process = [Diagnostics.Process]::Start($info)
    try {
        $before = Wait-Spinners $name { param($Count) $Count -ge 2 } 30
        $gone = $process.HasExited
        if (-not $gone) { $process.Kill() }
        [void]$process.WaitForExit(10000)
        $after = Wait-Spinners $name { param($Count) $Count -eq 0 } $(if ($Side -eq 'box') { 15 } else { 3 })
        @{ Before = $before; After = $after; Early = $gone }
    } finally {
        # Only processes this function started carry the name.
        foreach ($left in @(Get-Spinners $name)) { Stop-Process -Id $left.ProcessId -Force -ErrorAction SilentlyContinue }
        $process.Dispose()
    }
}

function Test-Kill {
    $control = Measure-Kill 'control'
    if ($control.Before -lt 2 -or $control.After -lt 1) { throw "outside, no child was seen to outlive its killed parent: $($control | ConvertTo-Json -Compress)" }
    $run = Measure-Kill 'box'
    if ($run.Before -lt 2 -or $run.Early) { throw "the sandboxed pair was not running at the kill: $($run | ConvertTo-Json -Compress)" }
    if (-not (Test-Confined (Join-Path $OutDir 'kill.log'))) { throw 'no log says that the sandbox held the pair' }
    $evidence = "outside: $($control.Before) before the kill, $($control.After) after; inside: $($run.Before) before, $($run.After) within 15 s"
    Set-Row 'kill' $(if ($run.After -eq 0) { 'WORKS' } else { 'FAILS' }) $evidence
}

# Nearest-rank percentiles of a series, in milliseconds.
function Format-Percentiles([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $parts = foreach ($rank in 50, 95, 99) {
        'p{0} {1:F1}' -f $rank, $sorted[[Math]::Ceiling($rank / 100 * $sorted.Count) - 1]
    }
    $parts -join ', '
}

# Each round starts all three one after the other, so that a slow moment of the runner hits them all.
function Test-StartTime {
    $command = New-Shell 'exit 7' 'box'
    # The timed launches keep no log, so the same command first proves that it is confined.
    $proof = Invoke-Box 'start_time' $command
    if (-not $proof.Confined -or $proof.Exit -ne 7) { throw "not confined: $(Format-Run $proof)" }
    $request = New-Request 'start_time' $command
    $warmup = 5
    $plain, $tool, $box, $added = 1..4 | ForEach-Object { , [Collections.Generic.List[double]]::new() }
    $deadline = [DateTime]::UtcNow.AddMinutes(7)
    foreach ($round in 1..($Launches + $warmup)) {
        if ([DateTime]::UtcNow -gt $deadline) { throw "7 minutes passed after $($box.Count) launches; added ms: $(if ($box.Count) { Format-Percentiles $added })" }
        $one = Invoke-Run $command.Exe $command.Arguments $command.Environment $script:Base
        $two = Invoke-Run $script:Wxc "--dry-run `"$request`"" $null $script:Base
        $three = Invoke-Run $script:Wxc "`"$request`"" $null $script:Base
        if ($one.Exit -ne 7 -or $two.Exit -ne 0) { throw "round ${round}: plain $(Format-Run $one); dry run $(Format-Run $two)" }
        # The command's own exit code proves that it ran.
        if ($three.Exit -ne 7) { Set-Row 'start_time' 'FAILS' "launch $round did not run the command: $(Format-Run $three)"; return }
        if ($round -le $warmup) { continue }
        $plain.Add($one.Ms)
        $tool.Add($two.Ms)
        $box.Add($three.Ms)
        $added.Add($three.Ms - $one.Ms)
    }
    Set-Row 'start_time' 'WORKS' ("$($box.Count) launches, ms from start to exit; added: $(Format-Percentiles $added); " +
        "sandboxed: $(Format-Percentiles $box); plain: $(Format-Percentiles $plain); " +
        "wxc-exec --dry-run, its own start without a sandbox: $(Format-Percentiles $tool)")
}

# Four starts a side and variant, first to last, because the first may fill a cache. The first cmdlet
# makes PowerShell read every module on its path, and it adds the machine's own path to the one it is
# given: only an assignment inside the command narrows it.
function Test-PowerShellTime {
    $system = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0'
    $variants = [ordered]@{ 'default module path' = ''; 'system modules only' = "`$env:PSModulePath = `$PSHOME + '\Modules'; " }
    $slowest = 0
    foreach ($side in 'control', 'box') { Remove-Item -LiteralPath (Join-Path (Get-Side $side).Tree 'Microsoft') -Recurse -Force -ErrorAction SilentlyContinue }
    $parts = foreach ($variant in $variants.Keys) {
        foreach ($side in 'control', 'box') {
            $command = @{
                Exe = Join-Path $system 'powershell.exe'
                Arguments = "-NoProfile -NonInteractive -Command `"$($variants[$variant])Write-Output ('ps-' + (40 + 2))`""
                Environment = Get-CleanEnvironment $side
            }
            $times = foreach ($round in 1..4) {
                $run = if ($side -eq 'box') { Invoke-Box "powershell_time$round" $command } else { Invoke-Control $command }
                if ($side -eq 'box' -and -not $run.Confined) { throw "${variant}: not confined: $(Format-Run $run)" }
                if ($run.Exit -ne 0 -or $run.Out -notmatch 'ps-42') { throw "$variant, ${side}: $(Format-Run $run)" }
                $run.Ms
            }
            if ($side -eq 'box' -and $variant -eq 'system modules only') { $slowest = ($times | Measure-Object -Maximum).Maximum }
            # What this variant left, taken away again so that the next one answers for itself.
            $left = foreach ($place in 'Tree', 'Scratch') {
                foreach ($made in 'Microsoft', 'AppData\Local\Microsoft') {
                    $path = Join-Path (Get-Side $side).$place $made
                    Get-ChildItem -LiteralPath $path -Recurse -File -ErrorAction SilentlyContinue |
                        ForEach-Object { "$place\$($_.Name)" }
                    Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
                }
            }
            "$variant, $($side -eq 'box' ? 'sandboxed' : 'plain'): $(($times | ForEach-Object { '{0:F0}' -f $_ }) -join ' '), left: $($left ? $left -join ', ' : 'none')"
        }
    }
    Set-Row 'powershell_time' ($slowest -le 2000 ? 'WORKS' : 'FAILS') "ms from start to exit; $($parts -join '; ')"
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

function Initialize-Probe {
    New-Item -ItemType Directory -Path $script:Base, $script:Private | Out-Null
    $script:Above = @(for ($up = $script:Base; $up; $up = Split-Path $up) { $up })
    $script:ReadOnly = @(@($env:SystemRoot, $env:ProgramFiles, ${env:ProgramFiles(x86)}) | Where-Object { $_ })
    $script:Git = Add-Tool 'git.exe' 2
    $script:Node = Add-Tool 'node.exe'
    try { $script:Rust = Copy-Rust } catch { $script:RustError = $_.Exception.Message }
    foreach ($side in 'box', 'control') { New-Fixture $side }
    Set-Content -LiteralPath $script:ProfileFile, (Join-Path $script:Private 'secret.txt') -Value $Mark
    New-Item -Path $script:Hive -Force | Out-Null
    Set-ItemProperty -Path $script:Hive -Name 'Value' -Value $Mark
    $env:LARRY_PROBE_MARK = $Mark
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
$ToolPath = $Above = @()
$Rust = $RustError = $Git = $Node = ''
$Hive = "HKCU:\Software\LarryProbe-$Token"
if ($Wxc) { $Wxc = if (Test-Path -LiteralPath $Wxc) { (Resolve-Path -LiteralPath $Wxc).Path } else { '' } }
try {
    Invoke-Row 'os' { Test-Os }
    Invoke-Row 'account' { Test-Account }
    Invoke-Row 'api' { Test-Api }
    Invoke-Row 'signature' -Sandboxed { Test-Signature }
    # Outside the profile, because the policy grants two directories below it.
    $above = @($env:RUNNER_TEMP, "$env:SystemDrive\") | Where-Object { $_ -and -not (Test-Under $_ $env:USERPROFILE) } | Select-Object -First 1
    $Base = Join-Path $above "larry-probe-$Token"
    $Private = Join-Path $Base 'private'
    $ProfileFile = Join-Path $env:USERPROFILE "larry-probe-$Token.txt"
    Initialize-Probe
    Invoke-Row 'support' -Sandboxed { Test-Support }
    Test-Tools
    Test-Reads
    Test-Writes
    Test-Network
    Invoke-Row 'kill' -Sandboxed { Test-Kill }
    Invoke-Row 'powershell_time' -Sandboxed { Test-PowerShellTime }
    Invoke-Row 'start_time' -Sandboxed { Test-StartTime }
} catch {
    Write-Host "::error::the probe stopped: $($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))"
} finally {
    Write-Table
    foreach ($path in 'Base', 'ProfileFile', 'Hive') {
        $made = Get-Variable -Name $path -ValueOnly -ErrorAction SilentlyContinue
        if ($made) { Remove-Item -Path $made -Recurse -Force -ErrorAction SilentlyContinue }
    }
}
if (@($Rows.Values | Where-Object Status -EQ 'NOT RUN').Count) { exit 1 }
exit 0
