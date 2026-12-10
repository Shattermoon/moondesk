[CmdletBinding()]
param(
    [string]$BinaryPath,
    [string]$CandidateSha,
    [string]$ReportPath = 'windows-release-security.json'
)

function Get-WindowsDefenderScanResult {
    param(
        [int]$ExitCode,
        [AllowEmptyString()][string]$Output,
        [string]$BinaryPath
    )

    $lines = @($Output -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    $reason = $null
    $status = 'clean'
    if ($ExitCode -ne 0) {
        $status = 'failed'
        $reason = "Microsoft Defender returned exit code $ExitCode."
    } elseif ($Output -match '(?i)\bskipp(?:ed|ing)\b') {
        $status = 'skipped'
        $reason = 'Microsoft Defender skipped the artifact scan.'
    } else {
        $start = [Array]::IndexOf($lines, 'Scan starting...')
        $finish = [Array]::IndexOf($lines, 'Scan finished.')
        $clean = [Array]::IndexOf($lines, "Scanning $BinaryPath found no threats.")
        if ($start -lt 0 -or $finish -le $start -or $clean -le $finish -or $clean -ne ($lines.Count - 1)) {
            $status = 'incomplete'
            $reason = 'Microsoft Defender did not report a recognized completed clean scan of this artifact.'
        }
    }
    [pscustomobject]@{ status = $status; exitCode = $ExitCode; output = $Output; error = $reason }
}

function Invoke-WindowsDefender {
    param([string[]]$ScanArguments)

    $ErrorActionPreference = 'Stop'
    $defender = Join-Path $env:ProgramFiles 'Windows Defender\MpCmdRun.exe'
    if (-not (Test-Path -LiteralPath $defender -PathType Leaf)) {
        throw "Microsoft Defender command-line scanner was not found at $defender"
    }
    # Handle native failures ourselves so their output and exit code reach the report.
    $PSNativeCommandUseErrorActionPreference = $false
    $output = @(& $defender @ScanArguments 2>&1)
    $exitCode = $LASTEXITCODE
    [pscustomobject]@{
        exitCode = $exitCode
        output = ($output | ForEach-Object { $_.ToString() }) -join [Environment]::NewLine
    }
}

function Invoke-WindowsReleaseSecurity {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$BinaryPath,
        [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$CandidateSha,
        [Parameter(Mandatory)][string]$ReportPath
    )

    $ErrorActionPreference = 'Stop'
    $binary = (Resolve-Path -LiteralPath $BinaryPath).Path
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw 'The Windows release candidate must be a regular file.'
    }
    if ([IO.Path]::GetFullPath($ReportPath) -eq $binary) {
        throw 'The security report must not overwrite the Windows release candidate.'
    }
    $sha256 = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    $authenticode = Get-AuthenticodeSignature -LiteralPath $binary
    $defenderStatus = $null
    if (Get-Command Get-MpComputerStatus -ErrorAction SilentlyContinue) {
        $status = Get-MpComputerStatus
        $defenderStatus = [ordered]@{
            engineVersion = $status.AMEngineVersion
            productVersion = $status.AMProductVersion
            signatureVersion = $status.AntivirusSignatureVersion
            signatureLastUpdated = $status.AntivirusSignatureLastUpdated
        }
    }

    # For a custom scan, -DisableRemediation ignores file exclusions and reports
    # detections without modifying the artifact; unremediated detections/errors exit 2.
    # https://learn.microsoft.com/en-us/defender-endpoint/command-line-arguments-microsoft-defender-antivirus
    $scanArguments = @('-Scan', '-ScanType', '3', '-File', $binary, '-DisableRemediation')
    $report = [ordered]@{
        asset = Split-Path -Leaf $binary
        candidateSha = $CandidateSha
        sha256 = $sha256
        size = (Get-Item -LiteralPath $binary).Length
        authenticodeStatus = [string]$authenticode.Status
        signerSubject = $authenticode.SignerCertificate.Subject
        defender = $defenderStatus
        scan = [ordered]@{
            arguments = $scanArguments
            status = 'not_started'
            exitCode = $null
            output = ''
            error = $null
            postScanSha256 = $null
            verified = $false
        }
    }

    try {
        $native = Invoke-WindowsDefender -ScanArguments $scanArguments
        Write-Host $native.output
        $result = Get-WindowsDefenderScanResult -ExitCode $native.exitCode -Output $native.output -BinaryPath $binary
        foreach ($key in @('status', 'exitCode', 'output', 'error')) {
            $report.scan[$key] = $result.$key
        }
        if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
            throw 'The Windows release candidate disappeared during the Defender gate.'
        }
        $report.scan.postScanSha256 = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($report.scan.postScanSha256 -ne $sha256) {
            throw "The Windows release candidate changed during the Defender gate: $sha256 -> $($report.scan.postScanSha256)"
        }
        if ($result.status -ne 'clean') {
            throw $result.error
        }
        $report.scan.verified = $true
    } catch {
        $report.scan.error = $_.Exception.Message
        throw
    } finally {
        $report | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $ReportPath -Encoding utf8
        if ($env:GITHUB_STEP_SUMMARY) {
            @(
                '### Windows release candidate security gate'
                "- SHA-256: $sha256"
                "- Authenticode: $($authenticode.Status)"
                "- Scan result: $($report.scan.status)"
                "- Verified scan and unchanged artifact: $($report.scan.verified)"
            ) | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY
            if ($defenderStatus) {
                "- Defender signatures: $($defenderStatus.signatureVersion)" | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY
            }
        }
    }
    $report
}

# Dot-sourcing loads the pure validator and runner for deterministic mocked tests.
if ($MyInvocation.InvocationName -ne '.') {
    Invoke-WindowsReleaseSecurity -BinaryPath $BinaryPath -CandidateSha $CandidateSha -ReportPath $ReportPath | Out-Null
}
