# bucket-drop をインストールする（ビルド → コピー → ログオン時の自動起動を登録）。
#
#   pwsh -File scripts\install.ps1              インストール（上書き更新にも使える）
#   pwsh -File scripts\install.ps1 -NoAutoStart 自動起動を登録しない
#   pwsh -File scripts\install.ps1 -Uninstall   自動起動の登録と exe を消す（設定とログは残す）
#
# 管理者権限は要らない。exe は %LOCALAPPDATA%\Programs\bucket-drop\ に置く。

param(
    [switch]$NoAutoStart,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'

$TaskName   = 'bucket-drop'
$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\bucket-drop'
$Exe        = Join-Path $InstallDir 'bucket-drop.exe'
$RepoRoot   = Split-Path -Parent $PSScriptRoot

function Stop-BucketDrop {
    # 動いていると exe を上書きできないので止める（このパスの exe だけ）
    Get-Process bucket-drop -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $Exe } |
        Stop-Process -Force
}

if ($Uninstall) {
    Stop-BucketDrop
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
    }
    if (Test-Path $InstallDir) { Remove-Item -Recurse -Force $InstallDir }
    Write-Host "アンインストールしました。設定とログは $env:APPDATA\bucket-drop に残っています。"
    return
}

# 1. ビルド
Push-Location $RepoRoot
try {
    cargo build --release -p uploader-tray
    if ($LASTEXITCODE -ne 0) { throw 'ビルドに失敗しました' }
} finally {
    Pop-Location
}

# 2. コピー
Stop-BucketDrop
New-Item -ItemType Directory -Force $InstallDir | Out-Null
Copy-Item (Join-Path $RepoRoot 'target\release\bucket-drop.exe') $Exe -Force
Write-Host "コピーしました: $Exe"

# 3. ログオン時に起動するタスクを登録する
#    「ユーザーがログオンしているときのみ実行」（Interactive）にする。
#    そうしないとユーザーのセッションの外で動き、トレイも通知も出ない。
if (-not $NoAutoStart) {
    $user      = "$env:USERDOMAIN\$env:USERNAME"
    $action    = New-ScheduledTaskAction -Execute $Exe
    $trigger   = New-ScheduledTaskTrigger -AtLogOn -User $user
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
    $settings  = New-ScheduledTaskSettingsSet `
        -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit ([TimeSpan]::Zero) `
        -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
        -Principal $principal -Settings $settings -Force | Out-Null
    Write-Host "ログオン時の自動起動を登録しました（タスク名: $TaskName）"
}

Write-Host ''
Write-Host "起動するには: Start-ScheduledTask -TaskName $TaskName  （または $Exe を直接実行）"
Write-Host "初回の起動で $env:APPDATA\bucket-drop\config.toml のひな形が作られます。書き換えてから起動し直してください。"
