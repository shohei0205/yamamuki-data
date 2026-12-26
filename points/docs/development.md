# 地点データの開発ガイド

[地点データの利用方法](../README.md) · [共通の開発ガイド](../../docs/development.md) · [公開ガイド](../../docs/publishing.md)

## 生成と公開

データの作成・公開方法は、[OSM 山頂](../osm-peaks/docs/development.md)・[GSI 山頂](../gsi-peaks/docs/development.md)・[ランドマーク](../landmarks/docs/development.md)・[国土地理院の湖沼・ダム](../gsi-lakes-dams/docs/development.md) の開発ガイドを参照する。スキーマのファイル名と対応する版は、各フォーマット文書に記載する。

公開 URL、ファイル名、元データの取得方法、公開時の件数基準はデータセットごとに定める。

Release 名と Git タグの扱いは、[共通の命名規則](../../docs/publishing.md#release名の規則)に従う。

生成する山頂 JSON は、外側の object と metadata を整形し、`points` の各地点を 1 行ずつ出力する。JSONL に似た改行形式だが、ファイル全体は通常の JSON として読み込める。

## 地点 JSON の形式を変更するとき

- 形式を変えたとき（任意の項目や種別を足すときも）は、同じ PR で `points/formats/` の文書と変更履歴、スキーマを更新する。公開した版の文書は消さない。
- 項目の取り方・収録する対象と重複の扱いは、データごとの README に書く。
- 地点ごとのグラフィックの SVG は、生成するときと公開する前に、内容と倍率を [graphics.py](../osm-peaks/scripts/graphics.py) で検査する。SVG の取得元・作成者・利用条件は、データごとの README に書く。
- タグを生成処理に組み込む方法と対応表の置き場所は、各データセットの開発ガイドに記載する。

## フォルダ構成

```text
points/
  docs/            開発ガイド
  README.md         地点データの一覧・共通形式
  viewer.html       地点データの共通ビューア
  tests/            共通処理・ビューアのテスト
  formats/          地点データ・カタログ・補足の形式説明と変更履歴
  schemas/          地点データ・カタログ・補足の版ごとのスキーマ
  osm-peaks/        OpenStreetMap の山頂データ
  gsi-peaks/        国土地理院の山頂データ
  landmarks/        ランドマークの地点 JSON と算出根拠
  gsi-lakes-dams/    湖面と堤頂線の原本と全国生成処理
```

## 変更の確かめ方

- [共通の確認](../../docs/development.md#変更の確かめ方)
- [OSM 山頂のテスト](../osm-peaks/docs/development.md#テスト)
- [国土地理院山頂のテスト](../gsi-peaks/docs/development.md#テスト)
- [ランドマークのテスト](../landmarks/docs/development.md#テスト)
- [国土地理院の湖沼・ダムのテスト](../gsi-lakes-dams/docs/development.md#テスト)

### 共通ビューアのテスト

このテストにはタイル領域・配信元境界からの図形生成、GeoJSON の対象範囲と言語の検証、通常・逐次読み込みと配布 manifest への保持も含む。`schemas/testdata/coverage-metadata.json` は地表の Rust 検証でも共用する。

共通ビューアの補足 JSON 解析・タグ編集・保存内容の検査と、全部入り地点 JSON の逐次読み書きのテストは `points/tests/` に置く。Python 3.12 と Node.js を使い、リポジトリ直下で次のコマンドを実行する。外部通信は行わない。Node.js がない場合は、Node.js を使うテストをスキップする。

```bash
python -m pip install -r points/requirements-geometry.txt
python -m unittest discover -s points/tests -v
```

CI の「共通：データ処理のテスト」（`.github/workflows/test.yml`）では、「地点 / 共通ビューア」ジョブで Python と Node.js を準備し、push・PR 時に実行する。山頂データの生成テストとは分けて確認する。
