# 国土地理院の写真

[地表データの一覧](../README.md) · [開発ガイド](docs/development.md)

地理院タイルの「写真」（`seamlessphoto`）から、日本周辺の衛星画像を取得する。z5〜8 は世界衛星モザイク画像、z9〜12 は全国ランドサットモザイク画像。z14 以上の空中写真は含まない。

[ESA WorldCover の全国版](../esa_worldcover/README.md)から各ズームの XYZ 座標だけを読み、同じ場所の JPEG を非可逆 WebP に変換して収録する。森林・水域・陰影の画像はコピーしない。写真はタイル全体を収録するため、レイヤーの設定に `completeTileExtent: true` を記録する。ビューワーの LOD が「自動」のときは、詳細な写真がない場所に親タイルの写真を拡大して表示する。どのズームにも写真がない場所は透明になる。

## 写真を開く

[リリース一覧の「地表」](https://shohei0205.github.io/yamamuki-data/releases/?group=surface)で「国土地理院の写真」を選び、[地表データの取得手順](../README.md#データを取得して利用する)に従う。

z5 から最大ズームまでを収録した 4 種類の SQLite がある。最大ズームは z9・z10・z11・z12 から選べる。例えば z12 まで使う場合は `gsi-photo-z12.sqlite3` と `gsi-photo-z12.manifest.json` を選ぶ。

[地表 SQLite 形式](../formats/sqlite.md)の版 1 を使う。データセット ID は `gsi-photo-japan`、レイヤーは `photo`（`rgb`）、画像は 256 × 256 の非可逆 WebP（encoding 2）。

画像の圧縮品質はレイヤーの `settings_json` にある `webpQuality` と出典の加工内容で確認できる。

## 出典とライセンス

出典は[地理院タイル（写真）](https://maps.gsi.go.jp/development/ichiran.html)。[国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)に従い、国土地理院に加えて、世界衛星モザイク画像の NASA LP DAAC・USGS EROS、Landsat8 画像の GSI・TSIC・GEO Grid/AIST・USGS、海底地形の GEBCO を明示する。表示には SQLite と manifest の `metadata.sources`、または配布物の `LICENSE.txt` にある帰属表示と加工内容を使う。
