# 国土地理院DEMの地形データ

[地形データの一覧](../README.md) · [開発ガイド](docs/development.md)

国土地理院の標高タイル（DEM10B）を基に、日本の山の起伏を 3D で表示するための地形データを収録している。

## 地形を表示する

[リリース一覧の「地形」](https://shohei0205.github.io/yamamuki-data/releases/?group=terrain)で「国土地理院の地形」を選び、[地形データの取得手順](../README.md#データを取得して利用する)に従う。

全国版の収録範囲は z6〜z13。最大ズームは z9〜z13 の 5 種類から選べる。ダウンロードした SQLite は[データビューワ](../../viewer/README.md#地形sqlite)で 3D 表示できる。

必要な区画だけ取得する場合は、`gsi-terrain-z13.range.bin` と `gsi-terrain-z13.range.manifest.json` を使う。z6〜z8 は z5 区画、z9〜z13 は z9 区画で取得できる。形式と取得手順は [範囲ダウンロード用アーカイブ形式](../../formats/range-archive.md)、ビューワーでの操作は [地表・地形の範囲ダウンロード](../../viewer/README.md#地表地形の範囲ダウンロード) を参照する。

## 提供範囲と言語

共通の [metadata](../../formats/metadata.md) に従い、実際の収録タイルから `coverage.geometry` と `coverage.finest.geometry` を生成する。全体は全 LOD の和集合、最も精細な範囲は収録タイルがある最大の `z` の範囲とする。GSI 地形の対象地域は `JP` とし、文字列を含まないため `language` は省略する。

## 出典とライセンス

- 国土地理院の [標高タイル](https://maps.gsi.go.jp/development/demtile.html)（DEM10B）を加工して作成。
- 利用条件は [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)。利用時は「地理院タイル（標高タイル）を加工して作成」と表示し、加工内容を明記する。
- データセットの `metadata.sources` と配布 `LICENSE.txt` にも出典・利用条件・帰属表示・加工内容を収録する。
