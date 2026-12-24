# 国土地理院の写真

[地表データの一覧](../README.md)に戻る

地理院タイルの「写真」（`seamlessphoto`）から、日本周辺の衛星画像を取得する。z5〜8 は世界衛星モザイク画像、z9〜12 は全国ランドサットモザイク画像。z14 以上の空中写真は含まない。

[ESA WorldCover の全国版](../esa_worldcover/README.md)から各ズームの XYZ 座標だけを読み、同じ場所の JPEG を非可逆 WebP に変換して収録する。森林・水域・陰影の画像はコピーしない。写真はタイル全体を収録するため、レイヤーの設定に `completeTileExtent: true` を記録する。ビューワーの LOD が「自動」のときは、詳細な写真がない場所に親タイルの写真を拡大して表示する。どのズームにも写真がない場所は透明になる。

## 生成

リポジトリのルートで Rust stable を使う。ESA WorldCover の配布ファイル `esa-worldcover-z12.sqlite3` を [地表の Release 一覧](https://shohei0205.github.io/yamamuki-data/releases/?group=surface) から取得し、`build/` に置く。まず通信せずに対象枚数を確認する。

```powershell
cargo build --release --locked --manifest-path surface/Cargo.toml -p surface-gsi-photo -p surface-tool
./surface/target/release/surface-gsi-photo build/esa-worldcover-z12.sqlite3
```

`--output` に新しいファイル名を指定すると取得を始める。試すときは `--max-zoom 9` を指定して z5〜9 に絞れる。配布用には z12 まで生成する。

```powershell
./surface/target/release/surface-gsi-photo build/esa-worldcover-z12.sqlite3 --output build/gsi-photo-z12.sqlite3
```

- 参照版 `20261112T164326Z-43261736372-1` の場合、z9 までで 558 枚、z12 までで 22,350 枚。取得先は `https://cyberjapandata.gsi.go.jp/xyz/seamlessphoto/{z}/{x}/{y}.jpg`。同時に複数のリクエストを送らず、毎回 0.25 秒以上待つ。
- `build/gsi-photo/cache` に保存した JPEG は再実行時に検査して再利用する。新しい写真に更新するときは `--cache` で別の保存先を指定する。
- 404 は収録せず、通信エラーやサーバー障害は 5 秒後と 15 秒後に再試行する。429 では停止する。中断後は同じコマンドで再開できる。
- [地表 SQLite 形式](../formats/sqlite.md)の版 1 を使う。データセット ID は `gsi-photo-japan`、レイヤーは `photo`（`rgb`）、画像は 256 × 256 の非可逆 WebP（encoding 2）。収録したタイルから提供範囲を計算し、画像の検査に成功してから出力する。

## 圧縮と容量

SQLite の上限は 300 MB（300,000,000 バイト）。まず WebP の品質 85 で全タイルを収録し、索引や提供範囲を含むサイズを調べる。上限を超えた場合は品質を 80、75、65、50 の順に下げ、その都度キャッシュの元の JPEG から作り直す。品質 50 でも収まらなければ、出力ファイルを残さずに終了する。

採用した品質はレイヤーの `settings_json` の `webpQuality` と出典の加工内容に記録する。ズーム別に分割するときは画像を再圧縮しない。取得した JPEG のキャッシュは上限に含まれない。

## SQLite への収録

Rust の `surface-gsi-photo` が写真を取得し、`surface-tool pack-photo` と共通の処理で SQLite に収録する。今回の対象座標のうち取得できたものだけを渡すため、キャッシュに残った範囲外の写真は入らない。

取得済みの写真から SQLite だけを作り直す場合は、キャッシュ直下に `[z, x, y]` を並べた JSON 配列を用意する。たとえば `[5, 28, 12]` は `5/28/12.jpg` を指す。z5 から上限（z9〜12）までの全ズームを含め、座標は重複させない。

```powershell
$version = [DateTime]::UtcNow.ToString("yyyyMMddTHHmmssZ")
cargo run --locked --release --manifest-path surface/Cargo.toml --bin surface-tool -- pack-photo build/gsi-photo-z12.sqlite3 $version build/gsi-photo/cache/tiles.json
```

## 配布

```powershell
$date = (Get-Item build/gsi-photo-z12.sqlite3).LastWriteTimeUtc.ToString("yyyy-MM-ddTHH:mm:ssZ")
./surface/scripts/prepare_release.ps1 -Dataset gsi_photo -Package all -Database build/gsi-photo-z12.sqlite3 -OutputDirectory build/gsi-photo-release -DataTimestamp $date
```

この操作でローカルに配布ファイルを用意する。下書きの作成と公開は[地表データの公開](../README.md#地表データの公開)を参照。配布 ID は `gsi-photo`。加工時に [release.json](release.json) に従い、z5 から各上限までを含む `gsi-photo-z9.sqlite3`・`z10`・`z11` を `gsi-photo-z12.sqlite3` から切り出す。各ファイルには同名の `.manifest.json` が付く。

## 確認

`cargo test --locked --release --manifest-path surface/Cargo.toml -p surface-gsi-photo -p surface-tool` を実行する。CI でも国土地理院には接続せず、座標の重複除去、再試行、キャッシュ、欠損、元の JPEG からの再圧縮、容量の上限、提供範囲、ズーム別の分割を確認する。

## 出典とライセンス

出典は[地理院タイル（写真）](https://maps.gsi.go.jp/development/ichiran.html)。[国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)に従い、国土地理院に加えて、世界衛星モザイク画像の NASA LP DAAC・USGS EROS、Landsat8 画像の GSI・TSIC・GEO Grid/AIST・USGS、海底地形の GEBCO を明示する。表示には SQLite と manifest の `metadata.sources`、または配布物の `LICENSE.txt` にある帰属表示と加工内容を使う。
