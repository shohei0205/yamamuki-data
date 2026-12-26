# ESA WorldCover 日本全国の地表データ

[地表データの一覧](../README.md) · [開発ガイド](docs/development.md)

ESA WorldCover 2021 v200から森林・水域を作り、**国土地理院の標高タイル（DEM10B）から生成した陰影**を重ねる。ESAで分類済みの画素はその分類を使う。ESAの値が0の画素は、対応するz12の標高が正の場合は「その他」、それ以外は水域とする。出力は [山むきSQLiteコンテナ](../../formats/sqlite.md) と配布manifest。地表レイヤーの読み込み・描画は [地表画像のSQLite形式](../formats/sqlite.md) を参照する。

[ESA WorldCover](https://esa-worldcover.org/en/data-access) · [国土地理院の標高タイル](https://maps.gsi.go.jp/development/ichiran.html)

## 最大レベル別の配布

[リリース一覧の「地表」](https://shohei0205.github.io/yamamuki-data/releases/?group=surface)で「ESA WorldCover」を選び、[地表データの取得手順](../README.md#データを取得して利用する)に従う。

各 SQLite に森林・陰影・水域の 3 レイヤーを収録する。データセット ID は `esa-worldcover-japan`。

| 収録レベル | SQLite ファイル | manifest |
|---|---|---|
| z5〜z9 | `esa-worldcover-z9.sqlite3` | `esa-worldcover-z9.manifest.json` |
| z5〜z10 | `esa-worldcover-z10.sqlite3` | `esa-worldcover-z10.manifest.json` |
| z5〜z11 | `esa-worldcover-z11.sqlite3` | `esa-worldcover-z11.manifest.json` |
| z5〜z12 | `esa-worldcover-z12.sqlite3` | `esa-worldcover-z12.manifest.json` |

## 範囲ダウンロード用の配布ファイル

通常の SQLite に加えて `esa-worldcover-z12.range.bin` と `esa-worldcover-z12.range.manifest.json` を添付する。アーカイブは区画ごとの SQLite を連結したもので、森林・水域・陰影をまとめて収録する。z5〜z8 は z5 区画、z9〜z12 は z9 区画でまとめる。

索引とアーカイブの仕様は [範囲ダウンロード用アーカイブ形式](../../formats/range-archive.md) を参照する。ビューワーでの操作は [地表・地形の範囲ダウンロード](../../viewer/README.md#地表地形の範囲ダウンロード) を参照する。

## 対象地域と言語

新規に梱包する地表の共通 metadata には `coverage.regions: ["JP"]` を記録する。文字列の焼き込みはないため、既定では `language` を記載しない。形式は [共通 metadata](../../formats/metadata.md#対象地域と提供範囲) を参照する。

提供範囲は配布 SQLite に実際に収録されたタイルの領域から生成する。`coverage.geometry` は全レイヤー・全 LOD の和集合、`coverage.finest.geometry` は `tilePixels × 2^z` が最大になる解像度のタイルの和集合とする。空の宣言レベルは使わず、透明なタイルも収録行があれば含める。画素ごとの有効範囲を表すものではない。

## 全国データの収録内容

`esa-worldcover-japan` の収録設定例。描画順は台帳から読む。表のRGBA値はファイルに収録される参考値で、アプリは既定色として利用できる。

| レイヤーID | 描画順 | 設定 |
| --- | ---: | --- |
| `forest` | 0 | 4ビット相当。色 `[111,148,88,255]`、背景 `[224,216,196,255]` |
| `hillshade` | 10 | 中立値136、強度0.65。森林の色に適用し、水域の色には適用しない |
| `water` | 20 | 4ビット相当。色 `[114,172,204,255]`。濃度を透明度に使用 |

| レベル（実XYZズーム） | タイル寸法 |
| --- | ---: |
| z12 | 384 |
| z11 | 384 |
| z10 | 384 |
| z9 | 512 |
| z8 | 512 |
| z7 | 512 |
| z6 | 512 |
| z5 | 512 |

| レイヤーID | 圧縮 | 欠損行の扱い |
| --- | --- | --- |
| forest | 可逆WebPまたはPNG | 地表の色を描画しない |
| water | 可逆WebPまたはPNG | 水域を描画しない |
| hillshade | WebPまたはPNG | 中立値136を使う |

この表は全国データの照合例。タイルごとの画像形式は `surface_tiles.encoding` を使う。

- `10/906/404` は384×384。森林・水域・陰影のWebPが各1枚。
- `5/26/13` は512×512。森林・水域・陰影が各1枚。
- 収録された既定色を使う場合、森林濃度0、陰影136、水域濃度0の有効画素は背景色 `[224,216,196,255]`。水域濃度255の画素は `[114,172,204,255]`。森林タイルの行がなく、水域濃度0なら出力は透明。

## 出典とライセンス

| 用途 | 出典 | 利用条件 |
| --- | --- | --- |
| 森林・水域の分類、穴埋め、縮小による地表マスクの生成 | [ESA WorldCover 10 m 2021 v200](https://doi.org/10.5281/zenodo.7254221) | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| 地表分類の補助判定と陰影の生成 | [国土地理院の標高タイル](https://maps.gsi.go.jp/development/demtile.html)（DEM10BのPNG） | [国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（公共データ利用規約 第1.0版） |
| 河川・湖沼などの水域面と、森林の穴埋めに使う水域マスク | [国土地理院最適化ベクトルタイル](https://github.com/gsi-cyberjapan/optimal_bvmap) の z14 水域面（WA） | [国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html) |

公開地図に表示するときは、使用したレイヤーの出典と加工内容を示す。ESAの帰属表示は[配布元の案内](https://esa-worldcover.org/en/data-access#citation)に従う。

> © ESA WorldCover project 2021 / Contains modified Copernicus Sentinel data (2021) processed by ESA WorldCover consortium

国土地理院の出典は[地理院タイル一覧](https://maps.gsi.go.jp/development/ichiran.html)を示し、加工したことを明記する。

> 地理院タイル（標高タイル）を加工して作成

地理院の水域面を使った版では、次の出典も表示する。

> 国土地理院最適化ベクトルタイルを加工して作成

出典・帰属表示・利用条件・加工内容は、SQLiteの `datasets.metadata_json` 内の `sources` と、配布manifestの `metadata.sources` に記録する。利用・再配布時は出典ごとの利用条件を確認する。
