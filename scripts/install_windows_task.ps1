# Lmemory daily timer on Windows: one scheduled task, 09:10 local time, runs the native Lmemory binary.
# Usage (PowerShell, as yourself - no admin needed):
#   $env:LMEMORY_VAULT = "D:\Notes\Memory"; .\scripts\install_windows_task.ps1   (OBSIDIAN_VAULT also works)
#   .\scripts\install_windows_task.ps1 -Uninstall
# Output goes to %LOCALAPPDATA%\dsh-lmemory\daily.log. The vault is never touched by this script.
param(
    [switch]$Uninstall,
    [string]$Vault = $(if ($env:LMEMORY_VAULT) { $env:LMEMORY_VAULT } else { $env:OBSIDIAN_VAULT }),
    [string]$Engine = $(if ($env:LMEMORY_RUST_BIN) { $env:LMEMORY_RUST_BIN } else { Join-Path $HOME ".local\bin\lmemory.exe" }),
    [string]$At = "09:10"
)
$ErrorActionPreference = "Stop"
$TaskName = "Lmemory daily evolution"

if ($Uninstall) {
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Output "timer removed: $TaskName"
    } else {
        Write-Output "no timer named: $TaskName"
    }
    exit 0
}

if (-not $Vault) {
    Write-Output "timer not registered: set LMEMORY_VAULT to YOUR memory folder (or pass -Vault), then re-run."
    exit 1
}
if (-not (Test-Path -LiteralPath $Engine -PathType Leaf)) { throw "Native lmemory.exe not found at $Engine" }
$Engine = (Resolve-Path -LiteralPath $Engine).Path
if (-not ((& $Engine --help) -match 'daily-evolution')) { throw "Unsupported Lmemory binary" }
$LogDir = Join-Path $env:LOCALAPPDATA "dsh-lmemory"
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$Log = Join-Path $LogDir "daily.log"
$State = if ($env:LMEMORY_STATE_DIR) { $env:LMEMORY_STATE_DIR } else { Join-Path $HOME ".local\state\lmemory" }
$Arg = '--vault "{0}" --state-dir "{1}" daily-evolution --task-log "{2}"' -f (Resolve-Path -LiteralPath $Vault).Path, $State, $Log
$Action = New-ScheduledTaskAction -Execute $Engine -Argument $Arg -WorkingDirectory (Split-Path -Parent $Engine)
$Trigger = New-ScheduledTaskTrigger -Daily -At $At
$Settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Hours 4)
Register-ScheduledTask -TaskName $TaskName -Action $Action -Trigger $Trigger -Settings $Settings -Force | Out-Null
Write-Output "self-evolution timer registered: $TaskName at $At vault=$Vault"
Write-Output "log: $Log"
Write-Output "undo: .\scripts\install_windows_task.ps1 -Uninstall"
