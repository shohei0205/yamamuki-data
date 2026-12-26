# 国土地理院 全国標高データ

[地表データの一覧](../README.md) · [開発ガイド](docs/development.md)

地理院タイルの DEM10B から全国の標高タイルを生成し、可逆 WebP で SQLite に収録する。

## 全国標高 SQLite の使い方

[リリース一覧の「地表」](https://shohei0205.github.io/yamamuki-data/releases/?group=surface)で「国土地理院の標高」を選び、[地表データの取得手順](../README.md#データを取得して利用する)に従う。

全国版の `gsi-elevation-z12.sqlite3` は z5〜z12 を収録する。最大ズームを z9・z10・z11 に絞った版もある。各 SQLite に対応する manifest と `LICENSE.txt` は同じ Release にある。

ファイル形式は[地表 SQLite の版 2](../formats/sqlite.md#標高の画素と変換式)。変換式の係数・基準標高・欠損値は標高レイヤーに記録する。ビューワの「地表を開く」で標高 SQLite を追加すると、色別標高・等高線・標高から計算する陰影を使える。

必要な区画だけ取得する場合は、`gsi-elevation-z12.range.bin` または `gsi-elevation-z12.range.manifest.json` を開く。[ビューワでの範囲ダウンロード](../../viewer/README.md#地表地形の範囲ダウンロード)

## 出典とライセンス

地理院タイル（標高タイル）を加工して作成。[データの説明](https://maps.gsi.go.jp/development/demtile.html)・[国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)。
