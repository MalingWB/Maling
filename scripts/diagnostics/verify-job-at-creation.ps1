param([string]$Dependencies = (Join-Path $PSScriptRoot '..\..\target\debug\deps'))
& (Join-Path $PSScriptRoot 'verify-managed-process.ps1') -Dependencies $Dependencies -JobAtCreation
