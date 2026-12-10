$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-release-security.ps1')

$script:assertions = 0
function Assert-Equal($Actual, $Expected, [string]$Label) {
    if ($Actual -ne $Expected) {
        throw "$Label expected '$Expected', got '$Actual'."
    }
    $script:assertions++
}
function Assert-Fails([scriptblock]$Action, [string]$Pattern) {
    $message = $null
    try { & $Action | Out-Null } catch { $message = $_.Exception.Message }
    if ($null -eq $message -or $message -notmatch $Pattern) {
        throw "Expected failure matching '$Pattern', got '$message'."
    }
    $script:assertions++
}

$fixturePath = 'D:\a\moondesk\moondesk\dist\moondesk-win32-x64.exe'
$cleanOutput = @('Scan starting...', 'Scan finished.', "Scanning $fixturePath found no threats.") -join [Environment]::NewLine
$cases = @(
    @{ name = 'completed clean scan'; code = 0; output = $cleanOutput; status = 'clean' }
    @{ name = 'observed exit-zero skipped scan'; code = 0; output = @('Scan starting...', 'Scan finished.', "Scanning $fixturePath was skipped.") -join [Environment]::NewLine; status = 'skipped' }
    @{ name = 'skip overrides a clean-looking result'; code = 0; output = @('Scanning another file was skipped.', $cleanOutput) -join [Environment]::NewLine; status = 'skipped' }
    @{ name = 'unremediated detection'; code = 2; output = @('Scan starting...', 'Threat detected.', 'Scan finished.') -join [Environment]::NewLine; status = 'failed' }
    @{ name = 'scanner error'; code = 2; output = 'CmdTool: Failed with hr = 0x80070005'; status = 'failed' }
    @{ name = 'nonzero overrides clean text'; code = 1; output = $cleanOutput; status = 'failed' }
    @{ name = 'empty output'; code = 0; output = ''; status = 'incomplete' }
    @{ name = 'no completion'; code = 0; output = 'Scan starting...'; status = 'incomplete' }
    @{ name = 'no file result'; code = 0; output = @('Scan starting...', 'Scan finished.') -join [Environment]::NewLine; status = 'incomplete' }
    @{ name = 'different artifact'; code = 0; output = $cleanOutput.Replace($fixturePath, 'D:\synthetic-other.exe'); status = 'incomplete' }
    @{ name = 'unrecognized completion'; code = 0; output = 'Everything looks good'; status = 'incomplete' }
    @{ name = 'trailing error'; code = 0; output = @($cleanOutput, 'CmdTool: Failed') -join [Environment]::NewLine; status = 'incomplete' }
)
foreach ($case in $cases) {
    $result = Get-WindowsDefenderScanResult -ExitCode $case.code -Output $case.output -BinaryPath $fixturePath
    Assert-Equal $result.status $case.status $case.name
}

# All native/AV entry points are replaced before exercising the artifact runner.
# These mocks never read or change the machine's Defender configuration.
$script:scanExitCode = 0
$script:scanHook = $null
$script:scanCalls = 0
function Invoke-WindowsDefender {
    param([string[]]$ScanArguments)
    $script:scanCalls++
    $script:receivedArguments = $ScanArguments
    if ($script:scanHook) { & $script:scanHook }
    [pscustomobject]@{ exitCode = $script:scanExitCode; output = $script:scanOutput }
}
function Get-AuthenticodeSignature {
    param([string]$LiteralPath)
    [pscustomobject]@{ Status = 'NotSigned'; SignerCertificate = $null }
}
function Get-MpComputerStatus {
    [pscustomobject]@{
        AMEngineVersion = 'test-engine'
        AMProductVersion = 'test-product'
        AntivirusSignatureVersion = 'test-signatures'
        AntivirusSignatureLastUpdated = '2026-01-01T00:00:00Z'
    }
}

$testRoot = Join-Path $PSScriptRoot ("windows-security-test-" + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $testRoot
$binary = Join-Path $testRoot 'owned [scan] fixture.exe'
$reportPath = Join-Path $testRoot 'security.json'
$candidate = 'a' * 40
$oldSummary = $env:GITHUB_STEP_SUMMARY
$env:GITHUB_STEP_SUMMARY = Join-Path $testRoot 'summary.md'
try {
    [IO.File]::WriteAllText($binary, 'synthetic artifact; never executed')
    $beforeHash = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    $script:scanOutput = @('Scan starting...', 'Scan finished.', "Scanning $binary found no threats.") -join [Environment]::NewLine
    Invoke-WindowsReleaseSecurity -BinaryPath $binary -CandidateSha $candidate -ReportPath $reportPath | Out-Null
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    Assert-Equal $report.asset 'owned [scan] fixture.exe' 'asset identity'
    Assert-Equal $report.candidateSha $candidate 'candidate identity'
    Assert-Equal $report.sha256 $beforeHash 'pre-scan hash'
    Assert-Equal $report.size (Get-Item -LiteralPath $binary).Length 'artifact size'
    Assert-Equal $report.authenticodeStatus 'NotSigned' 'unsigned artifact metadata'
    Assert-Equal $report.signerSubject $null 'unsigned signer'
    Assert-Equal $report.defender.signatureVersion 'test-signatures' 'Defender metadata'
    Assert-Equal $report.scan.postScanSha256 $beforeHash 'post-scan hash'
    Assert-Equal $report.scan.verified $true 'verified result'
    Assert-Equal ($script:receivedArguments -join '|') "-Scan|-ScanType|3|-File|$binary|-DisableRemediation" 'single-file nonremediating scan arguments'

    $script:scanOutput = @('Scan starting...', 'Scan finished.', "Scanning $binary was skipped.") -join [Environment]::NewLine
    Assert-Fails { Invoke-WindowsReleaseSecurity -BinaryPath $binary -CandidateSha $candidate -ReportPath $reportPath } 'skipped'
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    Assert-Equal $report.scan.verified $false 'skipped report cannot claim verification'
    Assert-Equal $report.scan.status 'skipped' 'retained skipped outcome'
    Assert-Equal $report.scan.exitCode 0 'retained skipped exit code'

    $script:scanExitCode = 2
    $script:scanOutput = 'Threat detected; remediation disabled.'
    Assert-Fails { Invoke-WindowsReleaseSecurity -BinaryPath $binary -CandidateSha $candidate -ReportPath $reportPath } 'exit code 2'
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    Assert-Equal $report.scan.verified $false 'detection report cannot claim verification'
    Assert-Equal $report.scan.output $script:scanOutput 'retained scanner evidence'

    $script:scanExitCode = 0
    $script:scanOutput = @('Scan starting...', 'Scan finished.', "Scanning $binary found no threats.") -join [Environment]::NewLine
    $script:scanHook = { [IO.File]::WriteAllText($binary, 'changed during synthetic scan') }
    Assert-Fails { Invoke-WindowsReleaseSecurity -BinaryPath $binary -CandidateSha $candidate -ReportPath $reportPath } 'changed during'
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    Assert-Equal $report.sha256 $beforeHash 'changed artifact keeps original hash'
    Assert-Equal $report.scan.verified $false 'changed artifact cannot claim verification'
    Assert-Equal ($report.scan.postScanSha256 -eq $report.sha256) $false 'changed bytes recorded'

    $script:scanHook = { Remove-Item -LiteralPath $binary }
    Assert-Fails { Invoke-WindowsReleaseSecurity -BinaryPath $binary -CandidateSha $candidate -ReportPath $reportPath } 'disappeared'
    $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
    Assert-Equal $report.scan.verified $false 'removed artifact cannot claim verification'
    Assert-Equal $script:scanCalls 5 'only mocked scans were invoked'
} finally {
    $env:GITHUB_STEP_SUMMARY = $oldSummary
    Remove-Item -LiteralPath $testRoot -Recurse -Force
}
Write-Host "Windows release security: $script:assertions assertions passed (mocked scans only)."
