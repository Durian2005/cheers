# 把 Cheers 装成「双击桌面图标即可用」的本机应用。
#
# 做的事：发布服务端 → 拷贝客户端 / 启动器 / 图标到 %LOCALAPPDATA%\Cheers
#        → 重建桌面快捷方式（指向 launch.vbs，图标沿用项目图标）。
#
# 因为客户端与服务端都是独立进程，双击图标必须由启动器先拉起服务端 ——
# 否则用户看到的就是「连接不上服务」。以后改代码，重跑本脚本即可同步到本机。
#
# 用法（在仓库根目录）：
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\desktop\install-desktop.ps1
#   powershell ... -File scripts\desktop\install-desktop.ps1 -Rebuild     # 顺带重编 release 客户端

[CmdletBinding()]
param(
    [switch]$Rebuild,              # 重新构建 release 客户端（约 2 分钟）；默认复用已有产物
    [switch]$SkipDesktopShortcut   # 只更新程序目录，不动桌面快捷方式
)

$ErrorActionPreference = 'Stop'

$RepoRoot  = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$Dest      = Join-Path $env:LOCALAPPDATA 'Cheers'
$ServerDest = Join-Path $Dest 'server'
$ServerProj = Join-Path $RepoRoot 'server\Peerline.Server.csproj'
$ClientSrc  = Join-Path $RepoRoot 'target\release\peerline-client.exe'
$IconSrc    = Join-Path $RepoRoot 'client\src-tauri\icons\icon.ico'
$LauncherDir = $PSScriptRoot

function Write-Step {
    param([string]$Text)
    Write-Host ("==> " + $Text)
}

function Resolve-Dotnet {
    $cmd = Get-Command dotnet -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $fallback = Join-Path $env:ProgramFiles 'dotnet\dotnet.exe'
    if (Test-Path $fallback) { return $fallback }
    throw '找不到 dotnet：请确认 .NET 9 SDK 已安装且在 PATH 里'
}

Write-Step "仓库根目录 $RepoRoot"

# 运行中的进程会锁住 exe，拷贝必然失败；提前拦下比拷一半崩掉清楚。
# 用 @(... | Where-Object) 而不是 `@() += Get-Process`：后者在没找到进程时会往数组里塞一个 $null，
# Count 变 1，把「没有进程」误判成「正在运行」。
$running = @(
    Get-Process -Name 'Cheers', 'Peerline.Server' -ErrorAction SilentlyContinue |
        Where-Object { $null -ne $_ }
)
if ($running.Count -gt 0) {
    throw ('Cheers 正在运行（PID {0}），请先关闭客户端窗口再重跑本脚本' -f
        (($running | ForEach-Object { $_.Id }) -join ', '))
}

if ($Rebuild) {
    Write-Step '构建 release 客户端（npx tauri build --no-bundle）'
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
        $env:PATH = "$cargoBin;$env:PATH"
    }
    Push-Location (Join-Path $RepoRoot 'client')
    try {
        & npx tauri build --no-bundle
        if ($LASTEXITCODE -ne 0) { throw "客户端构建失败，退出码 $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
}

foreach ($path in @($ClientSrc, $IconSrc)) {
    if (-not (Test-Path $path)) {
        throw ("缺少构建产物：{0}`n先跑一次 cd client && npx tauri build --no-bundle，或给本脚本加 -Rebuild" -f $path)
    }
}

# 图标副本按内容哈希命名。Windows 的图标缓存以「路径 + 索引」为键：同一个
# icon.ico 被覆盖后，缓存不会失效，桌面照旧显示旧图，清缓存时 iconcache_32/48.db
# 还常被 Shell 进程锁着删不掉。换文件名即换键，资源管理器必然重新读取。
$IconName = 'icon-' + (Get-FileHash -Path $IconSrc -Algorithm SHA256).Hash.Substring(0, 8).ToLowerInvariant() + '.ico'

Write-Step '发布服务端（dotnet publish -c Release）'
$dotnet = Resolve-Dotnet
if (Test-Path $ServerDest) {
    Remove-Item $ServerDest -Recurse -Force
}
New-Item -ItemType Directory -Path $ServerDest -Force | Out-Null
& $dotnet publish $ServerProj -c Release -o $ServerDest --nologo
if ($LASTEXITCODE -ne 0) { throw "服务端发布失败，退出码 $LASTEXITCODE" }

Write-Step "安装到 $Dest"
New-Item -ItemType Directory -Path $Dest -Force | Out-Null
Copy-Item -Path $ClientSrc -Destination (Join-Path $Dest 'Cheers.exe') -Force
Copy-Item -Path $IconSrc -Destination (Join-Path $Dest $IconName) -Force
Copy-Item -Path (Join-Path $LauncherDir 'launch.ps1') -Destination (Join-Path $Dest 'launch.ps1') -Force
Copy-Item -Path (Join-Path $LauncherDir 'launch.vbs') -Destination (Join-Path $Dest 'launch.vbs') -Force
Copy-Item -Path (Join-Path $LauncherDir 'stop.ps1') -Destination (Join-Path $Dest 'stop.ps1') -Force
Copy-Item -Path (Join-Path $LauncherDir 'stop.vbs') -Destination (Join-Path $Dest 'stop.vbs') -Force

# 快捷方式指向 wscript.exe + 参数，而不是直接指向 .vbs：不依赖 .vbs 的文件关联，
# 图标也能稳定取到 $IconName（直接指向脚本时资源管理器有时会回退成白纸图标）。
function Create-Shortcut {
    param([string]$Path, [string]$Arguments, [string]$Description)

    $shell = New-Object -ComObject WScript.Shell
    $lnk = $shell.CreateShortcut($Path)
    $lnk.TargetPath = Join-Path $env:SystemRoot 'System32\wscript.exe'
    $lnk.Arguments = $Arguments
    $lnk.WorkingDirectory = $Dest
    $lnk.IconLocation = (Join-Path $Dest $IconName) + ',0'
    $lnk.Description = $Description
    $lnk.WindowStyle = 1
    $lnk.Save()
}

if (-not $SkipDesktopShortcut) {
    Write-Step '重建桌面快捷方式'
    $desktop = [Environment]::GetFolderPath('Desktop')
    $vbs = Join-Path $Dest 'launch.vbs'

    Create-Shortcut -Path (Join-Path $desktop 'Cheers.lnk') `
        -Arguments ('"' + $vbs + '"') `
        -Description 'Cheers 点对点即时通信（再点一次图标 = 再开一个窗口）'

    # 早期版本额外放过一个「PeerLine 新窗口」图标；现在多开只需连点主图标，
    # 装过的机器上把它清掉，桌面上不留两个看起来一样的入口。
    $legacy = Join-Path $desktop 'PeerLine 新窗口.lnk'
    if (Test-Path $legacy) {
        Remove-Item -Path $legacy -Force -ErrorAction SilentlyContinue
        Write-Step '已移除旧的「PeerLine 新窗口」快捷方式'
    }

    # 改名前的「PeerLine.lnk」指向旧的安装目录，更新后不再生效，一并清掉。
    $legacyMain = Join-Path $desktop 'PeerLine.lnk'
    if (Test-Path $legacyMain) {
        Remove-Item -Path $legacyMain -Force -ErrorAction SilentlyContinue
        Write-Step '已移除改名前的「PeerLine」快捷方式'
    }

    Write-Step "快捷方式 $desktop\Cheers.lnk"
}

$clientSize = [math]::Round((Get-Item (Join-Path $Dest 'Cheers.exe')).Length / 1MB, 1)
$serverFiles = (Get-ChildItem $ServerDest -File -Recurse | Measure-Object).Count

Write-Host ''
Write-Host '安装完成。'
Write-Host ("  程序目录      {0}" -f $Dest)
Write-Host ("  客户端        Cheers.exe（{0} MB）" -f $clientSize)
Write-Host ("  服务端        server\（{0} 个文件，不含测试与源码）" -f $serverFiles)
Write-Host ("  启动器        launch.vbs -> launch.ps1（无窗口，自动拉起服务端）")
Write-Host ("  停止          stop.vbs -> stop.ps1（关客户端 + 停后台服务端）")
Write-Host ("  运行日志      {0}\launcher.log（启动过程）；server-9000.log（服务端自己写）" -f (Join-Path $env:LOCALAPPDATA 'PeerLineData'))
