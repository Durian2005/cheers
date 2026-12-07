# PeerLine 一键启动器 —— 由同目录的 launch.vbs 以无窗口方式调用。
#
# 只做三件事：MongoDB 在跑? → 信令服务端在跑?（没有就拉起来并等它就绪）→ 拉起客户端。
# 存在的理由：服务端是独立进程（C/S 架构），双击只起客户端必然「连不上服务」。
#
# 多开：每点一次图标就开一个窗口——第一次是主窗口，之后按 w1/w2… 各分配一个独立档案
# （本地库、证书、信任存储、文件目录、WebView2 用户数据目录全部分开，见 config.rs）。
# 服务端永远只起一份（按 9000 端口判活），窗口多少不影响它。
# 启动流程用命名互斥量串行化：否则连点两下会有两个进程同时判定"端口不通"、各起一份服务端。
#
# ⚠ 启动子进程一律走 ProcessStartInfo，不用 Start-Process：
#   PowerShell 5.1 的 Start-Process 会把 $env 逐条 Add 进一个大小写不敏感的字典，
#   机器上同时存在 PATH 与 Path 这类同名变量时直接抛「已添加项。字典中的关键字…」，
#   整个启动流程当场结束。ProcessStartInfo 由系统直接继承父环境，不经过那份字典。
# ⚠ 也**不要**为了绕开它去「清理」环境变量：Windows 环境变量名本身不区分大小写，
#   删 Path 等于删 PATH，进程随即找不到系统目录与 DLL，报
#   「无法加载或初始化请求的服务提供程序」—— 这条弯路走过一次（2026-12-07）。

param(
    [switch]$NoClient   # 只保证服务端在跑（排错用，不弹客户端）
)

$ErrorActionPreference = 'Stop'

$Root      = $PSScriptRoot
$Port      = 9000
$ReadyWait = 25

$ClientExe = Join-Path $Root 'PeerLine.exe'
$ServerExe = Join-Path $Root 'server\Peerline.Server.exe'
$DataDir   = Join-Path $env:LOCALAPPDATA 'PeerLineData'
$LaunchLog = Join-Path $DataDir 'launcher.log'

# 服务端自己写这份日志（server/ServerLog.cs），启动器只负责读它给用户看。
$ServerLog = Join-Path $DataDir ('server-{0}.log' -f $Port)

# 同机多开的窗口档案。主窗口不设 PEERLINE_PROFILE（本地库 im_client），
# 第二个窗口起按 w1/w2/… 各给一个档案：本地库、证书、信任存储、文件目录、
# WebView2 用户数据目录全部按档案分开（见 client/src-tauri/src/config.rs）。
# 共用任何一项的后果都很具体：同一个库会互相串会话，同一张证书会让服务端的
# 「证书→用户」索引互相覆盖（表现为好友在线却连不上），同一个 WebView2 目录会白屏。
# 名字刻意不用 a/b/c：验收脚本（e2e-m3/m4/m5、capture-m5-shots）用的就是那些档案，
# 撞上就会在第二个窗口里看到测试账号留下的会话。
$WindowTags = @('w1', 'w2', 'w3', 'w4', 'w5')

New-Item -ItemType Directory -Path $DataDir -Force | Out-Null

function Write-Launch {
    param([string]$Text)
    $line = '{0} {1}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Text
    Add-Content -Path $LaunchLog -Value $line -Encoding UTF8
}

# 端口判活：连得上就算服务端在跑。
# 用 BeginConnect + WaitOne 而不是 TcpClient.Connect，是为了给 500ms 上限 ——
# 默认 Connect 在防火墙丢包时要等 20 秒，双击图标后这么久没反应用户只会以为坏了。
function Test-Port {
    param([int]$TargetPort)

    $tcp = New-Object System.Net.Sockets.TcpClient
    try {
        $wait = $tcp.BeginConnect('127.0.0.1', $TargetPort, $null, $null)
        if (-not $wait.AsyncWaitHandle.WaitOne(500)) { return $false }
        $tcp.EndConnect($wait)
        return $true
    } catch {
        return $false
    } finally {
        $tcp.Close()
    }
}

# 弹窗必须短命：上一版用 WinForms 的 MessageBox（模态、无超时），一次失败后没人点确定，
# 弹窗把「启动锁」永久占住，之后每次双击都被挡回「另一个启动流程仍在进行」（2026-12-07 实测）。
# 这里优先用 WScript.Shell.Popup —— 它支持超时；COM 不可用时才退回 MessageBox
# （那种情况调用方必须已经先放掉互斥量）。
function Show-Alert {
    param([string]$Text)

    try {
        $shell = New-Object -ComObject WScript.Shell
        # 30 秒后自动消失，绝不无限等待。
        $shell.Popup($Text, 30, 'PeerLine', 48) | Out-Null
        return
    } catch {
        Write-Launch ('COM 弹窗不可用，改用 WinForms：{0}' -f $_.Exception.Message)
    }

    try {
        Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
        [System.Windows.Forms.MessageBox]::Show($Text, 'PeerLine', 'OK', 'Warning') | Out-Null
    } catch {
        Write-Launch ('（弹窗失败）{0}' -f $Text)
    }
}

# 无窗口启动：CreateNoWindow 让控制台程序也不弹黑框，GUI 程序本来就无控制台。
function Start-Hidden {
    param([string]$FilePath, [string]$WorkingDirectory)

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $FilePath
    $psi.WorkingDirectory = $WorkingDirectory
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    return [System.Diagnostics.Process]::Start($psi)
}

# 某个窗口档案是否已经被占着：靠 pid 文件 + 进程名复核。
# 进程退出后文件会残留，所以必须复核「这个 PID 现在还是不是 PeerLine」，
# 不能只看文件在不在（否则关掉第二个窗口后永远开不回来）。
function Test-WindowRunning {
    param([string]$Tag)

    $pidFile = Join-Path $DataDir ('window-{0}.pid' -f $Tag)
    if (-not (Test-Path $pidFile)) { return $false }

    $value = (Get-Content -Path $pidFile -ErrorAction SilentlyContinue | Select-Object -First 1)
    $processId = 0
    if (-not [int]::TryParse($value, [ref]$processId)) { return $false }

    $proc = Get-Process -Id $processId -ErrorAction SilentlyContinue
    return ($null -ne $proc) -and ($proc.ProcessName -eq 'PeerLine')
}

function Get-FreeWindowTag {
    foreach ($tag in $WindowTags) {
        if (-not (Test-WindowRunning -Tag $tag)) { return $tag }
    }
    return $null
}

# 启动客户端。$Tag 为空 = 主窗口（不设任何变量，沿用 im_client 与默认 WebView2 目录）。
function Start-Client {
    param([string]$Tag)

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $ClientExe
    $psi.WorkingDirectory = $Root
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true

    if (-not $Tag) {
        return [System.Diagnostics.Process]::Start($psi)
    }

    # 给子进程单独设环境变量，只能「临时改本进程环境 → 启动 → 立刻还原」：
    # 子进程在启动瞬间拷贝父环境，之后父进程改了也影响不到它。
    # 不能用 $psi.EnvironmentVariables['X'] = ...：PowerShell 5.1 不支持对索引器属性赋值，
    # 会报「无法对 Null 数组进行索引」（实测）。
    $savedProfile = $env:PEERLINE_PROFILE
    $savedWv2 = $env:WEBVIEW2_USER_DATA_FOLDER
    try {
        $env:PEERLINE_PROFILE = $Tag
        $env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $DataDir ('webview2\{0}' -f $Tag)
        $proc = [System.Diagnostics.Process]::Start($psi)
    } finally {
        # $null 表示原本没有这个变量，删掉而不是赋空串（空串会被客户端当成"有档案但为空"）。
        if ($null -eq $savedProfile) {
            Remove-Item -Path 'Env:PEERLINE_PROFILE' -ErrorAction SilentlyContinue
        } else {
            $env:PEERLINE_PROFILE = $savedProfile
        }
        if ($null -eq $savedWv2) {
            Remove-Item -Path 'Env:WEBVIEW2_USER_DATA_FOLDER' -ErrorAction SilentlyContinue
        } else {
            $env:WEBVIEW2_USER_DATA_FOLDER = $savedWv2
        }
    }

    Set-Content -Path (Join-Path $DataDir ('window-{0}.pid' -f $Tag)) -Value $proc.Id -Encoding ASCII
    return $proc
}

# 库不可达不阻止服务启动（心跳等功能照常），所以这里只尽力拉起，失败仅记日志。
function Confirm-Mongo {
    $service = Get-Service -Name 'MongoDB' -ErrorAction SilentlyContinue
    if (-not $service) {
        Write-Launch '未找到 MongoDB 服务：注册与登录会失败，其余功能不受影响'
        return
    }
    if ($service.Status -eq 'Running') {
        Write-Launch 'MongoDB 服务运行中'
        return
    }

    Write-Launch ('MongoDB 服务状态为 {0}，尝试启动' -f $service.Status)
    try {
        Start-Service -Name 'MongoDB' -ErrorAction Stop
        Write-Launch 'MongoDB 服务已启动'
    } catch {
        Write-Launch ('启动 MongoDB 失败：{0}（多数情况是缺管理员权限，请手动启动）' -f $_.Exception.Message)
    }
}

function Start-Server {
    # 先删旧日志：服务端起不来时目录里就该没有这份文件，免得旧内容误导排错。
    if (Test-Path $ServerLog) {
        Remove-Item $ServerLog -Force -ErrorAction SilentlyContinue
    }

    $proc = Start-Hidden -FilePath $ServerExe -WorkingDirectory (Split-Path -Parent $ServerExe)
    Write-Launch ('服务端已启动，PID {0}' -f $proc.Id)
    return $proc
}

function Wait-ServerReady {
    param($Process)

    $deadline = (Get-Date).AddSeconds($ReadyWait)
    while ((Get-Date) -lt $deadline) {
        if (Test-Port -TargetPort $Port) { return $true }

        # 进程自己退了就别再等满 25 秒：日志里已有退出码，立刻回报。
        if ($Process) {
            try {
                if ($Process.HasExited) {
                    Write-Launch ('服务端进程已退出，退出码 {0}' -f $Process.ExitCode)
                    return $false
                }
            } catch {
                # 进程对象失效时忽略，继续按端口判断
            }
        }
        Start-Sleep -Milliseconds 300
    }
    return $false
}

# 取日志末尾几行塞进弹窗：用户不必先学会找日志文件才知道哪里坏了。
function Get-LogTail {
    if (-not (Test-Path $ServerLog)) { return '（服务端没有写出日志文件）' }
    $lines = Get-Content -Path $ServerLog -Tail 6 -Encoding UTF8 -ErrorAction SilentlyContinue
    if (-not $lines) { return '（日志为空）' }
    return ($lines -join "`n")
}

# 只读检测：机器上若有「同名不同大小写」的环境变量（IDE 系工具常注入），
# 说明这次启动来自 IDE 的进程树而不是资源管理器。只记一笔日志便于排错，
# **绝不去修改**它们——上一个版本就是去"清理"，结果把 PATH 一起删了
# （Windows 环境变量名不区分大小写，删 Path 等于删 PATH）。
function Get-CaseDuplicateEnv {
    $vars = [Environment]::GetEnvironmentVariables('Process')
    $seen = @{}
    $dups = @()
    foreach ($name in @($vars.Keys)) {
        $key = $name.ToUpperInvariant()
        if ($seen.ContainsKey($key)) {
            $dups += ('{0}/{1}' -f $seen[$key], $name)
        } else {
            $seen[$key] = $name
        }
    }
    return $dups
}

function Invoke-Launch {
    Write-Launch '—— 启动器开始 ——'

    $dups = @(Get-CaseDuplicateEnv)
    if ($dups.Count -gt 0) {
        Write-Launch ('环境提示：有 {0} 组同名不同大小写的变量（{1}），多见于从 IDE 启动；不影响正常启动' -f
            $dups.Count, ($dups -join ', '))
    }

    if (-not (Test-Path $ServerExe)) {
        Write-Launch ('缺少服务端程序：{0}' -f $ServerExe)
        Show-Alert ("缺少信令服务端程序：`n{0}`n`n请重新运行仓库里的 scripts\desktop\install-desktop.ps1。" -f $ServerExe)
        return 1
    }
    if (-not (Test-Path $ClientExe)) {
        Write-Launch ('缺少客户端程序：{0}' -f $ClientExe)
        Show-Alert ("缺少客户端程序：`n{0}`n`n请重新运行仓库里的 scripts\desktop\install-desktop.ps1。" -f $ClientExe)
        return 1
    }

    if (Test-Port -TargetPort $Port) {
        Write-Launch ('服务端已在运行（127.0.0.1:{0} 已监听），跳过启动' -f $Port)
    } else {
        Confirm-Mongo
        $serverProc = Start-Server
        if (Wait-ServerReady -Process $serverProc) {
            Write-Launch ('服务端就绪（127.0.0.1:{0} 已监听）' -f $Port)
        } else {
            Write-Launch ('服务端在 {0} 秒内未就绪；日志 {1}' -f $ReadyWait, $ServerLog)
            Show-Alert ("信令服务端未能启动（{0} 秒内 {1} 端口未就绪）。`n`n日志：`n{2}`n`n最后几行：`n{3}`n`n客户端仍会打开，但登录会提示连接失败。" -f
                $ReadyWait, $Port, $ServerLog, (Get-LogTail))
        }
    }

    if ($NoClient) {
        Write-Launch '按 -NoClient 要求，不启动客户端'
        return 0
    }

    # 每点一次图标就开一个窗口：第一次是主窗口，之后按 w1/w2… 各开一个独立档案。
    # 想回到已有窗口从任务栏切——没有"多开"和"切回"的第二个按钮，只有一个图标。
    $running = @(Get-Process -Name 'PeerLine' -ErrorAction SilentlyContinue)
    $count = $running.Count

    $tag = $null
    if ($count -gt 0) {
        $tag = Get-FreeWindowTag
        if (-not $tag) {
            # 档案用满：不再开新的，把已有窗口提到前台（窗口跳出来本身就是反馈）。
            Write-Launch ('窗口已达上限（主窗口 + {0} 个档案），不再开新的' -f $WindowTags.Count)
            try {
                $shell = New-Object -ComObject WScript.Shell
                $shell.AppActivate('PeerLine') | Out-Null
            } catch {
                Write-Launch ('激活已有窗口失败：{0}' -f $_.Exception.Message)
            }
            return 0
        }
    }

    $null = Start-Client -Tag $tag
    if ($tag) {
        Write-Launch ('已启动第 {0} 个窗口，档案 {1}（本地库 im_client_{1}）' -f ($count + 1), $tag)
    } else {
        Write-Launch '客户端已启动（主窗口）'
    }
    return 0
}

# 互斥量串行化整个启动流程：第二个双击等第一个走完，再按端口/进程判活决定要不要动手。
$mutex = New-Object System.Threading.Mutex -ArgumentList $false, 'PeerLineLauncher'
$acquired = $false
$exitCode = 0

try {
    try { $acquired = $mutex.WaitOne(30000) } catch { $acquired = $false }
    if (-not $acquired) {
        Write-Launch '另一个启动流程仍在进行，本次退出（由它负责拉起服务端与客户端）'
        exit 0
    }

    $exitCode = Invoke-Launch
} catch {
    $message = $_.Exception.Message
    Write-Launch ('启动失败：{0}' -f $message)

    # 先放锁再弹窗：弹窗是模态的，用户不点就会一直占着，之后每次双击都被挡回。
    if ($acquired) {
        try { $mutex.ReleaseMutex() } catch { }
        $acquired = $false
    }

    Show-Alert ("PeerLine 启动失败：`n{0}`n`n日志：{1}" -f $message, $LaunchLog)
    $exitCode = 1
} finally {
    if ($acquired) {
        try { $mutex.ReleaseMutex() } catch { }
    }
    $mutex.Dispose()
}

exit $exitCode
