# 国土地理院DEMの地形データ

[地形データに戻る](../README.md)

国土地理院の標高 PNG（DEM10B、z14、256×256 画素）を基にする。全国生成では z13 に DEM1A と DEM5A も使える。PNGの画素は符号付きcm標高であり、画像の見た目の色ではない。元DEMの無効画素は誤差評価から除外し、無効画素が一部あるだけでタイル全体を欠損扱いにはしない。

## 生成設定

| XYZズーム | 下向き許容誤差m | 上向き許容誤差m | 独立アンカー |
|---|---:|---:|---|
| z6 | 312.5 | 312.5 | ○ |
| z7 | 250 | 250 |  |
| z8 | 187.5 | 187.5 |  |
| z9 | 156.25 | 156.25 | ○ |
| z10 | 125 | 125 |  |
| z11 | 78.125 | 78.125 |  |
| z12 | 37.5 | 37.5 | ○ |
| z13 | 15.625 | 15.625 |  |

[settings.json](settings.json) が実際の設定。初期点配置を作る基準生成では最詳細レベルを元DEMの有効全画素へ適合する。配布用の生成には後述の「平滑化DEM・固定係数1で全国生成する」を使う。その後は細レベルの点集合を引き継いで不要点を削除する。全レベルで、証明済みの離れた領域ごとに候補をまとめて削減する。影響がその領域を超える候補は一候補ずつの証明へ戻す。局所変更の影響範囲だけを再評価し、最後に保存済みデータから曲面を復元して元DEMと全画素照合する。上下の許容誤差には、各レベルの表に示す同じ値を使う。非対称な誤差評価によって粗レベルが低い側へ偏り、精細化で一方向に持ち上がる傾向を抑える。粗細の高さの大小関係は制限しない。自然近傍で再近似するため、上下対称にしてもレベル切替時の形状差や標高の平均差がゼロになる保証はない。

設定プロファイルは `sibson-shared-no-lpf-z6-z13-symmetric-v2`。旧設定の作業結果・完成SQLiteは新設定として再開しない。新しい出力先へ準備・生成・全画素監査を行い、既存の配布SQLiteの設定値だけを書き換えない。

全国生成・配布の対象はz6〜z13。

点のXYは1/16m、Zは1/8m単位の整数。Rice・FOR・ゼロ連続を128整数ごとに選択する。外側zlibは使わない。親のXYを正確に継承し、Zの差分を保存する。差分は最大2段、直接親は最大4タイル。

## 環境

生成器はRust stable、Windows x64、MSVC Build Toolsを使う。常駐メモリ8GiB・private bytes 10GiBの上限と、空きディスク30GB（30,000,000,000バイト）の下限を実測で制限する。資源制限の計測はWindows実装であり、現時点の全国生成はWindowsで行う。ネイティブビューワーはWindowsとmacOS（Apple Silicon）に対応する。

元DEMの復号キャッシュは既定4,096枚（約2GiB）。地域生成で入力全件を保持したい場合、`TERRAIN_DEM_CACHE_TILES` を128〜8,192枚の範囲で指定できる。キャッシュの設定にかかわらず、プロセス全体の実測資源制限は維持する。まとめ削減で扱う元DEM範囲は1作業あたり最大196枚に制限し、粗いWebタイルの全域を一度に復号しない。切り出した証明範囲を超える変更は個別評価へ戻す。

QGIS、GDAL、Pythonは地形生成に不要。取得補助とRelease操作にPowerShell 7、Release操作にGitHub CLIを使う。

## 元データの取得

地理院標高タイルのDEM10B配信元は `https://cyberjapandata.gsi.go.jp/xyz/dem_png/14/{x}/{y}.png`。既存のキャッシュがあれば再利用する。標準の元データ置場は `D:/Work/EarthData/GSI`。実際の `14/x/y.png` の14ディレクトリを指定する。

地表と共通の [DEM10B取得スクリプト](../../surface/scripts/download_gsi_dem10b.ps1) を使う。全国対象の座標は `x,y` ヘッダー付きCSVで管理し、同じ取得CSVと取得結果CSVを保管する。配信のない404と通信失敗を区別し、失敗が0であることを確認する。無制限の並列取得は行わない。

```powershell
./surface/scripts/download_gsi_dem10b.ps1 -Output D:/Work/EarthData/GSI/DEM10B/14 -TilesCsv D:/Work/EarthData/GSI/DEM10B-tiles.csv
# 範囲を指定して三地点の試験入力を取得する例
./surface/scripts/download_gsi_dem10b.ps1 -Output D:/Work/EarthData/GSI/DEM10B/14 -West 138.6 -South 35.2 -East 138.9 -North 35.5
```

全国であることはキャッシュのファイル数だけから判定できない。生成器は指定されたPNG全件を対象とするため、全国の対象CSV・取得結果と照合してから準備する。対象範囲外のPNGも同じキャッシュに混ぜると生成対象に入る。

## 準備と三地点試験

すべてリポジトリのルートで実行する。出力先は新規ディレクトリにする。

```powershell
cargo build --locked --release --manifest-path terrain/Cargo.toml
$engine = './terrain/target/release/terrain-gsi-dem.exe'
$dem = 'D:/Work/EarthData/GSI/DEM10B/14'
& $engine prepare --dem14 $dem --output build/terrain/national
& $engine prepare --dem14 $dem --output build/terrain/fuji
& $engine prepare --dem14 $dem --output build/terrain/yari
& $engine prepare --dem14 $dem --output build/terrain/tsukuba
# --windowはz14の[x最小,y最小,x最大,y最大]、右下を含まない。
& $engine run --prepared build/terrain/fuji --window 14503 6467 14508 6472
& $engine run --prepared build/terrain/yari --window 14454 6412 14459 6417
& $engine run --prepared build/terrain/tsukuba --window 14566 6419 14571 6424
& $engine qualify --prepared build/terrain/national --pilots build/terrain/fuji build/terrain/yari build/terrain/tsukuba
& $engine run --prepared build/terrain/national
```

座標は取得範囲に合わせて指定する。三地点の完成SQLiteに記録された全画素監査・整数往復・支持領域証明と生成器SHAを `qualify` で確認する。同じ範囲の使い回し、別設定・別生成器の試験結果は認めない。実行ファイルを更新した場合は同じ実行ファイルで試験をやり直す。

準備時にPNGを復号しSHA-256を固定する。生成時・再開時にも元ファイルが変更されていないか検査する。進行は作業ディレクトリの `progress.json` に記録する。中止する場合は `stop-requested` という空ファイルを作る。停止後にそれを削除し、同じ `run` コマンドで再開する。既存の完成SQLiteは上書きしない。

```powershell
& $engine verify --prepared build/terrain/national
```

`verify` は保存済み制御点と親参照を復元し、整数ハッシュ、元DEM全画素、同品質の境界を監査する。生成時の誤差保証は元DEM有効画素上の自然近傍曲面が対象であり、画面メッシュ分割・異品質境界の表示変更を含む最終ピクセルの保証ではない。

## 配布SQLiteと公開

Release の加工時には最大 z13 の全国 SQLite から `gsi-terrain-z13.range.bin` と `gsi-terrain-z13.range.manifest.json` も作る。z6〜z8 は z5 区画、z9〜z13 は z9 区画で取得できる。各区画を復号検査し、アーカイブと索引を通常の添付ファイルと一緒に検証する。形式と取得手順は [範囲ダウンロード用アーカイブ形式](../../formats/range-archive.md)、ビューワーでの操作は [地表・地形の範囲ダウンロード](../../viewer/README.md#地表地形の範囲ダウンロード) を参照する。

z9 以上の差分圧縮では、同じ z9 区画に含まれる親タイルの制御点だけを使う。区画外の親から継承していた点はタイルの本文に保存し、差分で小さくならない場合は独立形式を使う。従来の圧縮結果に区画外への参照がある場合は、圧縮結果を新しい出力先に作る。

完成した作業結果を共通コンテナへ格納する。独立・差分の圧縮本文は維持し、親参照と整数ハッシュをBLOBにまとめる。全タイルのXYZ照合が成功してから出力を確定する。

```powershell
$tool = './terrain/target/release/terrain-tool.exe'
$version = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ')
& $tool import-shared build/terrain/national/terrain-shared.sqlite3 build/terrain/gsi-terrain.sqlite3 $version
& $tool validate build/terrain/gsi-terrain.sqlite3
```

配布準備・Draftへの添付から加工Actionの起動までは、次の1コマンドで行う。`DataTimestamp` は生成日時、`TargetCommit` は生成に使用したコミットの40桁SHAを指定する。GitHub CLIの認証が必要。元のSQLiteは変更しない。

```powershell
./terrain/scripts/prepare_release.ps1 -Dataset gsi_dem -Package all `
  -Database build/terrain/gsi-terrain.sqlite3 `
  -OutputDirectory build/terrain/release `
  -DataTimestamp '2026-12-03T08:10:51Z' `
  -TargetCommit '<生成に使用した40桁SHA>' -ProcessDraft
```

出力先は未作成のフォルダーを指定する。`-ProcessDraft` はDraft作成・添付後に `main` の「地形：下書き Release 加工・検査」を起動する。添付だけなら `-CreateDraft`、ローカル準備だけなら両方を省く。Actionが `release.json` に従ってz9〜z13を上限とする5構成と各manifestを用意する。試用公開・正式公開は[共通の公開手順](../../README.md#actions-の構成)から別途実行する。

地形を再生成したときは、全国版と z9〜z13 の構成別 SQLite の容量を、同じ構成の前回配布分と比較して Release の本文に記録する。z9 の区画をまたぐ親参照を使わないため、全国版と構成別 SQLite の容量にも影響する。

公開処理の模擬テスト（GitHubへの書き込みなし）は、完成した全国SQLiteを指定して次で実行する。

```powershell
./surface/tests/publish_release.ps1 -Kind terrain -Database build/terrain/gsi-terrain.sqlite3 -DataTimestamp '2026-12-03T08:10:51Z'
```

## 制御点削減の実行と計測

削減候補は、互いに影響しない領域を複数レーンへ分けて並列評価する。休止した領域の接続復元も領域ごとに並列実行し、同一領域内では削除履歴の順序を維持する。履歴は確定順にまとめて反映し、メッシュ形状が変わらない余剰点の判定では支持範囲を再利用する。実際に点を削除した直後は支持範囲を破棄して再走査する。各レーンの不足DEMを一括して読み込み、同じ画素配列を共有する。削除だけでは無効にならない外接円の証明を全レベルで再利用し、点の追加・復元・レベル変更では無効化する。

`TERRAIN_PRUNE_THREADS` で評価スレッド数（再開時も変更可能）、`TERRAIN_PRUNE_LANE_FACTOR` でスレッド数に対する作業レーン数の倍率を指定できる。保存済みキューのレーン分割と候補順序は維持する。SQLiteへの確定保存と干渉する領域の調整は直列で行うため、増やせば必ず速くなるわけではない。 まとめ評価の領域外へ影響する先頭候補で止まったレーンは、他レーンのまとめ処理が続いていても通常の全域証明へ戻して進める。誤差条件と支持領域の証明は省略しない。進捗には設定スレッド数とは別に、直近・平均の並列評価ジョブ数、停止レーン数、救済バッチ数を記録する。既定の局所バッチ時間は50ms。候補1件の検査を完了するごとに時間を確認し、重いレーンを待つ時間を抑える。候補の途中で検査を省略しない。証明キャッシュの既定上限は200万件で、`TERRAIN_CIRCLE_CERTIFICATE_LIMIT` で調整する。常駐メモリ等の上限検査は別に維持する。

制御点削減では再利用用メッシュを約4,096点の領域に区切り、レーンごとに候補を64件ずつ先読みする。これは準備量の目安であり、支持閉包の点数や誤差検査範囲を打ち切る上限ではない。必要な領域は全域の点集合から証明する。`profile` の `patch_prepare_seconds`・`dem_prepare_seconds`・`region_prepare_seconds`・`precheck_seconds`・`restore_seconds` は `prepare_seconds` の内訳で、加算して総時間にしない。DEMの `read_decode_seconds` は並列ワーカーの累積時間であり、実時間とは異なる。

固定係数1の削減判定では、16×16画素ごとに接平面を含めた誤差区間を求める。固定曲面はSibson値と接平面平均の正の重み付き平均なので、両方の上下限で囲む。Sibson値には基準平面との差の区間を使い、各支持点の接平面と基準平面との差は区画の四隅で上下限を求める。支持集合は区画に触れる外接円群から求め、全有効DEM画素の基準平面との差も区間に含める。数値誤差の余裕を加えた上限が許容誤差以下の区画だけ、曲面の逐点計算を省く。許容値以下と証明できないことが確定したら残りの区間計算も打ち切り、従来と同じ画素順に全有効画素を評価する。保存済み整数XYZから復元する最終全画素監査には、この削減専用の区間判定を使わない。

`TERRAIN_NO_HERMITE_REMOVAL_BOUNDS=1` は、比較時に削減専用の固定曲面区間判定を無効化する。同じ誤差・同じ入力で逐点評価との合否と反例を比較できる。

`progress.json` の `profile` に準備・評価・保存・同期の時間を出す。`restore_seconds` は準備時間に含まれる領域キャッシュ復元の内訳。`parallel_cache_restore` と `coalesced_dem_preparation` は実行方式を示す。

削減だけの性能比較には、作業DBを独立した試験用フォルダーへコピーして使う。

```powershell
& $engine benchmark-prune --prepared build/terrain/prune-benchmark --z 11
```

このコマンドは `meta` に `benchmark_only=true` と `benchmark_prune_only=true` の両方がある試験DBだけを受け付ける。通常の全国生成DBは拒否する。試験コピーの `benchmark_candidate_limit` で候補数を制限できる。結果は `benchmark-prune.json` に保存し、配布可能な生成完了とは扱わない。`TERRAIN_PRUNE_BENCH_AUDIT=1` で変更の影響を受けたDEMの全画素を独立に再検査する。

比較時だけ `TERRAIN_DEFER_BLOCKED_PRUNE=1` で停止レーンの救済を後回しにする方式を選べる。比較時だけ `TERRAIN_LEGACY_PRUNE_RESTORE_WALK=1` で余剰点ごとの支持範囲再走査へ戻せる。比較時だけ `TERRAIN_SERIAL_PRUNE_CACHE_RESTORE=1` で復元を直列へ、`TERRAIN_SERIAL_PRUNE_DEM_PREPARE=1` でDEM準備をレーン別へ戻せる。同一キュー・同一誤差・同一スレッド数で比較する。実際の生成へ適用する前に、同じ生成器で三地点の全レベル生成と全画素監査を通す。

## 固定曲面の形状監査

形状監査は最大10領域を同じ点集合の世代で並列に検査する。合格した領域を登録してから、補修を直列で適用する。補修の影響を受ける領域の合格は無効化し、補修候補も適用前の最新曲面で再確認する。曲面は近傍3行が揃った時点で行順に検査し、最初の余分な突起を検出した時点で評価を終える。検査対象の画素や許容値は省略しない。

形状・角度・標高誤差の合格記録は、作業SQLiteの `validation_proofs` に別々に保存する。入力一覧の座標・原本ハッシュ・順序、評価方式と許容誤差を識別子に含め、点集合の世代と失効世代も照合する。工程の切り替えと再起動を挟んでも、証明が有効な領域の記録を引き継ぐ。旧作業DBなどに領域別の記録がない場合は、初回に検査して記録を作る。

制御点の追加・復帰・標高変更では、変更前後の証明済み支持円と傾き復元に関係する隣接面の範囲を `validation_changes` に記録する。画素近傍の余裕も含めてその範囲に触れる合格だけを失効させる。誤差検査では、未変更領域の実測最大誤差と有効画素数も引き継ぐ。履歴に空白がある変更、未対応の直接更新・削除、識別子の不一致、接続の再認証で差が出た場合は、再利用せず検査へ戻す。変更確定後に停止して履歴が書けなかった場合も、世代の不連続を検出して再利用を拒否する。検査済み範囲を推測して補うことはしない。

各レベルの許容誤差・最小角度10度・後述のレベル別の突起判定を適用する。配布用整数点から復元した曲面の最終全画素監査は、この合格記録を使わず独立に実行する。比較時だけ `TERRAIN_NO_PHASE_REUSE=1` で工程間の引き継ぎを無効化でき、`TERRAIN_FULL_CERTIFY=1` と併用すると角度も全領域を走査する。

進捗の `profile.audit_seconds` は並列監査、`repair_seconds` は最新曲面の再確認・補修、`audited_inputs` は並列監査した領域の累積件数、`reused_inputs` は合格記録で省略した領域の累積件数を示す。監査の巡回と、補修による誤差・角度の再検証は別の工程として記録する。

監査だけの比較は、`meta.benchmark_only=true` を設定した一貫した作業コピーで行う。通常の全国作業DBは指定しない。

```powershell
cargo run --offline --locked --release --manifest-path terrain/gsi_dem/Cargo.toml --example shape_audit -- build/terrain/shape-benchmark 9 30000 256 build/terrain/shape-comparison.json
```

引数は作業コピー、ズーム、入力一覧の開始位置、抽出件数、結果JSON。開始位置から97件刻みで抽出し、同じ世代の直列全評価・直列早期終了・並列早期終了を各3回計測する。検出した最初の補修候補XYZと検査画素数が全方式で一致することを確認し、補修そのものは実行しない。OSのファイルキャッシュは消去しない。`TERRAIN_SERIAL_SHAPE_AUDIT=1` と `TERRAIN_FULL_SHAPE_EVALUATION=1` は比較用であり、通常生成では設定しない。

## ビューワー

正式ビューワーの「地形SQLiteを開く」、または以下で3D表示する。

```powershell
cargo run --locked --release --manifest-path viewer/Cargo.toml -- --terrain build/terrain/gsi-terrain.sqlite3
# 地表SQLiteを重ねる場合は2番目のファイルに指定する
cargo run --locked --release --manifest-path viewer/Cargo.toml -- --terrain build/terrain/gsi-terrain.sqlite3 build/surface/esa-worldcover-z12.sqlite3
```

## 出典とライセンス

- 国土地理院の [標高タイル](https://maps.gsi.go.jp/development/demtile.html)（DEM10B）を加工して作成。
- 利用条件は [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)。利用時は「地理院タイル（標高タイル）を加工して作成」と表示し、加工内容を明記する。
- データセットの `metadata.sources` と配布 `LICENSE.txt` にも出典・利用条件・帰属表示・加工内容を収録する。

### 全国用の平滑化基準の準備

`ridge-preserving-gaussian-v2`（σ4画素、最大変化15m）を、z14の8×8タイルと周囲1タイルの窓で分割処理する。元PNG・既存の全国SQLiteは変更しない。

```powershell
& $engine prepare-smoothed-slopes --prepared build/terrain/national-symmetric-v2/run --output build/terrain/national-smoothed-fixed-v1/smoothed-dem
```

`smoothed-dem.work.sqlite3` は生成用キャッシュであり、配布用地形SQLiteではない。センチメートル単位の標高と主要地形保護マスクをZstandardで保存し、窓単位のトランザクションで確定する。同じコマンドで再開できるが、元DEM世代・原本一覧ハッシュ・設定・実行バイナリが一致する必要がある。再開時は完了済み本文のSHA-256も照合する。`progress.json` の `complete` は平滑化基準の準備完了を表し、地形の適合・削減・全レベル監査の完了ではない。

### 平滑化DEM・固定係数1で全国生成する

全国の DEM10B を `prepare` で検証し、上の手順で平滑化する。初期点は DEM1A、DEM5A、平滑化した DEM10B を合成してから作る。従来の DEM10B だけの全国版を先に作る必要はない。

高精度 DEM の取得中でも、周囲 8 区画を含めて取得済みか配信なしと確認できた z14 区画から、初期点と起伏の判定に使う標高を先に計算できる。`--tiles` には対象区画を `[[14505,6469],[14506,6469]]` のように並べた JSON ファイルを指定する。取得に失敗した区画は配信なしに含めない。

```powershell
& $engine prepare-seed-tiles `
  --detail-root D:/Work/EarthData/GSI `
  --smoothed build/terrain/national-smoothed-fixed-v1/smoothed-dem/smoothed-dem.work.sqlite3 `
  --tiles build/terrain/ready.json `
  --output build/terrain/merged-seeds
```

全国分の取得と配信範囲の確認が終わったら、次のコマンドで新しい作業領域を作る。`--seed-cache` に先行計算の保存先を指定すると、隣接区画も含めて入力が一致する結果だけを再利用する。省略すると生成時に作業領域内で計算する。

```powershell
& $engine prepare-fixed-terrain `
  --prepared build/terrain/national-symmetric-v2/run `
  --smoothed build/terrain/national-smoothed-fixed-v1/smoothed-dem/smoothed-dem.work.sqlite3 `
  --seed-cache build/terrain/merged-seeds `
  --output build/terrain/national-smoothed-fixed-v1/run
```

初期点には区画内の最高点を元の画素の位置で使う。山頂や谷底などの起伏を判定するときは z14 の各画素の中心に最も近い有効な標高を使う。z13 の誤差は高精度 DEM の元の解像度で検証する。区画ごとに先行計算した場合も、全国の制御点は一つの曲面に合わせて調整する。

既存の制御点配置から始める場合だけ、`--seed-cache` を外して `--seed-database` に原本と同じ世代の制御点 SQLite を指定する。どちらの方式でも平滑化キャッシュの原本一覧・設定・件数を確認し、生成時に原本 PNG の SHA-256 を再照合する。

高精度の標高 PNG を使う場合は、準備の前に `DEM10B/14` と同じ親ディレクトリに `DEM1A/17/x/y.png` または `DEM5A/15/x/y.png` を置く。`prepare-fixed-terrain` が自動で検出する。別の場所に置いた場合は `--detail-root` に DEM1A と DEM5A の親ディレクトリを指定する。準備後に PNG を追加・変更・削除したら、別の作業ディレクトリで準備し直す。

z13 では DEM1A、DEM5A の順に有効な標高を使い、どちらもない場所には平滑化した DEM10B を使う。境界から内側の約 20 m は粗い側の標高と徐々に混ぜる。高精度 DEM の各画素では、半径 5 m 以内の最低標高から最高標高までの範囲と曲面とのずれを上下 15.625 m まで許容する。急斜面では同じ位置の標高差が 15.625 m を超えることがある。DEM10B だけの場所では平滑化した DEM10B の各画素で判定する。

合成 DEM から初期点を作る場合、z6〜z12 でも同じ合成標高を使う。z14 の各画素の中心に最も近い有効な標高を代表値とし、格子点ごとの誤差を上の表の許容値と照合する。水平 5 m の許容範囲は z13 だけに適用する。従来の `--seed-database` を指定した場合、z6〜z12 の基準は平滑化した DEM10B のままとなる。

同じ `prepare-fixed-terrain` で別の三つの試験ディレクトリを作り、各地域を `run --window ...` で生成する。全レベルの生成・誤差・形状・接合・整数復号が成功した三地域を `qualify` に渡してから、窓を指定せず全国実行する。

```powershell
& $engine qualify --prepared build/terrain/national-smoothed-fixed-v1/run --pilots $yari $fuji $tsukuba
& $engine run --prepared build/terrain/national-smoothed-fixed-v1/run
& $engine verify --prepared build/terrain/national-smoothed-fixed-v1/run
& $cli import-shared build/terrain/national-smoothed-fixed-v1/run/terrain-shared.sqlite3 build/terrain/national-smoothed-fixed-v1/gsi-terrain.sqlite3 $version
& $cli validate build/terrain/national-smoothed-fixed-v1/gsi-terrain.sqlite3
```

生成対象はz6〜z13。各レベルの上下許容誤差は上の表のとおりで、評価倍率は1とする。8bitの点別係数は保存しない。勾配を復元する `local-hermite-v1` は適合・削減・保存曲面の同一性検査で共通に使う。局所的な挿入・削除・復帰では、接続が変わった頂点の勾配だけを同じ式で更新し、無関係な頂点の勾配を保持する。点の追加・削除では隣接点の勾配も変わるため、自然近傍の変更域に加えて隣接点の支持域を再監査する。Sibson面にだけ成立する区間保証は固定曲面の受理判定に使わない。

保護マスクの山頂・窪地は、各レベルの表現尺度に応じた範囲と起伏量で選別する。主要な山頂は粗レベルから保護し、小さな凹凸は必要な細レベルだけで保護する。形状補修で追加した点も、粗レベルで保護条件を満たさなければ削減候補に戻す。広い斜面を保つため、元DEMの256×256画素ごとに中心点を設け、半径128画素の起伏量が78.125m以上なら最精細のz13で保護し、z6〜z12では品質検査に従って削減する。

| レベル | 保護判定の半径（DEM画素） | 保護する起伏量（m） | 余分な突起の許容値（m） | 削減時の誤差目標（m） |
|---|---:|---:|---:|---:|
| z6 | 128 | 78.125 | 7.8125 | 250 |
| z7 | 96 | 62.5 | 6.25 | 187.5 |
| z8 | 64 | 46.875 | 4.6875 | 156.25 |
| z9 | 48 | 39.0625 | 3.90625 | 125 |
| z10 | 32 | 31.25 | 3.125 | 100 |
| z11 | 24 | 19.53125 | 1.953125 | 62.5 |
| z12 | 16 | 9.375 | 0.9375 | 37.5 |
| z13 | 12 | 3 | 0.5 | 15.625 |

削減時の誤差目標は、広い斜面の形を保つために公開の許容誤差より厳しくする場合がある。最終監査の上下許容誤差は冒頭の表を使う。周囲8画素への突出量が平滑化DEMより表の許容値を超えて増える箇所は補点し、角度・誤差も再監査する。各レベルでは一段細かいレベルの点集合から残し、粗レベルの補修にもその点を使う。配布用整数XYZの復元後は、生成時と同じ点・Voronoi近傍・傾きで同じ曲面を復元できることを検証し、生成時の全画素監査を引き継ぐ。設定は生成メタデータの `lod_feature_policy` に記録し、異なる設定の作業結果を再利用しない。

`run` は窓単位の前処理とは別のチェックポイントを持つ。同じ設定・原本・実行バイナリで同じコマンドを実行すると再開する。`stop-requested` を作ると未確定処理を取り消して停止でき、再開前にそのファイルを取り除く。最終検査を通過するまでは `terrain-shared.partial.sqlite3` を完成版として扱わない。`progress.json` の `complete=true`・`distributable=true` は地形の全段階が完了した場合だけ記録される。

完成した平滑化DEMの参照では読み取り専用のSQLite接続・トランザクションとSQL文をスレッドごとに再利用する。本文のSHA-256検査は省略しない。DEMの一括読み込みでは再利用したタイルをキャッシュ末尾へ移し、新しいタイルを追加しても使用中の標高配列が追い出されにくくする。キャッシュのタイル数上限と生成時のメモリ上限は維持する。

生成器の局所点数と配布タイルの点数には、131,072点・262,144点という固定上限を設けない。`--local-point-limit` は診断時に明示する任意の上限で、既定は無制限。形式のu32表現、バイト数・整数演算・メモリの確保可否、実測の資源制限は検査する。再利用領域やキャッシュの大きさを調整しても、補間に必要な支持点を切り捨てない。

### 全国生成の進捗HTML

生成を動かしたまま、別のターミナルで次を実行する。Python 3の標準ライブラリだけを使い、生成用SQLiteは読み取り専用で参照する。

```powershell
python terrain/gsi_dem/scripts/progress_html.py --job-root build/terrain/national-smoothed-fixed-v1 --prepared run-unlimited
```

作業ディレクトリの `progress.html` をブラウザーで開く。10秒間隔で、レベル別の処理段階、現在の工程の処理率・候補数・削減点数・速度・残り時間目安・最大メモリを更新する。`--once` で一回だけ出力できる。残り時間は現在の工程だけの目安で、全国生成全体の完了予測ではない。`job-status.json` はローカル実行管理スクリプト、`progress.json` と作業SQLiteは生成器が記録する。 局所誤差検証・角度調整の `input / inputs` と、制御点削減・形状監査などの `done / total` の両方に対応する。工程・レベル・巡回が変わると速度計算をリセットし、割合は現在の巡回だけを表す。 各レベルは誤差適合 → 制御点削減 → 初回の誤差・角度検証 → 形状監査の4工程で表示する。形状監査で修正すると、内部で誤差・角度を再検証してから次の形状監査へ進む。親の形状監査と内部の再検証の巡回番号は別物で、通算巡回数や必要な巡回数は定義していない。親工程・親の巡回は `phase` と `shape_pass` から表示する。これらがない進捗記録では親番号を推測せず「未記録」とし、直前に観測できた形状監査番号を別欄へ表示する。`progress-history.json` に観測した工程・巡回の遷移を保存し、HTML更新を再起動しても直近の履歴を維持する。総数や経過時間が記録されていない場合は未計測として表示する。表示処理のテストは `python -m unittest discover -s terrain/gsi_dem/tests -p test_progress_html.py -v` で実行する。

### 差分復号の処理別計測

`decode-profile` featureを付けた計測用exampleで、実SQLiteから制御点数の分位点に沿って各レベルのタイルを抽出し、同じデータを反復測定できる。通常のビューワー・生成器のビルドには区間タイマーを含めない。

```powershell
cargo run --locked --release --manifest-path terrain/Cargo.toml -p yamamuki-terrain --features decode-profile --example decode_profile -- build/terrain/gsi-terrain.sqlite3 48 10 build/terrain/decode-profile.json
```

引数はSQLite、レベルあたりの抽出件数、反復回数、結果JSON。差分レベルでは独立タイルを除く。元ファイルは読み取り専用で開き、復元XYZのハッシュを確認してから計測する。親データをメモリへ展開済みの純粋な復号、親の復号キャッシュなし、親だけキャッシュ済み、子もキャッシュ済みの四条件を比較する。OSのファイルキャッシュは消去しないため、物理ディスクのコールド読み込み速度ではない。結果にはSQL準備・BLOB取得、Zstandard、整数列、配列確保、親参照を含むXYZ復元、座標検査、SHA-256の時間を記録する。描画用の三角形分割やGPU転送は含まない。

復号済み制御点のキャッシュには、検査済み祖先とその最大相対深さも保持する。親がキャッシュ済みなら圧縮BLOBを読み直さず、保存した依存関係から子を含む深さ・依存数の上限を再確認する。キャッシュ消去時は検査情報も同時に破棄する。初回ロードのヘッダー・XYZハッシュ検証は省略しない。

### 生成済みレベルの容量を比較する

全国生成の途中でも、誤差・形状の検証を完了したレベルだけを配布形式へ圧縮できる。元の作業DBは読み取り専用で開き、親点検索用の索引と出力は別のディレクトリへ置く。元レベルの世代が変わった場合は出力を拒否する。同じ元世代・レベル・検証結果なら同じ出力先で再開できる。

```powershell
& $engine pack-completed --prepared build/terrain/national-lod-features-v3/run --output build/terrain/completed-z12-z13 --levels 12 13
& $cli import-shared build/terrain/completed-z12-z13/terrain-shared.sqlite3 build/terrain/completed-z12-z13/gsi-terrain-z12-z13.sqlite3 $version
& $cli validate build/terrain/completed-z12-z13/gsi-terrain-z12-z13.sqlite3
```

支持点の準備は既定4タイルを並列に行い、保存と親索引の更新は順序どおりに行う。`TERRAIN_PACK_THREADS` で1〜8に変更できる。通常生成と同じタイル支持点選択・独立／差分圧縮を使い、全整数XYZの復号・SHA-256・親依存を照合する。これは容量比較用の出力で、保存曲面の同一性・接合を検証して生成時の監査を引き継いだ正式な全国完成版とは区別する。元レベルの検証結果とこの範囲は `completed-level-export.json` と共有曲面SQLiteの検証メタデータに記録する。

## 生成済みの斜面支持点を追加削減する

斜面中央の支持点はz13で固定し、z6〜z12では誤差・形状・突起の検査に従って削減する。山頂・谷底のレベル別保護は維持する。

旧ポリシー `level-extrema-and-peak-guard-v2` の作業領域を引き継ぐ場合は、生成を `stop-requested` で停止してから、別の空の出力先を指定する。

```powershell
& $engine prepare-shape-reduction --prepared build/terrain/source/run --output build/terrain/reduced/run
```

元の作業領域は変更しない。z13の監査完了を確認し、点・標高・監査結果と未処理の削減キューを複製する。出力の設定と生成IDは新しい世代になる。生成済みz6〜z12にも斜面支持点の候補を追加するため、既存の削減を最初からやり直す必要はない。複製先には作業SQLiteと入力一覧を保持する容量が必要。

精細側から消えた点は粗側からも除き、必要な点を精細側から補ってから追加削減する。追加削減の許容誤差は配布仕様と同じ値を使い、誤差・最小角・突起・レベル間の点包含を再検査する。三地点でも同じコマンドで別の作業領域を作り、窓指定の `run` を完了させる。その三地点を指定して通常の `qualify` を行ってから、全国の `run` を開始する。

複製完了後、候補登録中に停止した場合に限り、同じ入力・出力へ `--resume-copy` を指定できる。SQLite Backupで更新されるヘッダーを除いた全ページとファイルサイズを原本と照合し、一致した複製だけを再利用する。移行済みの出力や変更された複製は上書きしない。

## 保存後の品質保証

生成中に各レベルの全有効画素を検査し、上下の許容誤差、最小角10度、余分な突起の条件を満たすことを確認する。保存後にはDEM全画素との照合を繰り返さず、次を検証して生成時の結果を引き継ぐ。

- 監査時の点集合の世代、生成ID、入力の被覆、補間設定が一致すること。
- 圧縮時に記録した整数XYZ・順序のSHA-256が復号結果と一致し、親参照が収録内で閉じること。復号点が生成時の有効点であることも照合する。再実行時の余白点や抽出順の違いは、曲面の同一性とは区別する。
- 証明済みの作業曲面と復元曲面で、タイル範囲に影響する面の頂点（直接補間点）と有効なVoronoi近傍が一致すること。厳密に共円の対角線は長さ0のVoronoi辺として区別しない。一周近傍まで含めた補助点集合は、対角線の選び方で増減するため完全一致を要求しない。
- 固定係数方式では支持点の局所傾きも一致すること。浮動小数点の加算順による差だけに数値誤差の余裕を設ける。
- 同一レベルの隣接タイルで標高・傾きが接合すること。

監査が古い場合や支持点が欠ける場合は失敗とし、未検証の完成物を作らない。`saved-identity.sqlite3` はタイル単位の検査結果を保持し、生成世代・点世代・復号点のSHA-256・検査実装が一致する場合だけ再利用する。生成を再開する `run` と `verify` は入力原本も照合する。圧縮済みデータの確定専用の `finalize-saved` は、記録済みの監査・生成ID・点集合の同一性を照合し、原本の再読み込み・展開は行わない。整数XYZの復号検査は省略しない。

共有曲面SQLiteの検証メタデータには `saved_dem.method=generation-audits-and-saved-field-identity-v1`、`dem_retested_after_packing=false`、継承したレベル別の監査結果を記録する。`all_valid_pixels=true` は生成時の監査を含めて保証した結果であり、保存後に全画素を再検査したという意味ではない。従来の全画素再監査は小さなfixtureのテスト用照合として残す。

圧縮まで終わった未確定データは、再圧縮せず以下で同一性検査・確定を行える。全国実行では、同じ生成器による三地点の `qualify` を先に完了させる。完成済みSQLiteは上書きしない。

```powershell
& $engine finalize-saved --prepared build/terrain/national/run
```

特定の保存済みタイルと作業点の同一性は、原本を読み込まず、読み取り専用のローカルテストでも確認できる。

```powershell
$env:TERRAIN_IDENTITY_TEST_PREPARED = 'build/terrain/national/run'
$env:TERRAIN_IDENTITY_TEST_TILE = '12,3658,1547'
cargo test --locked --release --manifest-path terrain/gsi_dem/Cargo.toml --lib saved_tile_from_local_prepared_database -- --ignored --nocapture
```

## 提供範囲と言語

共通の [metadata](../../formats/metadata.md) に従い、実際の収録タイルから `coverage.geometry` と `coverage.finest.geometry` を生成する。全体は全 LOD の和集合、最も精細な範囲は収録タイルがある最大の `z` の範囲とする。分割後も各ファイルのタイルから再計算し、国・地域や言語の指定は保持する。GSI 地形の対象地域は `JP` とし、文字列を含まないため `language` は省略する。
