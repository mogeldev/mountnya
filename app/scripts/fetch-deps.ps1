# Downloads the bundled third-party installers (WinFsp + SSHFS-Win) into deps/.
# They are packed into the installer. Verifies the SHA256.
$ErrorActionPreference = "Stop"
$deps = Join-Path $PSScriptRoot "..\src-tauri\deps"
New-Item -ItemType Directory -Force -Path $deps | Out-Null

$files = @(
    @{
        Name = "winfsp.msi"
        Url  = "https://github.com/winfsp/winfsp/releases/download/v2.2/winfsp-2.2.26323.msi"
        Sha  = "36ce01f9eedbbe6842b7fb4bedc79d7d4f71983e8aceb6877b46a07b331c7e19"
    },
    @{
        Name = "sshfs-win.msi"
        Url  = "https://github.com/winfsp/sshfs-win/releases/download/v3.5.20357/sshfs-win-3.5.20357-x64.msi"
        Sha  = "1657e397f8dce1c2d2e3220007f9c9f882631882b9bec4608f7835e87dcd096c"
    }
)

foreach ($file in $files) {
    $dest = Join-Path $deps $file.Name
    if (Test-Path $dest) {
        $hash = (Get-FileHash $dest -Algorithm SHA256).Hash.ToLower()
        if ($hash -eq $file.Sha) { Write-Host "$($file.Name): present"; continue }
    }
    Write-Host "$($file.Name): downloading ..."
    Invoke-WebRequest -Uri $file.Url -OutFile $dest -UseBasicParsing
    $hash = (Get-FileHash $dest -Algorithm SHA256).Hash.ToLower()
    if ($hash -ne $file.Sha) {
        Remove-Item $dest -Force
        throw "SHA256 mismatch for $($file.Name)"
    }
    Write-Host "$($file.Name): ok"
}
