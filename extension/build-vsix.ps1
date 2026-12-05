# Builds assets\notiq-editor.vsix from this folder without vsce or npm.
# Windows PowerShell 5.1 compatible. Uses ZipArchive so entry names keep forward slashes
# (Compress-Archive on 5.1 writes backslashes, which VS Code rejects).
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression

$ext = $PSScriptRoot
$out = Join-Path (Split-Path -Parent $ext) 'assets\notiq-editor.vsix'
New-Item -ItemType Directory -Force (Split-Path -Parent $out) | Out-Null

$pkg = Get-Content -Raw -Encoding UTF8 (Join-Path $ext 'package.json') | ConvertFrom-Json
function Get-XmlText($s) { [System.Security.SecurityElement]::Escape([string]$s) }

# LICENSE has no file extension, so it gets an Override; every other part matches a Default.
$contentTypes = @'
<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension=".json" ContentType="application/json" />
  <Default Extension=".js" ContentType="application/javascript" />
  <Default Extension=".vsixmanifest" ContentType="text/xml" />
  <Override PartName="/extension/LICENSE" ContentType="text/plain" />
</Types>
'@

$manifest = @"
<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Identity Language="en-US" Id="$(Get-XmlText $pkg.name)" Version="$(Get-XmlText $pkg.version)" Publisher="$(Get-XmlText $pkg.publisher)" />
    <DisplayName>$(Get-XmlText $pkg.displayName)</DisplayName>
    <Description xml:space="preserve">$(Get-XmlText $pkg.description)</Description>
    <Categories>$(Get-XmlText ($pkg.categories -join ','))</Categories>
    <GalleryFlags>Public</GalleryFlags>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="$(Get-XmlText $pkg.engines.vscode)" />
    </Properties>
    <License>extension/LICENSE</License>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code" />
  </Installation>
  <Dependencies />
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.License" Path="extension/LICENSE" Addressable="true" />
  </Assets>
</PackageManifest>
"@

$utf8 = New-Object System.Text.UTF8Encoding($false)
$entries = [ordered]@{
  '[Content_Types].xml'    = $utf8.GetBytes($contentTypes)
  'extension.vsixmanifest' = $utf8.GetBytes($manifest)
  'extension/package.json' = [System.IO.File]::ReadAllBytes((Join-Path $ext 'package.json'))
  'extension/extension.js' = [System.IO.File]::ReadAllBytes((Join-Path $ext 'extension.js'))
  'extension/LICENSE'      = [System.IO.File]::ReadAllBytes((Join-Path $ext 'LICENSE'))
}

$file = [System.IO.File]::Open($out, [System.IO.FileMode]::Create)
try {
  $zip = New-Object System.IO.Compression.ZipArchive($file, [System.IO.Compression.ZipArchiveMode]::Create)
  try {
    foreach ($name in $entries.Keys) {
      $stream = $zip.CreateEntry($name, [System.IO.Compression.CompressionLevel]::Optimal).Open()
      try { $stream.Write($entries[$name], 0, $entries[$name].Length) } finally { $stream.Dispose() }
    }
  } finally { $zip.Dispose() }
} finally { $file.Dispose() }

Write-Host "Built $out"
