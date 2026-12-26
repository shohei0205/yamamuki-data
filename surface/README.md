# 地表データ

[リポジトリの README に戻る](../README.md) · [地表データの開発ガイド](docs/development.md)

地図に重ねて使う画像や標高をタイルに分け、SQLite ファイルに収録している。

| データセット | 収録内容 |
|---|---|
| [ESA WorldCover](esa_worldcover/README.md) | 日本全国の森林・水域・陰影 |
| [国土地理院の写真](gsi_photo/README.md) | ESA WorldCover と同じ範囲の衛星画像（非可逆 WebP）。ズーム別に選べる |
| [国土地理院の全国標高](gsi_elevation/README.md) | 標高のみを収録した可逆 WebP（z5〜z12） |

## データを取得して利用する

公開済みの地表データは、次の手順で取得して利用できる。

1. [リリース一覧](https://shohei0205.github.io/yamamuki-data/releases/?group=surface)で「地表」を選び、利用するデータセットと版を絞り込む。添付ファイルから、利用する SQLite に対応する `<SQLite の拡張子を除いた名前>.manifest.json` を取得する。タグと配布ファイル名は、各データセットの README を参照する。
2. manifest の `schemaVersion` とデータ本体の `dataSchemaVersion` に対応していることを確認する。
3. `downloadUrl` から SQLite を取得し、ファイルの `sizeBytes` と `sha256` を照合する。
4. [地表 SQLite の形式](#地表-sqlite-の形式)に従ってデータを読む。地図上で確認する場合は、[データビューワ](../viewer/README.md)の「地表を開く」でファイルを選ぶ。
5. データセットの README と manifest の `metadata.sources` で、出典表示と利用条件を確認する。

## 地表データの manifest

共通項目は [manifest フォーマットの「項目」](../formats/manifest.md#項目)、地表データの形式識別子とレイヤー別配布に使う項目は [山むき SQLite コンテナ仕様の「配布manifest」](../formats/sqlite.md#配布manifest)を参照する。

## 地表 SQLite の形式

ファイルの識別、データセット台帳、メタデータ、統合の決まりは [山むき SQLite コンテナ仕様](../formats/sqlite.md)にまとめている。地表画像のタイル座標・レベル・復号・合成方法は [地表画像の SQLite 形式](formats/sqlite.md)を参照する。
