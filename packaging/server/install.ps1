param(
    [string]$PublicUrl = "http://127.0.0.1:8787",
    [string]$VaultName = "Notes",
    [int]$Port = 8787
)

$ErrorActionPreference = "Stop"
Push-Location $PSScriptRoot
try {
    if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
        throw "Docker is not installed or not in PATH."
    }

    New-Item -ItemType Directory -Path ".\data" -Force | Out-Null
    $env:WEFTLEAF_PUBLIC_URL = $PublicUrl
    $env:WEFTLEAF_BIND_PORT = "$Port"

    docker compose up -d --build

    Write-Host "Waiting for weftleaf-server /healthz ..."
    $ready = $false
    for ($i = 0; $i -lt 30; $i++) {
        try {
            $resp = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/healthz" -TimeoutSec 2
            if ($resp.status -eq "ok") {
                $ready = $true
                break
            }
        } catch {
            Start-Sleep -Seconds 1
        }
    }
    if (-not $ready) {
        throw "weftleaf-server did not become healthy in time. Run 'docker compose logs' to inspect."
    }

    Write-Host ""
    Write-Host "Generating initial one-time pairing code & QR for vault '$VaultName':"
    docker exec weftleaf-server weftleaf-server pair `
        --vault $VaultName `
        --create-if-missing `
        --ttl 10m `
        --public-url $PublicUrl `
        --qr
} finally {
    Pop-Location
}
