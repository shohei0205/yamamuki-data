# 開発ガイド

[データの利用方法と出典](../README.md) · [公開ガイド](publishing.md)

## データを作る

| 開発ガイド | 生成・編集手順 | 検査・テスト |
|---|---|---|
| [地点](../points/docs/development.md) | [OSM 山頂](../points/osm-peaks/docs/development.md)・[国土地理院の山頂](../points/gsi-peaks/docs/development.md)・[ランドマーク](../points/landmarks/docs/development.md)・[湖沼とダム](../points/gsi-lakes-dams/docs/development.md) | [地点のテスト](../points/docs/development.md#変更の確かめ方) |
| [地表](../surface/docs/development.md) | [森林・水域・陰影](../surface/esa_worldcover/docs/development.md)・[写真](../surface/gsi_photo/docs/development.md)・[全国標高](../surface/gsi_elevation/docs/development.md) | [地表の検査](../surface/docs/development.md#変更の確かめ方) |
| [地形](../terrain/docs/development.md) | [国土地理院 DEM](../terrain/gsi_dem/docs/development.md) | [地形の検査](../terrain/docs/development.md#検査) |

データビューワのビルドとテストは[ビューワの開発ガイド](../viewer/docs/development.md)を参照する。

地点の補足 JSON 版3では、`points` の `add: true` で元データにない地点を追加できる。[地点ビューアの操作手順](../points/README.md#地点データをブラウザで確認する)と[補足データの形式](../points/formats/supplements-data.md)を参照する。

## フォルダ構成

```text
docs/              開発・公開の共通手順
viewer/            データビューワ
points/            地点データ（詳細は points/README.md）
surface/           地表データの生成・SQLite読取
terrain/           地形データの生成・圧縮・復号
formats/           データ種別に共通する metadata・manifest・SQLite の仕様
schemas/           データ種別に共通する manifest の版別スキーマ
release_tools/     データ種別共通の公開入口
LICENSES/          Release に添付するライセンスの本文
.github/workflows/ GitHub Actions の定義
```

データの種類ごとにフォルダを分け、内部の構成は各 README に記載する。Actions の定義は `.github/workflows/` に置く。

## 開発ルール

作業の進め方は [AGENTS.md](../AGENTS.md)、データセットの追加手順は [データセットを追加するとき](../AGENTS.md#データセットを追加するとき) を参照する。

## ブランチのマージ方針

作業ブランチから `main` に PR を作り、スカッシュマージで取り込む。GitHub のリポジトリ設定でスカッシュマージを許可し、`main` のブランチ保護で PR と必要な CI を要求する。

## 変更の確かめ方

以下はリポジトリのルートから実行する。手動公開入口のテストには Python 3.12 を使い、外部通信は行わない。

```bash
# 改行コードと BOM の確認
.github/scripts/check-text-format.sh

# 提供範囲の生成・検証に使う共通依存
python -m pip install -r points/requirements-geometry.txt

# データ種別共通の手動公開入口のテスト
python -m unittest discover -s release_tools/tests -v

# リリース一覧の表示と URL の復元（手元で Node.js、Playwright、Chromium を使う）
node --test release_tools/tests/releases.test.cjs
```

CI の「共通：文字形式の確認」はすべての PR で文字コード・改行を確認する。「共通：データ処理のテスト」（`.github/workflows/test.yml`）は push・PR・手動実行時に、共通の公開処理・地点の共通ビューア・データビューワ（Windows）・OSM 山頂・国土地理院山頂・地表SQLiteの公開手順・地形の形式とRust生成器を別のジョブで確認する。

データビューワの macOS 版も確認するのは、`main` への push と手動実行のときだけ。マージ前に確認するには、Actions で「共通：データ処理のテスト」を開き、対象のブランチを選んで実行する。

データ種別を追加するときもこのActionにジョブを追加する。必須チェックの `test` ジョブは各テストの結果を集約し、すべて成功した場合だけ成功する。ジョブを追加するときは `test` の依存先と結果確認にも追加する。

## Actions の構成

共通の確認・公開操作は「共通：」、データ固有の操作は「種類 / データ名：」でそろえる。種類全体に対する操作は「種類：」とする。テストの入口は1つにまとめ、内部のジョブを共通処理・データごとに分ける。生成は取得元や実行周期に応じてデータ別のActionにする。

| Action | 対象 |
|---|---|
| 共通：データ処理のテスト | 共通処理と各データのテスト |
| 共通：文字形式の確認 | 改行コードとBOM |
| 共通：Draft-release を試用公開 | 下書きを Pre-release として公開 |
| 地点 / ランドマーク：下書き Release 生成・検査 | [地点 JSON の圧縮と下書きの作成](../points/landmarks/docs/development.md#配布ファイルの生成と公開) |
| 地点 / 国土地理院の湖沼・ダム：下書き Release 生成・検査 | [原本の検査と下書き作成](../points/gsi-lakes-dams/docs/development.md#配布手順) |
| 共通：Pre-release を正式公開 | 試用版を正式公開。地点データは配布カタログも更新 |
| 地形：下書き Release 加工・検査 | [地形SQLiteの全復号・配布用Draft作成](../terrain/docs/development.md#地形データの公開) |
| 地表：下書き Release 加工・検査 | [ローカル生成物を加工・検査し、配布用Draftを作成](../surface/docs/development.md#地表データの公開) |
| データビューワ：下書き Release 生成・検査 | [Windows・macOS のビューワのDraftを生成](../viewer/docs/development.md#配布版の公開) |

データ固有のActionと操作手順は各READMEを参照する。

[下書きの準備と公開手順](publishing.md)
