$ErrorActionPreference = 'Stop'
$name = $env:SCP_PIPE_TASK
if ($env:SCP_PIPE_REMOVE -eq 'yes') {
    $task = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
    if ($task) {
        if ($task.State -eq 'Running') {
            Stop-ScheduledTask -TaskName $name
        }
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
    }
    exit 0
}

$principal = New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\LOCAL SERVICE' -LogonType ServiceAccount -RequiredPrivilege SeImpersonatePrivilege,SeChangeNotifyPrivilege
$action = New-ScheduledTaskAction -Execute $env:SCP_PIPE_IMAGE -Argument ([string][char]34 + $env:SCP_PIPE_JOB + [char]34)
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Seconds 60)
Register-ScheduledTask -TaskName $name -Principal $principal -Action $action -Settings $settings | Out-Null
try {
    Start-ScheduledTask -TaskName $name
    do {
        Start-Sleep -Milliseconds 100
        $task = Get-ScheduledTask -TaskName $name
        $info = Get-ScheduledTaskInfo -TaskName $name
    } until ($task.State -eq 'Ready' -and $info.LastRunTime.Year -gt 2000 -and $info.LastTaskResult -ne 267009)
    if ($info.LastTaskResult -ne 0) {
        throw ('Task result ' + $info.LastTaskResult)
    }
} finally {
    Unregister-ScheduledTask -TaskName $name -Confirm:$false
}
