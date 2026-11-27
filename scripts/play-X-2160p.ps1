# Series X, rendering at 2160p (then the title's own upscaler).
#   scripts\play-X-2160p.ps1 -Exe <path of your own copy's executable> [other play-nvidia.ps1 switches, e.g. -Quality]
$global:LASTEXITCODE = 1   # stays 1 if play-nvidia.ps1 cannot start (an unknown or repeated switch)
& "$PSScriptRoot\play-nvidia.ps1" -SeriesX -Resolution 2160 @args
exit $global:LASTEXITCODE
