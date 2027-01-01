using namespace System.Diagnostics
using namespace System.Runtime.InteropServices
using namespace System.Security.Principal
using namespace System.Text
using namespace System.Threading.Tasks

$ErrorActionPreference = 'Stop'
$bin = Join-Path $env:ProgramData 'scp-bin'

function New-Password {
  $password = [Security.SecureString]::new()
  $random = [Security.Cryptography.RandomNumberGenerator]::GetBytes(24)
  foreach ($char in ('Aa1!' + [Convert]::ToHexString($random)).ToCharArray()) {
    $password.AppendChar($char)
  }
  $password.MakeReadOnly()
  return $password
}

function Initialize-Accounts {
  foreach ($name in 'scp-a', 'scp-b') {
    $password = New-Password
    try {
      $user = New-LocalUser -Name $name -Password $password
    } finally {
      $password.Dispose()
    }
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user
  }

  if ((Get-Service seclogon).StartType -eq 'Disabled') {
    Set-Service seclogon -StartupType Manual
  }
  Start-Service seclogon

  $null = New-Item -ItemType Directory -Path $bin
  Copy-Item -LiteralPath (Get-Command bun.exe).Source -Destination "$bin\bun.exe"
  $reports = New-Item -ItemType Directory -Path "$env:RUNNER_TEMP\windows-ts"
  icacls.exe $reports.FullName /grant "$env:COMPUTERNAME\scp-a:(OI)(CI)M"
  if ($LASTEXITCODE -ne 0) { throw "icacls exited with $LASTEXITCODE" }
}

function Get-TokenValue($token, $kind) {
  $size = 0
  $null = [Scp.Token]::GetTokenInformation($token, $kind, [IntPtr]::Zero, 0, [ref]$size)
  if ($size -le 0) { throw [ComponentModel.Win32Exception]::new([Marshal]::GetLastWin32Error()) }
  $data = [Marshal]::AllocHGlobal($size)
  try {
    if (![Scp.Token]::GetTokenInformation($token, $kind, $data, $size, [ref]$size)) {
      throw [ComponentModel.Win32Exception]::new([Marshal]::GetLastWin32Error())
    }
    switch ($kind) {
      20 { return [Marshal]::ReadInt32($data) -ne 0 }
      25 {
        $label = [SecurityIdentifier]::new([Marshal]::ReadIntPtr($data))
        return [int]$label.Value.Split('-')[-1]
      }
      2 {
        # Read all SID_AND_ATTRIBUTES entries, including deny-only groups.
        $count = [Marshal]::ReadInt32($data)
        for ($i = 0; $i -lt $count; $i++) {
          $sid = [Marshal]::ReadIntPtr($data, (1 + 2 * $i) * [IntPtr]::Size)
          if ([SecurityIdentifier]::new($sid).Value -eq 'S-1-5-32-544') { return $true }
        }
        return $false
      }
    }
  } finally {
    [Marshal]::FreeHGlobal($data)
  }
}

function Get-Identity {
  Add-Type -Namespace Scp -Name Token -MemberDefinition @'
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr data, int length, out int size);
'@
  $identity = [WindowsIdentity]::GetCurrent()
  try {
    return @{
      account = $identity.Name.Split('\')[-1]
      sid = $identity.User.Value
      integrity = Get-TokenValue $identity.Token 25
      elevated = Get-TokenValue $identity.Token 20
      administrator = Get-TokenValue $identity.Token 2
      temp = [IO.Path]::GetTempPath()
    }
  } finally {
    $identity.Dispose()
  }
}

function Invoke-AsUser($name, $job) {
  $process = [Process]::new()
  $start = $process.StartInfo
  $start.FileName = "$PSHOME\pwsh.exe"
  $start.UserName = $name
  $start.Domain = $env:COMPUTERNAME
  $start.LoadUserProfile = $true
  $start.UseShellExecute = $false
  $start.CreateNoWindow = $true
  $start.RedirectStandardInput = $true
  $start.StandardInputEncoding = [Encoding]::ASCII
  $start.RedirectStandardOutput = $true
  $start.RedirectStandardError = $true
  $start.WorkingDirectory = $PWD.ProviderPath
  foreach ($arg in '-NoProfile', '-NonInteractive', '-File', $PSCommandPath, 'child') {
    $start.ArgumentList.Add($arg)
  }
  $jobFile = $null
  $output = $null
  $started = $false
  try {
    if ($job) {
      $jobFile = Join-Path $bin "$([guid]::NewGuid()).json"
      [IO.File]::WriteAllText($jobFile, (ConvertTo-Json -Compress -InputObject $job))
      $start.ArgumentList.Add($jobFile)
      $output = [Console]::OpenStandardOutput()
    } else {
      $output = [IO.MemoryStream]::new()
    }

    $start.Password = New-Password
    try {
      Set-LocalUser -Name $name -Password $start.Password
      $started = $process.Start()
    } catch [ComponentModel.Win32Exception] {
      $errorInfo = $_.Exception.GetBaseException()
      throw "Cannot start $name (Win32 $($errorInfo.NativeErrorCode)): $($errorInfo.Message)"
    } finally {
      $start.Password.Dispose()
    }
    if (!$started) { throw "Cannot start $name" }
    $copies = [Task[]]@(
      $process.StandardOutput.BaseStream.CopyToAsync($output)
      $process.StandardError.BaseStream.CopyToAsync([Console]::OpenStandardError())
    )
    $process.StandardInput.Close()
    while (!$process.WaitForExit(250)) {}
    if (![Task]::WaitAll($copies, 5000)) {
      Write-Warning "Timed out draining $name output, a descendant may still hold the pipe"
      foreach ($copy in $copies) {
        if ($copy.IsFaulted) { throw $copy.Exception }
      }
    }
    $code = $process.ExitCode
    if ($null -eq $code) { throw "Missing exit code for $name" }
    if ($job) { return $code }
    if ($code -ne 0) { throw "Identity probe for $name exited with $code" }
    return ConvertFrom-Json -InputObject ([Encoding]::UTF8.GetString($output.ToArray()))
  } finally {
    if ($started -and !$process.HasExited) {
      try {
        [Process]::EnterDebugMode()
      } catch {
        Write-Warning "Cannot enable debug privilege: $_"
      }
      try {
        $process.Kill($true)
      } catch {
        Write-Warning "Cannot stop $name process tree: $_"
      }
    }
    if ($jobFile) { [IO.File]::Delete($jobFile) }
    $process.Dispose()
    if ($output) { $output.Dispose() }
  }
}

switch ($args[0]) {
  'setup' {
    Initialize-Accounts
  }
  'check' {
    $identities = @{
      runner = Get-Identity
      a = Invoke-AsUser 'scp-a'
      b = Invoke-AsUser 'scp-b'
    }
    $identities | ConvertTo-Json -Compress | bun "$PSScriptRoot\windows-identity.ts"
    if ($null -eq $LASTEXITCODE) { throw 'Missing exit code for identity check' }
    exit $LASTEXITCODE
  }
  'run' {
    if ($args[1] -notin 'a', 'b' -or !$args[2]) { throw 'Expected run <a|b> <command> [args...]' }
    $paths = $env:PATH -split ';' | Where-Object {
      $entry = $_.Trim().Trim('"').Replace('/', '\')
      $entry -and $entry -ne $env:USERPROFILE -and !$entry.StartsWith("$env:USERPROFILE\", [StringComparison]::OrdinalIgnoreCase)
    }
    $job = @{
      command = $args[2]
      arguments = [string[]]@($args | Select-Object -Skip 3)
      location = $PWD.ProviderPath
      path = (@($bin) + $paths) -join ';'
      ci = $env:CI
    }
    exit (Invoke-AsUser "scp-$($args[1])" $job)
  }
  'child' {
    if ($args.Count -eq 1) {
      Get-Identity | ConvertTo-Json -Compress
      exit 0
    }
    $job = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($args[1]))
    $env:PATH = $job.path
    if ($null -ne $job.ci) { $env:CI = $job.ci }
    Set-Location -LiteralPath $job.location
    $commandArgs = [string[]]($job.arguments ?? @())
    & $job.command @commandArgs
    if ($null -eq $LASTEXITCODE) { throw 'Missing command exit code' }
    exit $LASTEXITCODE
  }
  default { throw 'Expected setup, check or run' }
}
