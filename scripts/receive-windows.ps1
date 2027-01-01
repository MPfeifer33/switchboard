# Run in a Windows terminal. Stop with Ctrl+C. Restart with the same cursor.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][guid]$Session,
    [string]$Room = 'game-jam',
    [string]$Thread = 'playtest',
    [ValidateRange(1,65535)][int]$Port = 7373,
    [ValidateRange(1,6)][int]$Limit = 6,
    [string]$Cursor = "$env:LOCALAPPDATA\Switchboard\playtest.json",
    [string]$Binary = 'switchboard.exe'
)
$ErrorActionPreference = 'Stop'
$hub = "http://127.0.0.1:$Port"
$desktop = Get-AppxPackage OpenAI.Codex | Select-Object -First 1
$codex = Join-Path $desktop.InstallLocation 'app\resources\codex.exe'
$adapter = Join-Path $PSScriptRoot '..\adapters\wake.mjs'
$node = (Get-Command node.exe -CommandType Application).Source
if (-not (Test-Path -LiteralPath $adapter) -or -not (Test-Path -LiteralPath $codex)) {
    throw 'Missing adapter or Codex Desktop executable'
}
$helpText = & $codex queue --help
if ($LASTEXITCODE -ne 0 -or -not ($helpText -match '--resume')) {
    throw 'Desktop CLI needs queue --resume'
}
# Preflight the upgraded hub before spending any attempts.
$query = 'room_id=' + [uri]::EscapeDataString($Room) + '&thread_id=' + [uri]::EscapeDataString($Thread)
$null = Invoke-RestMethod -Uri "$hub/tasks/lifecycle?$query" -TimeoutSec 5 -MaximumRedirection 0
$oldServer = $env:SWITCHBOARD_SERVER
$oldCodex = $env:SWITCHBOARD_CODEX_BIN
try {
    $env:SWITCHBOARD_SERVER = $hub
    $env:SWITCHBOARD_CODEX_BIN = $codex
    $wakeArgs = @('--server', $hub, 'wake', $Room, '--thread', $Thread, '--for', 'agent.codex.windows',
                  '--advertise', '--cursor', $Cursor, '--attempt-limit', "$Limit", '--report-delivered',
                  '--', $node, $adapter, 'codex-notify', "$Session")
    & $Binary @wakeArgs
    if ($LASTEXITCODE -ne 0) { throw 'Receiver stopped. Inspect the cursor and Desktop session before retrying.' }
} finally {
    $env:SWITCHBOARD_SERVER = $oldServer
    $env:SWITCHBOARD_CODEX_BIN = $oldCodex
}
