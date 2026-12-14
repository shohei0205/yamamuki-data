param([Parameter(Mandatory)][string]$Database, [string]$DataTimestamp, [ValidateSet("surface","terrain")][string]$Kind = "surface")

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$scripts = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts'
$datasetName = if ($Kind -eq 'terrain') { 'gsi_dem' } else { 'esa_worldcover' }
$releasePrefix = if ($Kind -eq 'terrain') { 'gsi-terrain' } else { 'esa-worldcover' }
$minZoom = if ($Kind -eq 'terrain') { 6 } else { 5 }
$layerIds = if ($Kind -eq 'terrain') { @('terrain') } else { @('forest','hillshade','water') }
. (Join-Path $scripts 'release_config.ps1')
$config = Read-SurfaceReleaseConfig $datasetName 'all' $Kind
$variants = @($config) + @($config.splitPackages)
$assetCount = 2 * $variants.Count + 3
$testRoot = Join-Path ([IO.Path]::GetTempPath()) ('surface-publish-test-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $testRoot | Out-Null
$inputDir = Join-Path $testRoot 'input'
$commit = '1' * 40
$repo = 'shohei0205/yamamuki-data'
$state = @{ draft = $true; prerelease = $false; body = '<!-- yamamuki-data:temporary-draft:v1 -->'; assets = @{}; nextId = 1; uploaded = @(); failUpload = $true; created = $false; started = $false; tagCommit = $null; hiddenVerifications = 0 }
$previousEnv = @{}
foreach ($key in @('GITHUB_REPOSITORY', 'GITHUB_REF', 'GITHUB_STEP_SUMMARY', 'GITHUB_RUN_ID', 'GITHUB_RUN_ATTEMPT')) {
    $previousEnv[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}

function Add-TestAsset([IO.FileInfo]$File) {
    $name = $File.Name
    $state.assets[$name] = @{
        id = $state.nextId++
        name = $name
        size = $File.Length
        digest = 'sha256:' + (Get-FileHash -LiteralPath $File.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        state = 'uploaded'
    }
}

function git {
    if ($args[0] -eq 'ls-remote') { return }
    throw "未定義のgit呼び出しです: $args"
}

function gh {
    if ($args[0] -eq 'api') {
        if ($args[1] -like "*/actions/workflows/publish-$Kind.yml") { return 'active' }
        if ($args[1] -like '*/commits/*') { return $commit }
        if ($args[1] -eq '--paginate' -and !$state.created) { return '[[]]' }
        if ($args[1] -eq '--paginate') {
            return '[[{"id":42,"tag_name":"' + $tag + '"}]]'
        }
        if ($args[1] -like '*/git/matching-refs/tags/*') {
            if (!$state.tagCommit) { return '[]' }
            return '[{"ref":"refs/tags/' + $tag + '","object":{"type":"commit","sha":"' + $state.tagCommit + '"}}]'
        }
        if ($args[1] -eq '--method' -and $args[2] -eq 'POST') { throw 'Draft時点のタグ作成は禁止です。' }
        if ($args[1] -eq '--method') {
            if ($args[2] -ne 'PATCH' -or $state.assets.Count -ne $assetCount) { throw '不完全なReleaseを公開しようとしました。' }
            $patch = Get-Content -LiteralPath $args[5] -Raw | ConvertFrom-Json -AsHashtable
            if ($state.draft -and ($patch.tag_name -cne $tag -or $patch.target_commitish -cne $commit)) {
                throw 'Draft更新時に予定タグ名または対象SHAを省略しました。'
            }
            if ($patch.ContainsKey('draft') -and !$patch.draft -and $state.draft) {
                if ($patch.target_commitish -cne $commit) { throw '試用公開時の対象SHAが固定されていません。' }
                $state.tagCommit = $commit
            }
            foreach ($key in @('draft','prerelease','body','name')) {
                if ($patch.Contains($key)) { $state[$key] = $patch[$key] }
            }
            return @{id=42;draft=$state.draft;prerelease=$state.prerelease;body=$state.body;name=$state.name;created_at="2026-11-12T00:00:00Z";tag_name=$tag;html_url="https://github.com/$repo/releases/tag/$tag"} | ConvertTo-Json -Compress
        }
        return @{id=42;draft=$state.draft;prerelease=$state.prerelease;body=$state.body;name=$state.name;created_at="2026-11-12T00:00:00Z";tag_name=$tag;target_commitish=$commit;assets=@($state.assets.Values);html_url="https://github.com/$repo/releases/tag/$tag"} |
            ConvertTo-Json -Compress -Depth 4
    }
    if ($args[0] -eq 'release' -and $args[1] -eq 'create') {
        $notes = $args[[array]::IndexOf($args, '--notes') + 1]
        if (!$notes.Contains('<!-- yamamuki-data:temporary-draft:v1 -->') -or
            $args -notcontains '--draft' -or $args -contains '--verify-tag' -or
            $state.tagCommit) { throw '受け渡しDraftの設定が不正です。' }
        $state.name = $args[[array]::IndexOf($args, '--title') + 1]
        if (!$state.name.StartsWith("[draft] $releasePrefix-")) { throw 'Draft名が不正です。' }
        $state.created = $true
        $state.body = $notes
        return
    }
    if ($args[0] -eq 'workflow' -and $args[1] -eq 'run') {
        if (!$state.created -or $args[2] -cne "publish-$Kind.yml" -or
            $args[[array]::IndexOf($args, '--ref') + 1] -cne 'main') { throw '加工Actionの起動が不正です。' }
        if ($args.Count -ne 9 -or $args[7] -cne '-f' -or $args[8] -notlike "target=$releasePrefix-*") { throw '加工Actionの入力が不正です。' }
        $state.started = $true
        return
    }
    if ($args[0] -eq 'release' -and $args[1] -eq 'download') {
        $dir = [array]::IndexOf($args, '--dir')
        for ($i = 0; $i -lt $args.Count; $i++) {
            if ($args[$i] -ne '--pattern') { continue }
            $source = Join-Path $inputDir $args[$i + 1]
            $output = [array]::IndexOf($args, '--output')
            $destination = if ($output -ge 0) { $args[$output + 1] } else { $args[$dir + 1] }
            Copy-Item -LiteralPath $source -Destination $destination
            if ($output -ge 0 -and [IO.Path]::GetFileName($destination).StartsWith('.verify-', [StringComparison]::Ordinal)) {
                # WindowsでもLinuxのドットファイルと同じ隠し属性で検査する。
                if ($IsWindows) { [IO.File]::SetAttributes($destination, [IO.FileAttributes]::Hidden) }
                $state.hiddenVerifications++
            }
        }
        return
    }
    if ($args[0] -eq 'release' -and $args[1] -eq 'upload') {
        if (!$state.draft) { throw '公開済みReleaseへの添付です。' }
        $file = Get-Item -LiteralPath $args[3]
        if ($state.failUpload -and $state.uploaded.Count -eq 2) { throw 'テスト用の転送エラー' }
        Copy-Item -LiteralPath $file.FullName -Destination $inputDir -Force
        Add-TestAsset $file
        $state.uploaded += $file.Name
        return
    }
    throw "未定義のgh呼び出しです: $args"
}

$testSource = $null
try {
    if ($Kind -eq 'terrain') {
        # 加工Actionによる識別子確定後の状態をRustで用意する。元の全国SQLiteは変更しない。
        $suffix = if ($IsWindows) { '.exe' } else { '' }
        # クリーンなCIでも、識別子の変更より先に共通CLIを用意する。
        $surfaceManifest = Join-Path (Split-Path $PSScriptRoot -Parent) 'Cargo.toml'
        $surfaceTarget = Join-Path (Split-Path $PSScriptRoot -Parent) 'target'
        & cargo build --locked --release --manifest-path $surfaceManifest --target-dir $surfaceTarget --bin surface-tool
        $identityTool = Join-Path (Split-Path $PSScriptRoot -Parent) "target/release/surface-tool$suffix"
        $testSource = Join-Path $testRoot 'source-with-release-identifier.sqlite3'
        & $identityTool set-data-version $Database $testSource '20261112T000000Z-12345-1'
        $Database = $testSource
    }
    $sourceHash = (Get-FileHash -LiteralPath $Database).Hash
    $timestamp = @{}
    if ($DataTimestamp) { $timestamp.DataTimestamp = $DataTimestamp }
    $env:GITHUB_RUN_ID = '12345'
    $env:GITHUB_RUN_ATTEMPT = '1'
    & (Join-Path $scripts 'prepare_release.ps1') -Kind $Kind -Dataset $datasetName -Database $Database -OutputDirectory $inputDir -TargetCommit $commit -ProcessDraft @timestamp
    if ((Get-FileHash -LiteralPath $Database).Hash -cne $sourceHash) { throw '入力原本が変更されました。' }
    if ($state.tagCommit) { throw 'Draft作成時にGitタグが作られました。' }
    if (!$state.created -or !$state.started) { throw '受け渡しDraftまたは加工Actionが作成されませんでした。' }
    Get-ChildItem -LiteralPath $inputDir -File | ForEach-Object { Add-TestAsset $_ }
    $manifest = Get-Content -LiteralPath (Join-Path $inputDir $config.manifestName) -Raw | ConvertFrom-Json
    if ($Kind -eq 'surface') {
        $surfaceLayers = @($manifest.surface_layers | ForEach-Object { "$($_.id):$($_.role)" })
        if (($surfaceLayers -join ',') -cne 'forest:mask,hillshade:hillshade,water:mask') {
            throw '単一SQLiteのmanifestの地表レイヤーまたは描画順が不正です。'
        }
    } elseif ($manifest.PSObject.Properties['surface_layers']) {
        throw '地形のmanifestに地表レイヤーが含まれています。'
    }
    $suffix = if ($IsWindows) { ".exe" } else { "" }
    $tool = Join-Path (Split-Path $PSScriptRoot -Parent) "target/release/surface-tool$suffix"
    $tag = "$releasePrefix-$($manifest.version)"
    $env:GITHUB_REPOSITORY = $repo
    $env:GITHUB_REF = 'refs/heads/main'
    $env:GITHUB_STEP_SUMMARY = Join-Path $testRoot 'summary.md'
    $publish = @{
        Kind = $Kind; Dataset = $datasetName; Tag = $tag; Sha256 = $manifest.sha256; TargetCommit = $commit
    }
    try {
        & (Join-Path $scripts 'publish_release.ps1') @publish
        throw '転送失敗を検出できませんでした。'
    } catch {
        if ($_.Exception.Message -ne 'テスト用の転送エラー') { throw }
    }
    if (!$state.draft -or $state.assets.Count -ne 5) { throw '途中失敗時に下書きが保持されませんでした。' }
    # 正常なSQLiteは再利用し、壊れたmanifestだけを差し替える。
    $z9Manifest = Join-Path $inputDir "$releasePrefix-z9.manifest.json"
    Set-Content -LiteralPath $z9Manifest -Value '{}' -Encoding utf8NoBOM
    Add-TestAsset (Get-Item -LiteralPath $z9Manifest)
    $state.assets["$releasePrefix-z9.sqlite3"].digest = $null
    $state.failUpload = $false
    $state.uploaded = @()
    & (Join-Path $scripts 'publish_release.ps1') @publish
    if (!$state.draft -or $state.prerelease -or $state.assets.Count -ne $assetCount -or $state.uploaded.Count -ne ($assetCount - 4) -or
        $state.uploaded -notcontains "$releasePrefix-z9.manifest.json" -or
        $state.uploaded -contains "$releasePrefix-z9.sqlite3") {
        throw '再実行時の添付・公開結果が不正です。'
    }
    if ($state.body.Contains('共通Actionで試用公開できます') -or
        !$state.body.Contains('## 配布ファイル') -or !$state.body.Contains('## 出典')) {
        throw '配布向け説明に置き換わっていません。'
    }
    $stem = [IO.Path]::GetFileNameWithoutExtension($config.fileName)
    $archive = "$stem.range.bin"
    $index = "$stem.range.manifest.json"
    $range = Get-Content -LiteralPath (Join-Path $inputDir $index) -Raw | ConvertFrom-Json
    if ($range.schemaFormat -cne 'yamamuki-manifest' -or $range.schemaVersion -ne 6 -or
        $range.dataSchemaFormat -cne "yamamuki-$Kind-range" -or $range.dataSchemaVersion -ne 1 -or
        $range.fileName -cne $archive -or $range.sizeBytes -ne $range.uncompressedSizeBytes -or
        $range.sizeBytes -ne $state.assets[$archive].size -or
        $range.name -cne $manifest.name -or $range.dataTimestamp -ne $manifest.dataTimestamp -or
        (ConvertTo-Json $range.metadata -Depth 32 -Compress) -cne (ConvertTo-Json $manifest.metadata -Depth 32 -Compress) -or
        $range.downloadUrl -cne "https://github.com/$repo/releases/download/$tag/$archive" -or
        $range.version -cne $manifest.version -or $null -ne $range.rangeSectionGroups -or
        $range.rangeIndex.encoding -cne 'gzip' -or $range.rangeIndex.sizeBytes -le 0 -or
        ($range.rangeIndex.offset + $range.rangeIndex.sizeBytes + 16) -ne $range.sizeBytes -or
        $range.rangeIndex.sha256 -cnotmatch '^[0-9a-f]{64}$' -or
        $range.sha256 -cne $state.assets[$archive].digest.Substring(7) -or
        !$state.body.Contains($index) -or !$state.body.Contains($archive)) {
        throw '範囲配布の添付または配布本文が不正です。'
    }
    if ($Kind -eq 'surface' -and
        (ConvertTo-Json -InputObject $range.surface_layers -Depth 8 -Compress) -cne
        (ConvertTo-Json -InputObject $manifest.surface_layers -Depth 8 -Compress)) {
        throw '範囲配布と単一SQLiteの地表レイヤーが一致しません。'
    }
    $previousRowPosition = -1
    foreach ($z in @($variants | ForEach-Object { ($_.selection[$layerIds[0]] | Measure-Object -Maximum).Maximum } | Sort-Object)) {
        $rowPosition = $state.body.IndexOf("| " + [char]96 + "$releasePrefix-z$z.sqlite3", [StringComparison]::Ordinal)
        if ($rowPosition -le $previousRowPosition -or !$state.body.Contains(" | z$minZoom〜z$z | ")) {
            throw "配布順序または共通ズーム表記が不正です: z$z"
        }
        $previousRowPosition = $rowPosition
        foreach ($suffix in @('sqlite3','manifest.json')) {
            $assetName = "$releasePrefix-z$z.$suffix"
            if (!$state.body.Contains(([char]96 + $assetName + [char]96))) {
                throw "Draft本文に添付ファイル名がありません: $assetName"
            }
        }
    }
    $descriptionManifest = Get-Content -LiteralPath (Join-Path $inputDir $config.manifestName) -Raw | ConvertFrom-Json -AsHashtable
    foreach ($source in $descriptionManifest.metadata.sources) {
        $line = "- $($source.name): $($source.attribution) / $($source.license)"
        if (!$state.body.Contains($line)) { throw '配布本文の出典が共通の箇条書き形式ではありません。' }
    }
    if ($state.body.Contains('## 利用方法') -or $state.body.Contains('### ')) { throw '不要な利用方法または出典の小見出しがあります。' }
    if ($state.body.Contains('データ版:')) { throw '配布本文にバージョン番号が表示されています。' }
    . (Join-Path $scripts 'release_description.ps1')
    if ((Format-SurfaceReleaseZooms @(5,7,8,9,12)) -cne 'z5, z7〜z9, z12') {
        throw '非連続ズームを欠落なしで表示できません。'
    }
    $mixed = New-SurfaceReleaseDescription $descriptionManifest @(@{
        manifest = $descriptionManifest; levels = @{ forest = @(5..9); water = @(5,7) }
        manifestName = 'test.manifest.json'; manifestUrl = 'https://example.com/test.manifest.json'
    })
    if (!$mixed.Contains('forest: z5〜z9<br>water: z5, z7')) { throw 'レイヤーごとのズームを表示できません。' }
    if ($state.body.Contains('/releases/download/') -or !$state.body.Contains('ページ下部のAssets')) {
        throw '配布本文に不要なダウンロードリンクがあります。'
    }
    $preparedBody = $state.body.Replace('<!-- yamamuki-data:temporary-draft:v1 -->', '').Trim()
    if ($state.tagCommit) { throw 'Draft加工時にGitタグが作られました。' }
    if ($state.hiddenVerifications -eq 0) { throw '隠しファイルによる添付の再検証が実行されませんでした。' }
    if (!$state.body.Contains('<!-- yamamuki-data:temporary-draft:v1 -->') -or
        !$state.body.Contains("<!-- yamamuki-data:$Kind-draft:v1 ")) {
        throw '加工後のDraftに整理マーカーまたは検査記録がありません。'
    }
    try {
        & (Join-Path $scripts 'publish_release.ps1') @publish -Operation Formalize
        throw 'Draftからの正式公開を拒否できませんでした。'
    } catch {
        if ($_.Exception.Message -notmatch 'Releaseの状態が指定操作に適合しません') { throw }
    }
    $state.uploaded = @()
    & (Join-Path $scripts 'publish_release.ps1') @publish -Operation Preview
    if ($state.tagCommit -cne $commit) { throw '試用公開時にGitタグが確定しませんでした。' }
    if ($state.draft -or !$state.prerelease -or $state.uploaded.Count -ne 0 -or
        $state.body.Contains('<!-- yamamuki-data:temporary-draft:v1 -->')) {
        throw '試用公開の状態、整理マーカーまたは添付の不変性が不正です。'
    }
    if ($state.body -cne $preparedBody -or $state.body.Contains('/releases/download/')) {
        throw '試用公開でファイル名のみの説明が維持されていません。'
    }
    $preparedBody = $state.body
    if ($state.name -cne $tag) { throw "試用公開時のRelease名が不正です: $($state.name)" }
    $state.tagCommit = $null
    try {
        & (Join-Path $scripts 'publish_release.ps1') @publish -Operation Formalize
        throw '公開後のタグ欠落を見逃しました。'
    } catch {
        if ($_.Exception.Message -notmatch '公開済みReleaseのタグが存在しません') { throw }
    }
    $state.tagCommit = $commit
    & (Join-Path $scripts 'publish_release.ps1') @publish -Operation Formalize -Reason 'アプリで確認'
    if ($state.draft -or $state.prerelease -or $state.uploaded.Count -ne 0 -or
        !$state.body.Contains('アプリで確認')) {
        throw '正式公開の状態または添付の不変性が不正です。'
    }
    if (!$state.body.StartsWith($preparedBody, [StringComparison]::Ordinal)) { throw '正式公開で配布説明が失われました。' }
    foreach ($operation in @('Prepare','Preview')) {
        try {
            & (Join-Path $scripts 'publish_release.ps1') @publish -Operation $operation
            throw '正式公開済みのReleaseに不正な操作が通りました。'
        } catch {
            if ($_.Exception.Message -notmatch 'Releaseの状態が指定操作に適合しません') { throw }
        }
    }
    $previousFinest = $null
    $wholeCoverage = $null
    foreach ($z in @($variants | ForEach-Object { ($_.selection[$layerIds[0]] | Measure-Object -Maximum).Maximum } | Sort-Object)) {
        $name = "$releasePrefix-z$z"
        $manifestName = "$name.manifest.json"
        $variantJson = Get-Content -LiteralPath (Join-Path $inputDir $manifestName) -Raw
        if ($variantJson -match '\[\s*\r?\n\s*-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?,\s*\r?\n\s*-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\s*\r?\n\s*\]') {
            throw "提供範囲の座標が1行に整形されていません: $name"
        }
        $variant = $variantJson | ConvertFrom-Json -AsHashtable
        $coverage = $variant.datasets[0].metadata.coverage
        if ($variant.metadata.coverage.geometry.type -cne $coverage.geometry.type) { throw "提供範囲が本体と一致しません: $name" }
        if (!$coverage.geometry -or !$coverage.finest.geometry) { throw "提供範囲がありません: $name" }
        $whole = $coverage.geometry | ConvertTo-Json -Depth 100 -Compress
        $finest = $coverage.finest.geometry | ConvertTo-Json -Depth 100 -Compress
        if ($wholeCoverage -and $whole -cne $wholeCoverage) { throw "全体の提供範囲が変わりました: $name" }
        if ($previousFinest -and $finest -ceq $previousFinest) { throw "分割後の精細範囲が再計算されていません: $name" }
        $wholeCoverage = $whole
        $previousFinest = $finest
        $database = Join-Path $inputDir "$name.sqlite3"
        $hash = (Get-FileHash -LiteralPath $database).Hash
        $levels = & $tool ("$Kind-levels") $database | ConvertFrom-Json -AsHashtable
        if ($variant.Contains('surface') -or $variant.Contains('surfaceLayerIds') -or $variant.Contains('surfaceLevels') -or
            (Compare-Object @($layerIds) @($levels.Keys) -CaseSensitive) -or
            $variant.downloadUrl -cne "https://github.com/$repo/releases/download/$tag/$name.sqlite3" -or
            $variant.licenseUrl -cne "https://github.com/$repo/releases/download/$tag/LICENSE.txt" -or
            $variant.sha256 -ine $hash) {
            throw "配布manifestが不正です: $name"
        }
        foreach ($layer in $layerIds) {
            if (($levels[$layer] -join ',') -cne (($minZoom..$z) -join ',')) {
                throw "配布SQLiteの収録レベルが不正です: $name / $layer"
            }
        }
    }
    Write-Output 'Draftの加工、転送失敗と再実行、試用・正式公開、マーカーと添付の不変性を確認しました。'
} finally {
    foreach ($key in $previousEnv.Keys) { [Environment]::SetEnvironmentVariable($key, $previousEnv[$key], 'Process') }
    if (Test-Path -LiteralPath $inputDir -PathType Container) {
        Get-ChildItem -LiteralPath $inputDir -File | Remove-Item
        [IO.Directory]::Delete($inputDir)
    }
    $summary = Join-Path $testRoot 'summary.md'
    if (Test-Path -LiteralPath $summary) { Remove-Item -LiteralPath $summary }
    if ($testSource -and (Test-Path -LiteralPath $testSource)) { Remove-Item -LiteralPath $testSource }
    [IO.Directory]::Delete($testRoot)
}
