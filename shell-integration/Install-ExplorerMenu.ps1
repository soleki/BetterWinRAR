<#
.SYNOPSIS
  Installs BetterWinRAR file associations and the classic Explorer
  right-click menu for the current Windows user (HKCU, no admin needed).

.DESCRIPTION
  * .zip .7z .rar .tar .gz ... open with BetterWinRAR.exe
  * Right-click an archive:  "Open with BetterWinRAR", "Extract here (BetterWinRAR)",
    "Extract to a folder (BetterWinRAR)", "Extract files... (BetterWinRAR)"
  * Right-click any file/folder: "Add to archive... (BetterWinRAR)" (GUI dialog),
    "Compress to ZIP (BetterWinRAR)" (creates <name>.zip next to the selection,
    the ZIP equivalent of WinRAR's Add to "<name>.rar"), and the email variants
    "Compress and email... (BetterWinRAR)" / "Compress to ZIP and email
    (BetterWinRAR)" (compress, then compose mail with the archive attached)
  * Registers BetterWinRAR in Windows "Default apps" / Open-with pickers.
    NOTE: labels like Add to "telegram.rar" with the selection's name, and the
    "...and email" verbs, come from WinRAR's shell-extension DLL; static
    registry verbs cannot generate per-selection text, so ours are fixed labels.

  On Windows 11 these classic verbs appear under "Show more options".
  (The modern Win11 menu requires an MSIX-packaged COM extension - see
  README "Roadmap".)

.PARAMETER ExePath
  Full path to betterwinrar.exe. Defaults to ..\dist\betterwinrar.exe,
  then ..\betterwinrar.exe, then target\release\betterwinrar.exe in a
  dev tree. (Or skip the script entirely: in BetterWinRAR, go to
  Settings -> Explorer integration -> Install.)
#>
param([string]$ExePath)

$ErrorActionPreference = 'Stop'

if (-not $ExePath) {
    $candidates = @(
        (Join-Path $PSScriptRoot '..\dist\betterwinrar.exe'),
        (Join-Path $PSScriptRoot '..\betterwinrar.exe'),
        (Join-Path $PSScriptRoot 'betterwinrar.exe'),
        (Join-Path $PSScriptRoot '..\dist\BetterWinRAR-new.exe'),
        (Join-Path $PSScriptRoot '..\target\release\betterwinrar.exe')
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) { $ExePath = (Resolve-Path $c).Path; break }
    }
}
if (-not $ExePath -or -not (Test-Path $ExePath)) {
    throw "betterwinrar.exe not found. Re-run with -ExePath C:\path\to\betterwinrar.exe"
}
$ExePath = (Resolve-Path $ExePath).Path
Write-Host "Installing for: $ExePath"

$extensions = @(
    'zip','zipx','jar','apk',          # ZIP family (pure Rust)
    '7z',                              # 7z (pure Rust)
    'tar','tgz','tbz2','txz',          # TAR family (pure Rust)
    'gz','bz2','xz','zst',             # single streams (pure Rust)
    'rar','iso','cab','wim','arj','lzh','deb','rpm','001'  # via 7-Zip engine
)

function Set-RegValue($path, $name, $value) {
    # NOTE: New-Item -Force on an existing registry key clears its values
    # in some PowerShell versions, so only create when missing.
    if (-not (Test-Path $path)) { New-Item -Path $path -Force | Out-Null }
    if ($name) { Set-ItemProperty -Path $path -Name $name -Value $value }
    else { Set-Item -Path $path -Value $value }
}

foreach ($ext in $extensions) {
    $progId = "BetterWinRAR.$ext"
    $progKey = "HKCU:\Software\Classes\$progId"
    Set-RegValue $progKey $null "Archive ($ext) - BetterWinRAR"
    Set-RegValue "$progKey\DefaultIcon" $null "$ExePath,0"
    Set-RegValue "$progKey\shell\open\command" $null "`"$ExePath`" `"%1`""
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractHere" 'MUIVerb' 'Extract here (BetterWinRAR)'
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractHere" 'Icon' "$ExePath,0"
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractHere\command" $null "`"$ExePath`" --extract-here `"%1`""
    Set-RegValue "$progKey\shell\BetterWinRAR.Open" 'MUIVerb' 'Open with BetterWinRAR'
    Set-RegValue "$progKey\shell\BetterWinRAR.Open" 'Icon' "$ExePath,0"
    Set-RegValue "$progKey\shell\BetterWinRAR.Open\command" $null "`"$ExePath`" `"%1`""
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractTo" 'MUIVerb' 'Extract to a folder (BetterWinRAR)'
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractTo" 'Icon' "$ExePath,0"
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractTo\command" $null "`"$ExePath`" --extract-to-folder `"%1`""
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractFiles" 'MUIVerb' 'Extract files... (BetterWinRAR)'
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractFiles" 'Icon' "$ExePath,0"
    Set-RegValue "$progKey\shell\BetterWinRAR.ExtractFiles\command" $null "`"$ExePath`" --extract-dialog `"%1`""

    Set-RegValue "HKCU:\Software\Classes\.$ext" $null $progId

    # Per-extension verbs as well: Explorer merges these even when another
    # app (e.g. WinRAR) is still the default handler for the extension.
    $extKey = "HKCU:\Software\Classes\.$ext"
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractHere" 'MUIVerb' 'Extract here (BetterWinRAR)'
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractHere" 'Icon' "$ExePath,0"
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractHere\command" $null "`"$ExePath`" --extract-here `"%1`""
    Set-RegValue "$extKey\shell\BetterWinRAR.Open" 'MUIVerb' 'Open with BetterWinRAR'
    Set-RegValue "$extKey\shell\BetterWinRAR.Open" 'Icon' "$ExePath,0"
    Set-RegValue "$extKey\shell\BetterWinRAR.Open\command" $null "`"$ExePath`" `"%1`""
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractTo" 'MUIVerb' 'Extract to a folder (BetterWinRAR)'
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractTo" 'Icon' "$ExePath,0"
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractTo\command" $null "`"$ExePath`" --extract-to-folder `"%1`""
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractFiles" 'MUIVerb' 'Extract files... (BetterWinRAR)'
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractFiles" 'Icon' "$ExePath,0"
    Set-RegValue "$extKey\shell\BetterWinRAR.ExtractFiles\command" $null "`"$ExePath`" --extract-dialog `"%1`""
}

# Register in Windows "Default apps" and Open-with pickers (capabilities).
# Windows still protects the final UserChoice with a hash, so if another app
# stays default, pick BetterWinRAR once in Settings > Apps > Default apps.
$appKey = 'HKCU:\Software\Classes\Applications\betterwinrar.exe'
Set-RegValue $appKey $null 'BetterWinRAR'
foreach ($ext in $extensions) {
    Set-RegValue "$appKey\SupportedTypes" ".$ext" ''
}
$capKey = 'HKCU:\Software\Classes\BetterWinRAR\Capabilities'
Set-RegValue $capKey 'ApplicationName' 'BetterWinRAR'
Set-RegValue $capKey 'ApplicationDescription' 'Fast, free archive manager - extracts ZIP, 7z, TAR, RAR and more'
foreach ($ext in $extensions) {
    Set-RegValue "$capKey\FileAssociations" ".$ext" "BetterWinRAR.$ext"
}
New-Item -Path 'HKCU:\Software\RegisteredApplications' -Force | Out-Null
Set-ItemProperty -Path 'HKCU:\Software\RegisteredApplications' -Name 'BetterWinRAR' -Value 'Software\Classes\BetterWinRAR\Capabilities'

# Right-click verbs for any file and any folder:
#   Add to archive... (BetterWinRAR)  -> GUI create dialog for the selection
#   Compress to ZIP (BetterWinRAR)    -> creates <name>.zip next to the selection
# ('*' must be treated literally as a key name, hence the .NET registry API)
$cu = [Microsoft.Win32.Registry]::CurrentUser
$fileVerbs = @(
    @('Software\Classes\*\shell\BetterWinRAR.Compress', 'Add to archive... (BetterWinRAR)', ''),
    @('Software\Classes\*\shell\BetterWinRAR.CompressZip', 'Compress to ZIP (BetterWinRAR)', ' --compress-zip-here'),
    @('Software\Classes\Directory\shell\BetterWinRAR.Compress', 'Add to archive... (BetterWinRAR)', ''),
    @('Software\Classes\Directory\shell\BetterWinRAR.CompressZip', 'Compress to ZIP (BetterWinRAR)', ' --compress-zip-here'),
    @('Software\Classes\*\shell\BetterWinRAR.CompressEmail', 'Compress and email... (BetterWinRAR)', ' --compress-email-here'),
    @('Software\Classes\*\shell\BetterWinRAR.CompressZipEmail', 'Compress to ZIP and email (BetterWinRAR)', ' --compress-zip-email-here'),
    @('Software\Classes\Directory\shell\BetterWinRAR.CompressEmail', 'Compress and email... (BetterWinRAR)', ' --compress-email-here'),
    @('Software\Classes\Directory\shell\BetterWinRAR.CompressZipEmail', 'Compress to ZIP and email (BetterWinRAR)', ' --compress-zip-email-here')
)
foreach ($verb in $fileVerbs) {
    $sub, $label, $suffix = $verb[0], $verb[1], $verb[2]
    $k = $cu.CreateSubKey($sub)
    $k.SetValue('MUIVerb', $label)
    $k.SetValue('Icon', "$ExePath,0")
    $k.Close()
    $kc = $cu.CreateSubKey("$sub\command")
    $kc.SetValue('', "`"$ExePath`"$suffix `"%1`"")
    $kc.Close()
}
$cu.Close()

Write-Host ''
Write-Host 'Done. Right-click any archive (Windows 11: "Show more options").'
Write-Host 'To remove: .\Uninstall-ExplorerMenu.ps1'
