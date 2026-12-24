# manifest フォーマット

[リポジトリの README に戻る](../README.md)

## 概要

このリポジトリで配布する各データセットに共通する、UTF-8（BOM なし）の JSON オブジェクト。データ本体の取得先・大きさ・ハッシュ・出典を記載する。データ本体の構造は種類ごとの仕様に従い、地点データは [points/README.md](../points/README.md#地点-json-の形式) に記載する。過去版との差分と仕様は「変更履歴」にまとめる。

共通スキーマはデータ種別ごとの追加項目を許可する。

`format` の検査を有効にした検証ツールを使う。日時の前後関係・本体のサイズ・ハッシュ・件数・取得 URL と Release の一致は JSON Schema では照合できないため、公開処理で別途検証する。

### JSON の整形

配布 JSON は、定義済みのフィールドを各仕様書の項目表の順に、未定義の追加フィールドをその末尾の辞書順に並べる。配列の要素順は変えず、座標の組 `[経度, 緯度]` は1行にまとめる。フィールドの順序や空白に意味はなく、読み手はキー名で参照する。

生成処理とビューワーは [共通の項目順](json-field-order.json) を使う。項目表の順を変える場合はこの定義も更新する。metadata・地点・補足の内部は、それぞれの仕様書の項目表に従う。

## 版について

manifest 自体の版は `schemaVersion` で確認する。現行版は `6`。データ本体の形式は `dataSchemaFormat`、版は `dataSchemaVersion` に記載し、manifest の版とは独立して管理する。

版内の変更は `版1.1` のように小数点以下で区別する。小数点以下は文書上の番号で、JSON の版の値には含めない。

項目表の「版の履歴」は、フィールドの追加や変更があった版を示す。スキーマは版ごとに分けて管理する。

| 形式の版 | 機械検証用スキーマ | 規格 |
|---|---|---|
| 6 | [manifest-v6.schema.json](../schemas/manifest-v6.schema.json) | JSON Schema Draft 2020-12 |
| 5 | [manifest-v5.schema.json](../schemas/manifest-v5.schema.json) | JSON Schema Draft 2020-12 |
| 1〜4 | スキーマなし。変更履歴を参照 | — |

## 項目

| 項目 | JSON の型 | 必須 | 内容・制約 | 版の履歴 |
|---|---|---|---|---|
| `schemaFormat` | string | 必須 | JSON の形式の識別子。`yamamuki-manifest` 固定。他の形式と区別する | [版6] 追加 |
| `schemaVersion` | integer | 必須 | JSON の形式の版。現行版は `6` | [版1] 追加 |
| `dataSchemaFormat` | string | 必須 | データ本体の形式識別子。地点は `yamamuki-points`、補足は `yamamuki-point-supplements`、SQLiteコンテナは `yamamuki-sqlite`。manifest 自身の `schemaFormat` とは独立 | [版6] 追加 |
| `dataSchemaVersion` | integer | 必須 | データ本体のスキーマの版。正の整数。manifest の `schemaVersion` と独立して管理する | [版5] 追加<br>[版6] 必須化 |
| `name` | string | 任意 | データセットの表示名 | [版5] 追加 |
| `version` | string | 必須 | データセットの配布版。英数字で始まり、英数字・ピリオド・ハイフン・下線で構成する | [版1] 追加 |
| `downloadUrl` | string | 必須 | この版のデータ本体を取得する HTTPS URL | [版4] 追加 |
| `licenseUrl` | string | 任意 | データ本体と同じ Release に添付した利用条件のファイル `LICENSE.txt` の HTTPS URL。データ全体のライセンス、出典ごとの帰属表示、作成者を記載する | [版6.1] 追加（#91） |
| `fileName` | string | 必須 | パス区切りと空白を含まない、空でない配布ファイル名。共通スキーマでは拡張子を制限しない。各データ形式で定める拡張子は、JSONのgzipが `.gz`、SQLiteが `.sqlite3` | [版1] 追加<br>[版6.2] 共通の拡張子制限を撤廃 |
| `sha256` | string | 必須 | 配布ファイルそのものの SHA-256。小文字の16進数64文字 | [版1] 追加 |
| `sizeBytes` | integer | 必須 | 配布ファイルのバイト数。正の整数 | [版1] 追加 |
| `uncompressedSizeBytes` | integer | 必須 | 展開後のデータ本体のバイト数。正の整数。SQLiteは `sizeBytes` と同じ値 | [版1] 追加 |
| `dataTimestamp` | string | 必須 | manifest が指す配布データを生成した日時。UTC の ISO 8601（例: `2026-10-14T03:00:00Z`）。元データの編集日時・取得日時・Release の公開日時ではない | [版6] 追加 |
| `metadata` | object | 必須 | データ本体の共通メタデータ。JSONは `metadata` をそのままコピーする。SQLiteはコンテナ仕様に従う。型・構造・制約は [metadata フォーマット](metadata.md) を参照。 | [版6] 追加 |
| `surface_layers` | array | 地表で任意 | 地表レイヤーを描画順に並べたオブジェクトの配列。各要素の文字列 `id` と `role` は SQLite の `surface_layers` と同じ値 | [版6] 追加 |
| `coverageSource` | object | 任意 | 提供範囲を作成した根拠の記録。`kind` により構造が異なり、読み手は解釈する必要がない。範囲の判定には `metadata.coverage` を使う | [版6.3] 追加（Issue #99） |
| `pointCount` | integer | 廃止 | 版5の地点件数（必須）。版6では `metadata.pointCount` に移動する | [版1] 元の項目を追加<br>[版5] `mountainCount` から改名<br>[版6] 直下の項目を廃止 |
| `latestPointTimestamp` | string または null | 廃止 | 版5の収録地点の最終編集日時の最大値（任意）。版6では `metadata.sources[].latestTimestamp` に移動する | [版3] 元の項目を追加<br>[版5] `latestMountainTimestamp` から改名し任意化<br>[版6] 直下の項目を廃止 |
| `sourceTimestamp` | string | 廃止 | 版5以前の元データ全体の基準日時。版6では廃止。配布データの生成日時は `dataTimestamp` に記載する | [版1] 追加<br>[版5] 必須から任意に変更<br>[版6] 直下の項目を廃止 |
| `sourceUrl` | string | 廃止 | 版5以前の元データの取得・参照 URL。版6では `metadata.sources[].source` に記載する | [版1] 追加<br>[版3.1] 日付付き URL に変更<br>[版5] 必須から任意に変更<br>[版6] 廃止 |
| `license` | string | 廃止 | 版5以前のデータセットの利用条件（必須）。版6では `metadata.sources[].license` に記載する | [版1] 追加<br>[版6] 廃止 |
| `attribution` | string | 廃止 | 版5以前の出典表示（必須）。版6では `metadata.sources[].attribution` に記載する | [版1] 追加<br>[版6] 廃止 |
| `supplementSources` | object | 廃止 | 版5の補足の出典一覧（任意）。版6では元データの出典とともに `metadata.sources` に統合する | [版5] 追加<br>[版6] 廃止 |
| `datasetId` | string | 地表・地形の範囲配布で必須 | 区画 SQLite の `datasets.id` と同じデータセット識別子 | [版6] 追加 |
| `rangeIndex` | object | 地表・地形の範囲配布で必須 | アーカイブに内蔵した索引の位置・サイズ・ハッシュ・圧縮方式。構造は [範囲配布の索引](#範囲配布の索引) を参照 | [版6] 追加 |

地点データ版6では、地点 JSON の `metadata` を manifest の `metadata` にそのままコピーする。出典・タグ・件数・更新日時もこの object 内で保持する。地点用スキーマ `#/$defs/pointManifest` は `metadata.pointCount` を必須とし、その型と最小値は [共通 metadata スキーマ](../schemas/metadata-v1.schema.json) の正の整数の定義を使う。地点文書の構造は [地点データフォーマット](../points/formats/data.md) を参照する。

### 提供範囲の作成根拠

`coverageSource` は manifest 最上位の任意の補助情報で、取得元・ハッシュ・加工方法などを記録する。必須の共通構造は定めず、記録する項目は `kind` ごとに異なる。読み手はこの object や未知の `kind` を解釈せずに読み飛ばせる。国・地域と提供範囲の図形は、[共通 metadata](metadata.md#対象地域と提供範囲) の `metadata.coverage` を参照する。

| `kind` | 現在記録している内容 |
|---|---|
| `geofabrik-poly` | Geofabrik の境界ファイルの URL・SHA-256・サイズ・取得日時と、追加抽出範囲 |
| `jcg-concept-map-trace` | 海上保安庁の概念図の取得元・画像のハッシュ、保存したトレースと図形のハッシュ、位置合わせの係数・加工方法・出典 |

### 補足ファイル単体の配布

補足ファイルを単体で配布するときも、この文書の共通 manifest 形式を使う。`dataSchemaVersion` は補足 JSON 本体の版とし、取得先・サイズ・ハッシュは配布する補足ファイルの値を記載する。`metadata` は補足 JSON の `metadata` をそのままコピーする。

### データ形式の追加と識別

`dataSchemaFormat` ごとのデータ形式の追加だけなら、manifest の `schemaVersion` は上げない。データ本体の形式と版は `dataSchemaFormat` と `dataSchemaVersion` で識別し、読み手は未対応の形式を扱わない。既存形式の項目・制約・意味は維持する。共通の `fileName` は拡張子を制限せず、拡張子や圧縮方法はデータ形式ごとに定める。

### SQLiteファイルの配布

SQLiteも共通manifest版6を使う。データ本体はSQLiteファイルを直接配布し、`dataSchemaVersion` と `metadata` の対応は [山むきSQLiteコンテナ仕様](sqlite.md#配布manifest) を参照する。地表の収録レイヤーは `surface_layers` で確認できる。この項目名は SQLite のテーブル名に合わせている。ズームは SQLite のテーブルから取得する。

[国土地理院の写真](../surface/gsi_photo/README.md)では、`datasets[].id` は `gsi-photo-japan`、`datasets[].formatVersion` は `1`。`surface_layers` は単一 SQLite 版と範囲配布版のどちらも `[{"id":"photo","role":"rgb"}]` となる。圧縮品質は [地表 SQLite のレイヤー設定](../surface/formats/sqlite.md#全国データの収録例)に記録する。

### 範囲配布の索引

地表・地形の `*.range.manifest.json` は、上記の共通 manifest 版6を使う。地表は `dataSchemaFormat: "yamamuki-surface-range"`、地形は `dataSchemaFormat: "yamamuki-terrain-range"` とし、`dataSchemaVersion` は地表・地形ともに `1`。

`fileName` と `downloadUrl` は同じ Release に添付する `*.range.bin` を指す。`sizeBytes` と `sha256` は、内蔵索引と末尾の 16 バイトを含むアーカイブ全体を対象とする。アーカイブはファイル全体を圧縮しないため、`uncompressedSizeBytes` は `sizeBytes` と同じ値。`name`、`version`、`dataTimestamp`、`metadata` は元の全国 SQLite の manifest とそろえる。

共通項目に加え、`datasetId` に区画 SQLite の `datasets.id` と同じ値を記録する。地表の `surface_layers` には、収録した全区画のレイヤーを単一 SQLite と同じ形式で記載できる。区画表はアーカイブに内蔵し、manifest の `rangeIndex` には取得に必要な次の項目を記録する。

| 項目 | JSON の型 | 内容 |
|---|---|---|
| `offset` | integer | アーカイブの先頭を 0 とした索引の開始バイト位置 |
| `sizeBytes` | integer | 圧縮後の索引のバイト数。正の整数 |
| `sha256` | string | 圧縮後の索引の SHA-256。小文字の 16 進数 64 文字 |
| `encoding` | string | `gzip` 固定 |

`rangeIndex.offset + rangeIndex.sizeBytes + 16` はアーカイブ全体の `sizeBytes` と一致する。取得時は、アーカイブの該当バイト範囲を 1 回の HTTP Range で読み、サイズと SHA-256 を確認してから gzip を展開する。索引の内容は [内蔵索引のデータ構造](range-archive.md#内蔵索引のデータ構造) を参照する。

## 読み込みと検証

現行形式では、各 object に未知の項目を許可し、読み手はそれを解釈しない。既知の項目の型・必須条件・重複などの制約は維持する。

利用するアプリは対応する `schemaVersion` を確認し、`downloadUrl` から本体を取得する。取得したファイルの `sizeBytes` と `sha256` を照合し、gzipの場合は展開後の `uncompressedSizeBytes` も照合する。SQLiteの場合は両サイズが一致することを確認する。データ種別ごとの件数なども各仕様に従って照合する。地点データの件数は、manifest 版4では `mountainCount`、版5では `pointCount`、版6では `metadata.pointCount` を使う。通信や検証に失敗した場合は保存済みデータを維持する。

データセットと正式版・開発版ごとに最新版の manifest の URL を分ける。Release に添付する manifest と最新版として配置する manifest は同じ内容を使い、公開済みの版の本体は差し替えない。公開先の URL・Release タグ・ファイル名は各データセットの資料に記載する。

スキーマファイルは種類ごとに保存する。データ種別に共通する manifest は `schemas/manifest-v<版>.schema.json` に置き、データ本体などのスキーマはデータ種別のフォルダ（地点データは `points/schemas/`）に置く。それぞれ必要なときに独立して版を上げ、公開済みの版は原則変更しない。

## JSON の例

版5・版4は公開済み Release を基に、任意項目を補った説明用の例。版1〜3.1は版4の例を基に、履歴で確認できる項目の差を示した説明用の例で、実在する Release の manifest ではない。

### 版6

構造を示す例。サイズ・ハッシュは説明用の値。

```json
{
  "schemaFormat": "yamamuki-manifest",
  "schemaVersion": 6,
  "dataSchemaFormat": "yamamuki-points",
  "dataSchemaVersion": 6,
  "name": "見本の地点データ",
  "version": "example-v6",
  "fileName": "sample-points.json.gz",
  "downloadUrl": "https://example.com/releases/example-v6/sample-points.json.gz",
  "licenseUrl": "https://example.com/releases/example-v6/LICENSE.txt",
  "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
  "sizeBytes": 1000,
  "uncompressedSizeBytes": 5000,
  "dataTimestamp": "2026-10-15T00:00:00Z",
  "metadata": {
    "sources": [
      {
        "source": "見本の地名資料 https://example.com/source",
        "license": "CC BY 4.0 https://creativecommons.org/licenses/by/4.0/",
        "attribution": "見本資料の著作者",
        "changes": "地点名・座標・標高を抽出",
        "latestTimestamp": "2026-10-14T00:00:00Z",
        "name": "元資料"
      },
      {
        "source": "見本の山名一覧 https://example.com/supplement",
        "license": "CC0-1.0",
        "attribution": "見本の補足資料の作成者",
        "changes": "読み・別名・タグを追加",
        "latestTimestamp": "2026-10-14T01:00:00Z",
        "name": "補足資料"
      }
    ],
    "tags": [
      {
        "name": "日本百名山",
        "nameReading": "にほんひゃくめいざん"
      }
    ],
    "pointCount": 1
  }
}
```

### 版6の地表SQLite

```json
{
  "schemaFormat": "yamamuki-manifest",
  "schemaVersion": 6,
  "dataSchemaFormat": "yamamuki-sqlite",
  "dataSchemaVersion": 1,
  "name": "見本の地表データ",
  "version": "20261113T010203Z-12345-1",
  "fileName": "sample-surface-z9.sqlite3",
  "downloadUrl": "https://example.com/releases/sample-surface-20261113T010203Z-12345-1/sample-surface-z9.sqlite3",
  "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
  "sizeBytes": 1000,
  "uncompressedSizeBytes": 1000,
  "dataTimestamp": "2026-11-10T03:22:17Z",
  "metadata": {
    "sources": [
      {
        "name": "元資料",
        "source": "https://example.com/source",
        "license": "CC BY 4.0",
        "attribution": "見本資料の著作者",
        "changes": "森林と水域のタイルを作成"
      }
    ]
  }
}
```

### 版5

```json
{
  "schemaVersion": 5,
  "dataSchemaVersion": 5,
  "name": "山頂",
  "version": "20261007T071401Z-37585754546-1",
  "fileName": "osm-peaks.json.gz",
  "downloadUrl": "https://github.com/shohei0205/yamamuki-data/releases/download/osm-peaks-20261007T071401Z-37585754546-1/osm-peaks.json.gz",
  "sha256": "01c732e53edd96840111cd17361f2a4d5484e1c2887606663c554377047ee7ee",
  "sizeBytes": 505256,
  "uncompressedSizeBytes": 3203003,
  "pointCount": 14035,
  "sourceTimestamp": "2026-10-06T20:21:06Z",
  "latestPointTimestamp": "2026-10-06T19:13:49Z",
  "sourceUrl": "https://download.geofabrik.de/asia/japan-261006.osm.pbf",
  "license": "ODbL-1.0",
  "attribution": "© OpenStreetMap contributors",
  "supplementSources": {
    "補足資料": {
      "source": "見本の資料 https://example.com/supplement",
      "license": "CC0-1.0",
      "attribution": "見本資料の作成者",
      "changes": "山名・読み・別名を抽出"
    }
  }
}
```

### 版4

```json
{
  "schemaVersion": 4,
  "version": "20261007T084736Z-37595744056-1",
  "fileName": "japan-mountains.json.gz",
  "downloadUrl": "https://github.com/shohei0205/yamamuki-data/releases/download/peaks-20261007T084736Z-37595744056-1/japan-mountains.json.gz",
  "sha256": "7c327218a36e23da35c19cc6b032723d6e036f0a343ed319e37de06f70017b8c",
  "sizeBytes": 451248,
  "uncompressedSizeBytes": 2751355,
  "mountainCount": 14035,
  "sourceTimestamp": "2026-10-06T20:21:06Z",
  "latestMountainTimestamp": "2026-10-06T19:13:49Z",
  "sourceUrl": "https://download.geofabrik.de/asia/japan-261006.osm.pbf",
  "license": "ODbL-1.0",
  "attribution": "© OpenStreetMap contributors"
}
```

### 版3.1

```json
{
  "schemaVersion": 3,
  "version": "20261007T084736Z-37595744056-1",
  "fileName": "japan-mountains.json.gz",
  "sha256": "7c327218a36e23da35c19cc6b032723d6e036f0a343ed319e37de06f70017b8c",
  "sizeBytes": 451248,
  "uncompressedSizeBytes": 2751355,
  "mountainCount": 14035,
  "sourceTimestamp": "2026-10-06T20:21:06Z",
  "latestMountainTimestamp": "2026-10-06T19:13:49Z",
  "sourceUrl": "https://download.geofabrik.de/asia/japan-261006.osm.pbf",
  "license": "ODbL-1.0",
  "attribution": "© OpenStreetMap contributors"
}
```

### 版3

```json
{
  "schemaVersion": 3,
  "version": "20261007T084736Z-37595744056-1",
  "fileName": "japan-mountains.json.gz",
  "sha256": "7c327218a36e23da35c19cc6b032723d6e036f0a343ed319e37de06f70017b8c",
  "sizeBytes": 451248,
  "uncompressedSizeBytes": 2751355,
  "mountainCount": 14035,
  "sourceTimestamp": "2026-10-06T20:21:06Z",
  "latestMountainTimestamp": "2026-10-06T19:13:49Z",
  "sourceUrl": "https://download.geofabrik.de/asia/japan-latest.osm.pbf",
  "license": "ODbL-1.0",
  "attribution": "© OpenStreetMap contributors"
}
```

### 版2

```json
{
  "schemaVersion": 2,
  "version": "20261007T084736Z-37595744056-1",
  "fileName": "japan-mountains.json.gz",
  "sha256": "7c327218a36e23da35c19cc6b032723d6e036f0a343ed319e37de06f70017b8c",
  "sizeBytes": 451248,
  "uncompressedSizeBytes": 2751355,
  "mountainCount": 14035,
  "sourceTimestamp": "2026-10-06T20:21:06Z",
  "sourceUrl": "https://download.geofabrik.de/asia/japan-latest.osm.pbf",
  "license": "ODbL-1.0",
  "attribution": "© OpenStreetMap contributors"
}
```

### 版1

```json
{
  "schemaVersion": 1,
  "version": "20261007T084736Z-37595744056-1",
  "fileName": "japan-mountains.json.gz",
  "sha256": "7c327218a36e23da35c19cc6b032723d6e036f0a343ed319e37de06f70017b8c",
  "sizeBytes": 451248,
  "uncompressedSizeBytes": 2751355,
  "mountainCount": 14035,
  "sourceTimestamp": "2026-10-06T20:21:06Z",
  "sourceUrl": "https://download.geofabrik.de/asia/japan-latest.osm.pbf",
  "license": "ODbL-1.0",
  "attribution": "© OpenStreetMap contributors"
}
```

## 変更履歴

### 版6.3（2026-12-06）

- 任意の `coverageSource` を文書化し、提供範囲の作成根拠をデータ種別ごとに記録する。範囲の判定には `metadata.coverage` を使い、読み手は `coverageSource` を解釈する必要がない。既存の版6スキーマで許可される追加項目のため、JSON の版は上げない（Issue #99）。

### 版6.2（2026-11-12）

- `dataSchemaFormat` でデータ形式を識別するため、形式の追加だけでは manifest の版を上げない方針を明記した。SQLite の配布も版6で扱う。
- 共通の `fileName` から拡張子制限を外し、形式を追加するたびに共通スキーマを変えずに済むようにした。空文字・パス区切り・空白は禁止し、拡張子と圧縮方法はデータ形式ごとに定める。変更前の版6スキーマは `.gz` のみを許可していたため、SQLite などの新しい形式を検証する場合は更新後のスキーマを使う。

### 版6.1（2026-11-04）

- 任意の `licenseUrl` を追加し、同じ Release に添付した利用条件のファイル `LICENSE.txt` を manifest からたどれるようにする。未知の項目を無視する版6の読み手と、版6のスキーマで扱えるため、版は上げない（#91）。

### 版6（2026-10-14）

- `dataSchemaVersion` を必須にする。データ本体の版を manifest の版から推測しない。

- 必須の `dataSchemaFormat` を追加し、データ本体の `schemaFormat` と一致させる。

- 必須の `schemaFormat: "yamamuki-manifest"` を追加し、形式を識別する。未公開の版6に統合する。

- 地点全体の `latestPointTimestamp` を廃止し、出典ごとの `metadata.sources[].latestTimestamp` に最終更新日時を保持する。

- 補足ファイル単体の配布にも共通の manifest 形式を使う。地点データは補足適用後・補足適用前・補足の 3 種類を、それぞれ共通形式の manifest 付きで配布する。

- `sourceTimestamp` を廃止し、配布データの生成日時を表す `dataTimestamp` を直下に追加する。
- 元データと補足の出典を `metadata.sources` に統合する。
- `sourceUrl`・`license`・`attribution`・`supplementSources` を廃止する。URL は各出典の `source`、利用条件と帰属表示は各出典の `license`・`attribution` に記載する。
- 版5以前の manifest は従来のスキーマで検証する。

### 版5（2026-10-07、#36）

#### 前の版との差分

| 項目 | 版4 | 版5 |
|---|---|---|
| データ本体の版 | manifest と同じ番号で管理 | `dataSchemaVersion` で独立して管理 |
| 件数 | `mountainCount` | `pointCount` |
| 最終編集日時 | `latestMountainTimestamp` | `latestPointTimestamp` |
| `sourceTimestamp` | 必須 | 任意 |
| 追加項目 | | `dataSchemaVersion`・`name`・`supplementSources` |

版3で `latestMountainTimestamp`、版4で `downloadUrl` を追加した。各フィールドの追加・変更は項目表の「版の履歴」を参照する。

件数と最終編集日時の項目名が変わるため、版4の項目名を前提とする読み手は対応が必要。地点 JSON の変更は [地点データフォーマットの変更履歴](../points/formats/data.md#変更履歴) を参照する。

版1〜3 は、最初の生成・公開処理（#6、2026-10-01 マージ）の中で順に作られた。版1〜3 の Release は今は残っていない。

### 版4（2026-10-03、#26）

- manifest に `downloadUrl` を足した。版3 までは、読み手が `https://github.com/shohei0205/yamamuki-data/releases/download/peaks-<version>/<fileName>` を自分で組み立てる必要があった。
- 新しく生成する版4 では `downloadUrl` を必須にし、公開前にリポジトリ・版・配布先・ファイル名と合っているかを確かめる。

### 版3.1（2026-10-01、#12）

- `sourceUrl` の値を `japan-latest.osm.pbf` から実際に取得した日付付きの URL に変更した。JSON の `schemaVersion` は `3` のまま。

### 版3（2026-10-01、#6）

- manifest に `latestMountainTimestamp`（収録した山頂ノードの OSM 上の最終編集日時の最大値）を足した。
- 収録する山頂ノードに日時が無い、形式が正しくない、元データの基準日時より新しい場合は、生成を止める。

### 版2（2026-10-01、#6）

- manifest の項目は版1 と同じ。地点 JSON の項目の追加は [地点データフォーマットの変更履歴](../points/formats/data.md#変更履歴) を参照する。

### 版1（2026-10-01、#6）

- manifest: `schemaVersion`・`version`・`fileName`・`sha256`・`sizeBytes`・`uncompressedSizeBytes`・`mountainCount`・`sourceTimestamp`、それに出典の `sourceUrl`・`license`・`attribution`。
- 版1 の仕様を書いた資料は残っていない。上の項目は、#6 の検査処理（`peaks/scripts/check_release.py` の `validate`）が版1 に求める項目から読み取ったもの。
