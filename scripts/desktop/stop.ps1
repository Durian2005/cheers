# PeerLine 一键停止 —— 由同目录的 stop.vbs 以无窗口方式调用。
#
# 存在的理由：信令服务端是后台进程，关掉客户端窗口它仍在监听 9000，
# 普通用户既看不见也不知道怎么关。启动器解决了「双击就能用」，
# 这里解决它的对称需求：「想收工时怎么彻底关掉」。

$ErrorActionPreference = 'Stop'

$DataDir   = Join-Path $env:LOCALAPPDATA 'PeerLineData'
$LaunchLog = Join-Path $DataDir 'launcher.log'

New-Item -ItemType Directory -Path $DataDir -Force | Out-Null

function Write-Launch {
    param([string]$Text)
    $line = '{0} {1}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Text
    Add-Content -Path $LaunchLog -Value $line -Encoding UTF8
}

$stopped = @()

# 客户端在前：先让窗口正常关闭（它会自己收尾连接与本地库），
# 再停服务端——顺序反过来客户端会先看到一次断线重连。
foreach ($name in @('PeerLine', 'Peerline.Server')) {
    $processes = Get-Process -Name $name -ErrorAction SilentlyContinue
    if (-not $processes) { continue }

    foreach ($proc in $processes) {
        try {
            $graceful = $proc.CloseMainWindow()
            if ($graceful -and (-not $proc.WaitForExit(5000))) {
                Stop-Process -Id $proc.Id -Force
            } elseif (-not $graceful) {
                # 服务端没有窗口，CloseMainWindow 必为 false，只能直接结束；
                # 它不持有需要落盘的状态，硬停不会丢数据。
                Stop-Process -Id $proc.Id -Force
            }
            $stopped += ('{0}(PID {1})' -f $name, $proc.Id)
        } catch {
            Write-Launch ('停止 {0}(PID {1}) 失败：{2}' -f $name, $proc.Id, $_.Exception.Message)
        }
    }
}

if ($stopped.Count -eq 0) {
    Write-Launch '一键停止：没有正在运行的 PeerLine 进程'
} else {
    Write-Launch ('一键停止：已结束 {0}' -f ($stopped -join ', '))
}

# 窗口档案的 pid 文件到此失去意义（下次判定本来也会发现进程不存在），
# 顺手清掉，目录里只剩真正有用的东西。本地库 im_client_* 不受影响。
Get-ChildItem -Path $DataDir -Filter 'window-*.pid' -File -ErrorAction SilentlyContinue |
    Remove-Item -Force -ErrorAction SilentlyContinue

exit 0
