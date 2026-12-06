[CmdletBinding()]
param([string]$IsccPath = 'ISCC.exe')

$ErrorActionPreference = 'Stop'
$testId = [guid]::NewGuid().ToString('N')
$testRoot = Join-Path ([IO.Path]::GetTempPath()) "weftleaf-path-test-$testId"
$registryKey = "Software\WeftleafInstallerTest\$testId"
New-Item -ItemType Directory -Path $testRoot | Out-Null

try {
    $source = Get-Content -LiteralPath (Join-Path $PSScriptRoot '../packaging/windows/weftleaf.iss') -Raw
    $code = [regex]::Match($source, '(?s)\[Code\](.*?)procedure StopInstalledDaemon').Groups[1].Value
    if (-not $code) { throw 'Installer PATH functions were not found' }
    # Run the production functions against an isolated HKCU key.
    $locationPattern = '(?s)procedure GetEnvRegistryLocation\(var RootKey: Integer; var SubKey: string\);.*?(?=function PathContainsEntry)'
    if ([regex]::Matches($code, $locationPattern).Count -ne 1) {
        throw 'Expected exactly one environment registry location procedure'
    }
    $testLocation = @'
procedure GetEnvRegistryLocation(var RootKey: Integer; var SubKey: string);
begin
  RootKey := HKEY_CURRENT_USER;
  SubKey := TestEnvKey;
end;

'@
    $code = [regex]::Replace($code, $locationPattern, $testLocation)
    if ([regex]::Matches($code, [regex]::Escape('Software\Weftleaf\Installer\PathEntries')).Count -ne 1) {
        throw 'Expected exactly one installer PATH ownership key'
    }
    $code = $code.Replace('Software\Weftleaf\Installer\PathEntries', "$registryKey\Ownership")

    $checks = @'
procedure CheckPath(const Expected: string);
var
  Actual: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, TestEnvKey, 'Path', Actual) then
    RaiseException('Test PATH is missing');
  if Actual <> Expected then
    RaiseException('PATH mismatch: expected [' + Expected + '], got [' + Actual + ']');
end;

procedure CheckRemoval(const Original, Expected: string);
begin
  RegWriteExpandStringValue(HKEY_CURRENT_USER, TestEnvKey, 'Path', Original);
  RegWriteStringValue(HKEY_CURRENT_USER, PathOwnershipKey, NormalizePathToken(TestDir), TestDir);
  RemoveDirFromPath(TestDir);
  CheckPath(Expected);
  if RegValueExists(HKEY_CURRENT_USER, PathOwnershipKey, NormalizePathToken(TestDir)) then
    RaiseException('Ownership survived removal');
end;

function InitializeSetup(): Boolean;
begin
  Result := False;
  try
    // Existing user entry, with add-to-PATH selected, then without selecting it.
    RegWriteExpandStringValue(HKEY_CURRENT_USER, TestEnvKey, 'Path', ';' + TestDir + ';;C:\other;');
    AddDirToPath(TestDir);
    if RegValueExists(HKEY_CURRENT_USER, PathOwnershipKey, NormalizePathToken(TestDir)) then
      RaiseException('Claimed a pre-existing PATH entry');
    RemoveDirFromPath(TestDir);
    CheckPath(';' + TestDir + ';;C:\other;');
    RemoveDirFromPath(TestDir);
    CheckPath(';' + TestDir + ';;C:\other;');

    // Fresh addition and upgrade both retain ownership until uninstall.
    RegWriteExpandStringValue(HKEY_CURRENT_USER, TestEnvKey, 'Path', 'C:\other;');
    AddDirToPath(TestDir);
    CheckPath('C:\other;;' + TestDir);
    AddDirToPath(TestDir);
    RemoveDirFromPath(TestDir);
    CheckPath('C:\other;');

    CheckRemoval(TestDir, '');
    CheckRemoval(TestDir + ';;C:\other;', ';C:\other;');
    CheckRemoval(';' + TestDir + ';;C:\other;' + TestDir + ';;', ';' + TestDir + ';;C:\other;;');
    CheckRemoval('C:\other;;  c:\weftleaf-test\  ;tail;', 'C:\other;;tail;');
    CheckRemoval('C:\other;;', 'C:\other;;');
    SaveStringToFile(ExpandConstant('{src}\passed'), 'ok', False);
  except
    Log(GetExceptionMessage);
  end;
end;
'@
    $header = @"
[Setup]
AppName=Weftleaf PATH regression
AppVersion=1.0
DefaultDirName={tmp}
CreateAppDir=no
Uninstallable=no
PrivilegesRequired=lowest
OutputDir=$testRoot
OutputBaseFilename=path-test
[Code]
const
  TestEnvKey = '$registryKey\Environment';
  TestDir = 'C:\Weftleaf-test';
"@
    $scriptPath = Join-Path $testRoot 'path-test.iss'
    Set-Content -LiteralPath $scriptPath -Value ($header + "`n" + $code + "`n" + $checks) -Encoding utf8BOM
    & $IsccPath /Q $scriptPath
    if ($LASTEXITCODE -ne 0) { throw 'PATH regression harness compilation failed' }
    $logPath = Join-Path $testRoot 'test.log'
    $process = Start-Process -FilePath (Join-Path $testRoot 'path-test.exe') -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', "/LOG=`"$logPath`"") -WindowStyle Hidden -PassThru -Wait
    if (-not (Test-Path -LiteralPath (Join-Path $testRoot 'passed'))) {
        Get-Content -LiteralPath $logPath
        throw "PATH regression harness failed with exit code $($process.ExitCode)"
    }
    Write-Host 'Installer PATH regression checks passed'
} finally {
    if (Test-Path -LiteralPath "HKCU:\$registryKey") {
        Remove-Item -LiteralPath "HKCU:\$registryKey" -Recurse -Force
    }
    $resolvedRoot = [IO.Path]::GetFullPath($testRoot)
    if ($resolvedRoot -ne (Join-Path ([IO.Path]::GetTempPath()) "weftleaf-path-test-$testId")) {
        throw 'Unexpected test cleanup path'
    }
    Remove-Item -LiteralPath $resolvedRoot -Recurse -Force
}
