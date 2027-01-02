<#
.SYNOPSIS
Fait le paquet d'une release : dist\psobench-win64.zip, son empreinte et ses notes.

.DESCRIPTION
Compile psobench, le pose avec le compilateur de shaders de Microsoft qu'il charge et les licences
de ce compilateur, essaie le tout depuis un autre dossier, puis écrit dans dist\ :

  psobench-win64.zip   psobench.exe, dxcompiler.dll, dxil.dll, README.md, licenses\DXC-LICENSE-*.txt
  SHA256SUMS.txt       l'empreinte du zip
  notes.md             la section de CHANGELOG.md qui porte la version de Cargo.toml

C'est ce que le workflow « Publication » lance sur un tag, et ce qui se lance à la main pour voir
le paquet avant de poser le tag. Rien n'est téléchargé ni publié ici.

.PARAMETER Dxc
Le dossier du DirectX Shader Compiler, tel que l'archive de Microsoft s'extrait : les deux DLL dans
bin\x64, les trois licences à sa racine. Par défaut tools\dxc, comme pour les tests.

.PARAMETER Tag
Le tag de la release, s'il y en a un. Il doit être « v » suivi de la version de Cargo.toml.

.PARAMETER Adapter
La carte sur laquelle le paquet est essayé : numéro ou partie du nom, comme pour « psobench run ».
Par défaut le rendu logiciel de Microsoft, présent sur toute machine Windows.

.EXAMPLE
.\scripts\package.ps1
#>
[CmdletBinding()]
param(
    [string]$Dxc,
    [string]$Tag,
    [string]$Adapter = 'Basic Render'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
if (-not $Dxc) { $Dxc = Join-Path $repo 'tools\dxc' }
$Dxc = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Dxc)
$dist = Join-Path $repo 'dist'
$zipName = 'psobench-win64.zip'
$utf8 = New-Object System.Text.UTF8Encoding $false

# Un programme qui écrit sur sa sortie d'erreur n'a pas échoué pour autant : cargo y met tout ce
# qu'il dit. Seul le code de sortie compte.
function Invoke-Tool {
    param([Parameter(Mandatory)][string]$What, [Parameter(Mandatory)][scriptblock]$Command)
    $ErrorActionPreference = 'Continue'
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What a échoué (code $LASTEXITCODE)." }
}

# cargo lit .cargo\config.toml à partir du dossier courant : tout se lance depuis le dépôt.
Push-Location -LiteralPath $repo
try {
    $meta = Invoke-Tool 'cargo metadata' { cargo metadata --no-deps --format-version 1 } | ConvertFrom-Json
    $version = @($meta.packages | Where-Object { $_.name -eq 'psobench' })[0].version
    if ($Tag -and $Tag -ne "v$version") {
        throw "Le tag $Tag n'est pas celui de la version de Cargo.toml : v$version."
    }

    # Les notes : de « ## 0.2.0 » au titre de même rang qui suit.
    $lines = @(Get-Content -LiteralPath (Join-Path $repo 'CHANGELOG.md') -Encoding UTF8)
    $title = '^## \[?v?' + [regex]::Escape($version) + '\]?(\s|$)'
    $first = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match $title) { $first = $i; break }
    }
    if ($first -lt 0) { throw "CHANGELOG.md n'a pas de section « ## $version »." }
    $last = $lines.Count
    for ($i = $first + 1; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^## ') { $last = $i; break }
    }
    $notes = if ($last -gt $first + 1) { ($lines[($first + 1)..($last - 1)] -join "`n").Trim() } else { '' }
    if (-not $notes) { throw "La section « ## $version » de CHANGELOG.md est vide." }

    Invoke-Tool 'cargo build' { cargo build --release --locked }
    $exe = Join-Path $meta.target_directory 'release\psobench.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "cargo n'a pas écrit $exe." }
}
finally {
    Pop-Location
}

# Le paquet se suffit : le programme démarre sur un Windows où rien d'autre n'est installé. Il ne
# doit donc pas attendre les DLL de Visual C++, qui ne viennent pas avec Windows (la chaîne MSVC
# les demande, sauf avec « crt-static » : voir .cargo\config.toml).
$bytes = [IO.File]::ReadAllBytes($exe)
$ascii = [Text.Encoding]::ASCII.GetString($bytes)
$runtime = @([regex]::Matches($ascii, '(?i)\b(vcruntime\d+(_\d+)?|msvcp\d+|api-ms-win-crt-[a-z0-9-]+)\.dll') |
    ForEach-Object { $_.Value.ToLowerInvariant() } | Sort-Object -Unique)
if ($runtime.Count -gt 0) {
    throw "psobench.exe attend des DLL qui ne viennent pas avec Windows : $($runtime -join ', ')."
}

# Chaque nom du paquet, et le fichier dont il est fait.
$files = [ordered]@{
    'psobench.exe'   = $exe
    'dxcompiler.dll' = Join-Path $Dxc 'bin\x64\dxcompiler.dll'
    'dxil.dll'       = Join-Path $Dxc 'bin\x64\dxil.dll'
    'README.md'      = Join-Path $repo 'README.md'
}
# Les licences du compilateur accompagnent ses deux DLL. (L'archive de Microsoft en écrit une LICENCE.)
foreach ($name in 'LLVM', 'MS', 'MIT') {
    $found = "LICENSE-$name.txt", "LICENCE-$name.txt" |
        Where-Object { Test-Path -LiteralPath (Join-Path $Dxc $_) -PathType Leaf } |
        Select-Object -First 1
    if (-not $found) { $found = "LICENSE-$name.txt" }
    $files["licenses/DXC-LICENSE-$name.txt"] = Join-Path $Dxc $found
}
foreach ($name in $files.Keys) {
    $path = $files[$name]
    if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
        throw "Il manque $path. -Dxc désigne le dossier où l'archive du DirectX Shader Compiler a été extraite (par défaut tools\dxc)."
    }
}

# Un dossier à part, hors du dépôt : ni tools\dxc ni le dossier courant ne viennent au secours
# d'un paquet auquel il manquerait quelque chose.
$id = 'psobench-paquet-' + [guid]::NewGuid().ToString('N')
$scratch = Join-Path ([IO.Path]::GetTempPath()) $id
$stage = Join-Path $scratch 'paquet'
$trial = Join-Path $scratch 'essai'
$kept = @{}
try {
    foreach ($name in $files.Keys) {
        $destination = Join-Path $stage $name.Replace('/', '\')
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $destination) | Out-Null
        Copy-Item -LiteralPath $files[$name] -Destination $destination
    }
    New-Item -ItemType Directory -Force -Path $trial | Out-Null

    # L'essai : les exemples du dépôt, par le programme du paquet, avec le compilateur du paquet.
    foreach ($variable in 'PSOBENCH_DXC', 'PSOBENCH_SIMULATE') {
        $kept[$variable] = [Environment]::GetEnvironmentVariable($variable)
        [Environment]::SetEnvironmentVariable($variable, $null)
    }
    # (psobench écrit en UTF-8 : ce qu'il dit est lu de même, pour être redit tel quel.)
    $console = [Console]::OutputEncoding
    Push-Location -LiteralPath $trial
    try {
        try { [Console]::OutputEncoding = $utf8 } catch { }
        $program = Join-Path $stage 'psobench.exe'
        $shaders = Join-Path $repo 'shaders'
        $said = @(& { $ErrorActionPreference = 'Continue'; & $program run $shaders --adapter $Adapter --out out })
        $code = $LASTEXITCODE
    }
    finally {
        Pop-Location
        try { [Console]::OutputEncoding = $console } catch { }
    }
    $said | ForEach-Object { Write-Host "  $_" }
    if ($code -ne 0) { throw "L'essai du paquet a échoué (code $code) : voir ci-dessus." }
    $compiler = @($said | Where-Object { $_ -match '^dxc\s' })
    if ($compiler.Count -eq 0 -or -not $compiler[0].Contains("$id\paquet\dxcompiler.dll")) {
        throw "L'essai n'a pas chargé le compilateur du paquet : $($compiler -join ' ')"
    }
    $report = Get-Content -LiteralPath (Join-Path $trial 'out\rapport.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    $created = @($report.results | Where-Object { $_.status -eq 'ok' }).Count
    if ($report.version -ne $version) { throw "Le programme du paquet se dit en version $($report.version), pas $version." }
    if ($created -eq 0) { throw "L'essai n'a créé aucun pipeline sur « $($report.adapter) »." }

    # Le zip, fait des fichiers essayés, dans l'ordre de la liste et sous les noms de la liste.
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $zip = Join-Path $dist $zipName
    foreach ($old in $zip, (Join-Path $dist 'SHA256SUMS.txt'), (Join-Path $dist 'notes.md')) {
        if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Force }
    }
    $archive = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in $files.Keys) {
            $source = Join-Path $stage $name.Replace('/', '\')
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $source, $name, [IO.Compression.CompressionLevel]::Optimal)
        }
    }
    finally {
        $archive.Dispose()
    }
}
finally {
    foreach ($variable in $kept.Keys) { [Environment]::SetEnvironmentVariable($variable, $kept[$variable]) }
    if (Test-Path -LiteralPath $scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
}

$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), "$hash  $zipName`n", $utf8)
[IO.File]::WriteAllText((Join-Path $dist 'notes.md'), "$notes`n", $utf8)

Write-Host ''
Write-Host "psobench $version : $zip"
Write-Host ("  {0:N1} Mo, {1} fichiers, SHA-256 {2}" -f ((Get-Item -LiteralPath $zip).Length / 1MB), $files.Count, $hash)
Write-Host "  Essai sur « $($report.adapter) » : $created pipeline(s) créé(s) sur $(@($report.results).Count), dxc $($report.dxc)"
foreach ($name in $files.Keys) { Write-Host "  $name" }
