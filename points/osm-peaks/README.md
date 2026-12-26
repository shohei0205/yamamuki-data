# OpenStreetMap の山頂データ (osm-peaks)

[地点データの一覧](../README.md) · [開発ガイド](docs/development.md)

全国の山頂と火山の名前、位置、標高を収録している。

[配布ファイルと取得先](#置き場所) · [地点データの取得手順](../README.md#データを取得して利用する) · [出典とライセンス](#出典とライセンス)

## 配るもの

Geofabrik の日本全国の OSM データから、`natural=peak` または `natural=volcano` の名前付きノードを抽出する。ロシア極東の PBF から国後島・択捉島・色丹島・歯舞群島の範囲にある同じ条件のノードも補い、`osm-peaks.json.gz` 1 ファイルにまとめる。way・relation と名前のないノードは含めない。収録する地点の `type` は山頂を表す `peak` とし、火山ノードも同じ種別で出力する。名前は前後の空白を除き、日本 PBF では `name:ja`、`name` の順に使う（`name:ja` だけのノードも含む）。日本以外の PBF では、空欄でない `name:ja` があるノードだけを収録し、その値を名前に使う。

新規生成する山頂データには `metadata.coverage.regions: ["JP"]` と `metadata.language: "ja"` を記載する。提供範囲は Geofabrik の `japan.poly` から生成し、北方領土の追加抽出を行う場合は `regions.json` の 4 地域の抽出範囲を結合する。山が存在しない部分も取得対象に含め、地点の外接矩形は使わない。形式は [共通 metadata](../../formats/metadata.md#対象地域と提供範囲) を参照する。

追加範囲は [regions.json](regions.json) の島ごとの矩形（西端の経度、南端の緯度、東端の経度、北端の緯度の順）で指定する。国名や行政境界のタグでは判定しない。尖閣諸島は既存の日本 PBF の収録分を使い、日本語名のない地点の名前は推測して補わない。

複数の取得元に同じ OSM ID があれば、ノードの版、編集日時の順で新しい方を使う。

地点 JSON の項目と制約は [地点データフォーマット](../formats/data.md) を参照する。

### 地点ごとの出典情報

各地点の `provenance` に取得元・元資料の分類・標高の出典を記録する。形式と制約は [地点データフォーマット](../formats/data.md#地点ごとの出典情報)を参照する。

| 項目 | 値 |
|---|---|
| `dataSource` | `osm`（OpenStreetMap） |
| `classification` | 元ノードのタグに応じて `natural=peak` または `natural=volcano` |
| `elevationSource` | `ele` から標高を取得できた場合は `osm`、未登録・解釈できない場合は項目を省略 |

`classification` は OSM の元の分類を保持する。共通の地点種別 `type` は、どちらも `peak` とする。名前・読み・別名・タグの補正では元の出典情報を保持する。標高を補正した場合は `elevationSource` を `supplement`（補足による補正）にし、削除した場合は省略する。補足の出典一覧は manifest の `metadata.sources` に記録する。

### ID の作り方と維持方針

地点 JSON 版6の `id` は `osm:<ノード番号>` とする（例: `osm:123456`）。`osmId` は使用しない。他の地点との関連付けには `relatedIds` を使う。山頂版と名前付きノードの全部入り版では、同じノードに同じ ID を使う。版5以前の `id` は接頭辞のない数値文字列。

同じ OSM ノードなら、名前や位置が更新されても ID を維持する。OSM 上で別のノードに置き換わると、同じ山でも ID が変わる。[地点データの共通仕様](../formats/data.md#id-とデータセット)に従い、ID の維持は努力義務とし、永続性を保証しない。

## 置き場所

| 配布先 | manifest の取得方法 |
|---|---|
| 正式版 | [正式 Release 一覧](https://github.com/shohei0205/yamamuki-data/releases?q=%22osm-peaks-%22+draft%3Afalse+prerelease%3Afalse)（Pre-release を除く）から `osm-peaks-<version>` の版を選び、`https://github.com/shohei0205/yamamuki-data/releases/download/<タグ>/manifest.json` を固定して取得する。本文の先頭に「## 要確認」がある Release は選ばない。 |
| 試用版（Pre-release） | Pre-release として公開した Release に添付された `manifest.json` を使う |

データ本体（`osm-peaks.json.gz`）は manifest の `downloadUrl` から取得する。正式版を切り替えるときは、利用する側で固定した Release のタグを更新する。リポジトリ全体の `releases/latest` は使わない。

正式版の [Pages manifest](https://shohei0205.github.io/yamamuki-data/points/osm-peaks/manifest.json) と公開履歴は、確認済みデータの公開・復旧で更新する。アプリは利用する正式版の Release を選び、添付の manifest を参照する。

[Releases](https://github.com/shohei0205/yamamuki-data/releases) に `manifest.json` と `osm-peaks.json.gz` を添付する。[旧開発版の manifest](https://shohei0205.github.io/yamamuki-data/points/osm-peaks-dev/manifest.json) は、従来の取得先を直接読む開発ビルド向けに保持する。この参照先の更新は終了し、新しい試用版は Release に掲載する。過去の版は「公開履歴」を参照する。

manifest の項目・型は [リポジトリ共通の manifest.json](../../formats/manifest.md) を、形式の版ごとの説明と変更履歴は [地点データフォーマット](../formats/data.md) を参照する。版4 のときの配り方（`peaks/`・`peaks-<version>`・`japan-mountains.json.gz`）は [版4の旧形式データ](#版4の旧形式データ) にある。

山頂データでは次の値・取得方法を使う。

| 項目 | 山頂データでの値・取得方法 |
|---|---|
| `version` | 生成時の UTC 日時・Actions 実行 ID・再実行番号を連結 |
| `fileName` | `osm-peaks.json.gz` |
| `downloadUrl` | 新しい版は `osm-peaks-<version>`、公開済みの旧開発版は `osm-peaks-dev-<version>` の Release の gzip ファイル |
| `pointCount` | 収録した名前付き山頂ノードの件数 |
| `dataTimestamp` | 配布データを生成した UTC 日時。PBF の基準日時とは区別する |
| `metadata.sources` の `OpenStreetMap（日本・Geofabrik 配布）` の `latestTimestamp` | 収録する山頂ノードの OSM 最終編集日時の最大値。収録対象外のノードは集計しない |
| `metadata.sources` の `OpenStreetMap（日本・Geofabrik 配布）` の `source` | 実際に取得・検証した日付付き全国 PBF の URL。latest 指定でも確定した日付付き URL を記録 |
| `metadata.sources` の `OpenStreetMap（日本・Geofabrik 配布）` の `license` | `ODbL-1.0` |
| `metadata.sources` の `OpenStreetMap（日本・Geofabrik 配布）` の `attribution` | `© OpenStreetMap contributors` |

山頂データは正式版と開発版の参照先を分ける。Pages に掲載された地点データの一覧は [地点カタログ](../README.md#公開データのカタログ) を参照する。リポジトリ全体の `releases/latest` は使わない。

開発版として公開済みの Release は Pre-release のまま残す。アプリで配布先を選ぶときの扱いは [地点カタログの説明](../README.md#公開データのカタログ) を参照する。

### アプリ用データと確認・編集用の添付

アプリは `manifest.json` の参照先から、補足適用済みの `osm-peaks.json.gz` を取得する。アプリ側で補足をマージする必要はない。確認・編集や再現のため、補足適用前のオリジナルと補足 JSON も同じ Release に配布する。

| データ JSON | manifest | 内容 |
|---|---|---|
| `osm-peaks.json.gz` | `manifest.json` | 補足適用済みの地点データ。原本と補足の出典を保持する |
| `osm-all-points.json.gz` | `osm-all-points-manifest.json` | 参考用。補足済みの山頂と、山頂以外の名前付きノード |
| `osm-peaks-source.json.gz` | `osm-peaks-source-manifest.json` | 補足適用前のオリジナル地点データ |
| `supplements.json.gz` | `supplements-manifest.json` | タグ・名称・読み・別名の補正、配布除外を指定する補足データ |

同じ Release に、利用条件のファイル `LICENSE.txt`（データ全体のライセンス・出典ごとの帰属表示・作成者）と ODbL 1.0 の本文 `ODbL-1.0.txt` も添付する。`manifest.json` の `licenseUrl` は `LICENSE.txt` を指す。

各 manifest は [共通の manifest フォーマット](../../formats/manifest.md) に従い、それぞれが指す JSON の `metadata` をそのままコピーする。地点 JSON の形式は [地点データフォーマット](../formats/data.md)、補足 JSON の形式は [補足データフォーマット](../formats/supplements-data.md) を参照する。

### 公開履歴

Pages に掲載した履歴は、正式版の [history.json](https://shohei0205.github.io/yamamuki-data/points/osm-peaks/history.json) と開発版の [history.json](https://shohei0205.github.io/yamamuki-data/points/osm-peaks-dev/history.json) に保存する。履歴には、Pages に掲載した版を記録する。項目と記録のタイミングは [共通の公開履歴](../../docs/publishing.md#公開履歴) を参照する。

### 版4の旧形式データ

新しいアプリではこの旧形式を使わず、現行の地点データを利用する。

| 項目 | 内容 |
|---|---|
| 最新版の manifest | `https://shohei0205.github.io/yamamuki-data/peaks/manifest.json`（正式版。内容は `{"schemaVersion": 999}`）。開発版の `peaks-dev/` は新しく作らない |
| Release のタグ | `peaks-<version>`（正式版）、`peaks-dev-<version>`（開発版） |
| データ本体のファイル名 | `japan-mountains.json.gz` |
| ライセンス | ODbL-1.0、© OpenStreetMap contributors |

版4のデータは生成しない。公開済みのReleaseは保持する。`peaks/manifest.json` は `{"schemaVersion": 999}` を返す互換用のファイルとして配置する。

版4だけを読むアプリは、形式の版から非対応と判断できる。通信失敗と区別できるよう、互換用のmanifestは削除しない。

収録するのは OSM の `natural=peak` または `natural=volcano` の名前付きノード。way・relation と名前のないノードは含めない。名前・標高・読み・別名・解説リンクの取り方は「配るもの」の OSM タグの説明を参照する。JSON 本体の制約は [地点データの変更履歴の版4](../formats/data.md#版42026-10-0326) にある。

Pages の `peaks/` の manifest・履歴は、版4 だけを読むアプリに更新を促すために残す。新しい正式版の公開でも、既存の互換データを引き継いで同じ内容を配置する。osm-peaks の更新で互換データを上書きしない。互換データは地点カタログには含めない。存在しない互換データを新たに作成することはない。

## 収録タグ

以下のタグを補足 JSON に収録する。

| タグ | 読み | 記録 |
|---|---|---|
| 日本百名山 | にほんひゃくめいざん | [日本百名山の作成手順と採用地点](notes/日本百名山.md) |

## 出典とライセンス

| 用途 | 出典 |
|---|---|
| 山頂の一覧・山名・読み・別名・座標・標高・分類 | [OpenStreetMap](https://www.openstreetmap.org/) の名前付きノード。Geofabrik の [日本全国の PBF](https://download.geofabrik.de/asia/japan.html) から抽出する |
| Wikipedia・Wikidata へのリンク | OpenStreetMap ノードの `wikipedia`・`wikidata` タグ |
| 日本百名山の山名一覧 | [Wikipedia「日本百名山」](https://ja.wikipedia.org/w/index.php?title=日本百名山#著書順の山の一覧)（CC BY-SA 4.0）。帰属表示・加工内容は補足 JSON の `metadata.sources` を参照 |
| 日本百名山の地点照合・名称・読み・別名の補正 | 国土地理院の山岳一覧・最適化ベクトルタイル・自然地名を加工して作成（[PDL-1.0](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)）。元資料・帰属表示・加工内容は補足 JSON の `metadata.sources` を参照 |

OpenStreetMap 由来のデータは **© OpenStreetMap contributors** を表示し、[Open Database License（ODbL）1.0](https://opendatacommons.org/licenses/odbl/1-0/) に従って利用・再配布する。[OpenStreetMap の著作権とライセンス](https://www.openstreetmap.org/copyright)を参照する。

出典・利用条件の一覧は、[ルート README のライセンス](../../README.md#ライセンス)を参照する。
