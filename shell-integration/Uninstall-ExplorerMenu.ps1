<#
.SYNOPSIS
  Removes the BetterWinRAR Explorer associations/menu installed by
  Install-ExplorerMenu.ps1 (current user only, HKCU).
#>
$ErrorActionPreference = 'Continue'

$extensions = @(
    'zip','zipx','jar','apk','7z','tar','tgz','tbz2','txz',
    'gz','bz2','xz','zst','rar','iso','cab','wim','arj','lzh','deb','rpm','001'
)

foreach ($ext in $extensions) {
    $progId = "BetterWinRAR.$ext"
    $progKey = "HKCU:\Software\Classes\$progId"
    $extKey  = "HKCU:\Software\Classes\.$ext"
    # only clear the extension override if it still points at us
    $cur = (Get-ItemProperty -Path $extKey -ErrorAction SilentlyContinue).'(default)'
    if ($cur -eq $progId) { Remove-Item -Path $extKey -Recurse -Force -Confirm:$false -ErrorAction SilentlyContinue }
    Remove-Item -Path $progKey -Recurse -Force -Confirm:$false -ErrorAction SilentlyContinue
    foreach ($verb in @('BetterWinRAR.ExtractHere','BetterWinRAR.Open','BetterWinRAR.ExtractTo','BetterWinRAR.ExtractFiles')) {
        Remove-Item -Path "$extKey\shell\$verb" -Recurse -Force -Confirm:$false -ErrorAction SilentlyContinue
    }
}

Remove-Item 'HKCU:\Software\Classes\Applications\betterwinrar.exe' -Recurse -Force -Confirm:$false -ErrorAction SilentlyContinue
Remove-Item 'HKCU:\Software\Classes\BetterWinRAR' -Recurse -Force -Confirm:$false -ErrorAction SilentlyContinue
Remove-ItemProperty -Path 'HKCU:\Software\RegisteredApplications' -Name 'BetterWinRAR' -ErrorAction SilentlyContinue

# '*' must be treated literally - use the .NET registry API, not PowerShell wildcards
$cu = [Microsoft.Win32.Registry]::CurrentUser
$cu.DeleteSubKeyTree('Software\Classes\*\shell\BetterWinRAR.Compress', $false)
$cu.DeleteSubKeyTree('Software\Classes\*\shell\BetterWinRAR.CompressZip', $false)
$cu.DeleteSubKeyTree('Software\Classes\Directory\shell\BetterWinRAR.Compress', $false)
$cu.DeleteSubKeyTree('Software\Classes\Directory\shell\BetterWinRAR.CompressZip', $false)
$cu.DeleteSubKeyTree('Software\Classes\*\shell\BetterWinRAR.CompressEmail', $false)
$cu.DeleteSubKeyTree('Software\Classes\*\shell\BetterWinRAR.CompressZipEmail', $false)
$cu.DeleteSubKeyTree('Software\Classes\Directory\shell\BetterWinRAR.CompressEmail', $false)
$cu.DeleteSubKeyTree('Software\Classes\Directory\shell\BetterWinRAR.CompressZipEmail', $false)
$cu.Close()

Write-Host 'BetterWinRAR Explorer integration removed.'
