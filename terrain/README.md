# 地形データ

[リポジトリの README に戻る](../README.md) · [地形データの開発ガイド](docs/development.md)

山の形を再現するための標高データ。自由配置の制御点をXYZタイルに分け、自然近傍補間で連続した地表面を再構成する。

## データセット

| データセット | 内容 |
|---|---|
| [国土地理院DEM](gsi_dem/README.md) | 日本の標高タイルから作るz6〜z13の地形 |

## データを取得して利用する

1. [リリース一覧](https://shohei0205.github.io/yamamuki-data/releases/?group=terrain)で「地形」を選び、利用する版の添付ファイルから、目的の SQLite に対応する `.manifest.json` を取得する。
2. manifest の `schemaVersion` とデータ本体の `dataSchemaVersion` に対応していることを確認する。`downloadUrl` から SQLite を取得し、`sizeBytes` と `sha256` を照合する。
3. [データビューワ](../viewer/README.md)の「地形を開く」で SQLite を選ぶ。必要な区画だけを取得する場合は、同じリリースの `.range.manifest.json` を使う。[範囲ダウンロードの手順](../viewer/README.md#地表地形の範囲ダウンロード)
4. manifest の `metadata.sources` と添付の `LICENSE.txt` で、出典表示と利用条件を確認する。

## 共通形式

[山むきSQLiteコンテナ](../formats/sqlite.md) の `kind = 'terrain'`、`format_version = 1` を使う。地表・地点と同じSQLiteへ統合できる。現行ビューワで開ける構成は [統合 SQLite を開く](../viewer/README.md#統合-sqlite-を開く) を参照。[地形版1の完全な仕様](formats/sqlite.md) に座標、量子化、独立・差分BLOB、復号順序と表示方法を定める。

配布SQLiteには制御点、差分の親参照、復元後XYZのSHA-256を保存する。三角形一覧、描画メッシュ、Voronoi探索用GPU補助情報は保存しない。表示時に作る。

## 提供範囲と言語

[metadata](../formats/metadata.md) の `coverage.geometry` は全レベルのタイルを合わせた範囲、`coverage.finest.geometry` は最も細かいレベル（最大の `z`）のタイルがある範囲を示す。GSI 地形の対象地域は `JP` とし、文字列を含まないため `language` は省略する。
