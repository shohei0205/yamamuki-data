# OpenStreetMap の山頂データの開発ガイド

[OpenStreetMap の山頂データの利用方法](../README.md) · [地点データの開発ガイド](../../docs/development.md) · [共通の公開手順](../../../docs/publishing.md)

## 作り方

### フォルダ構成

```text
osm-peaks/
  README.md         収録条件・取得方法・利用条件
  docs/             生成・検査・公開手順
  scripts/          元データの取得・生成・検査・公開
  tests/            生成・検査・公開処理のテスト
  supplements.json  タグ・名称・読み・別名・配布除外の補足
  notes/            タグごとの採用方針と確認記録
```

利用開始時に、リポジトリの Settings → Pages → Build and deployment の Source を **GitHub Actions** にし、`github-pages` 環境の配置元として `main` を許可する。

[地点 / OSM山頂：下書き Release 生成・検査](https://github.com/shohei0205/yamamuki-data/actions/workflows/publish-data.yml) は手動で実行する。

生成 Action は `osm-peaks-<version>` の下書きを作る。「共通：Draft-release を試用公開」で同じ Release を Pre-release にし、確認後に「共通：Pre-release を正式公開」を実行する。

手動で動かすときは Actions の「地点 / OSM山頂：下書き Release 生成・検査」→「Run workflow」で `main` を選ぶ。下書きの作成には `GITHUB_TOKEN` の `contents: write` を使う。

1. 単体テストと、小さな PBF による生成テストを行う。
2. Geofabrik の `japan-latest.osm.pbf` から日付付き URL を確定する。取得対象日を指定した場合は、その日付の URL を直接使い、全国データを取得する。途中で切れたら同じ版の続きから再開し、配布元の MD5 と照合する。Overpass API は使わない。
3. `osmium tags-filter` で対象ノードだけを抽出し、配布ファイルと manifest を作る。
4. 前回の版を取得・検証し、全国と地域別の件数、元データの日時、形式の版を比較する。比較対象は「要確認」でない最新の正式版 Release とする。件数・前回との差・検査結果・圧縮サイズ・元データの日時・SHA-256 を、Release の説明と Actions の実行概要に記録する。
5. 配布ファイルを添付した下書き Release を作る。比較で警告やエラーが出た場合は、本文の先頭の「要確認」に理由を記載する。試用公開時に Pre-release を設定し、正式公開時に解除する。

Actions の各ステップでは、時刻付きで処理の開始・完了をログに出す。Python の出力はためずに随時表示する。

- ダウンロード中：受信が進んでいる間は約15秒ごとに取得量・割合・平均速度・経過秒数を表示する。接続待ち、再開位置、再試行、取得済みファイルの再利用、MD5 の照合も記録する。通信が止まっている間は次の受信またはタイムアウトまで進捗行は増えない。
- 通信の診断：HTTP メソッド、要求 URL、各転送先と HTTP ステータス、最終応答 URL、Range、経過時間を記録する。応答ヘッダーは Location・Content-Length・Content-Range・Content-Type・Retry-After・Date・Age・Cache-Control・Cache-Status・Via・Server に限定し、本文は記録しない。
- 取得失敗時：処理段階、試行回数、対象 URL、保存先、例外の種類・内容、残り時間と次の待ち時間を表示する。最後の試行でも失敗内容を残し、試行回数の上限・時間制限・再試行対象外のどれで終了したかを記録する。
- 生成中：元データの日時、osmium の抽出進捗、読み取り5,000件ごとの件数、圧縮前後のサイズ、SHA-256 と manifest の作成、保存完了を表示する。
- 下書きの作成時：下書きの作成と、ファイルの保存が完了したことを表示する。

失敗した実行では、それ以前の公開済み Release を書き換えない。アップロード途中に失敗した下書きは、内容を確認して削除できる。再実行は新しいタグを作る。配布ファイルの再現性のため、gzip ヘッダーに生成日時やファイル名を含めない。

ダウンロードは通信待ち60秒、最大6回（15秒間隔）の試行、全体60分の制限を設ける。Actions は取得ステップ65分、生成ジョブ90分、公開ジョブ15分で打ち切る。途中ファイルは元データの MD5 ごとに保存し、別の版のデータをつなげない。Range に対応しない応答では先頭から取り直す。通信待ちや再試行で失敗した場合は、同じコマンドを再実行すれば途中ファイルを再利用できる（配布元が同じ版の場合）。Actions の別実行には途中ファイルを引き継がない。

### 抽出・変換の規則

新規生成する山頂データには `metadata.coverage.regions: ["JP"]` と `metadata.language: "ja"` を記載する。提供範囲は Geofabrik の `japan.poly` から生成し、北方領土の追加抽出を行う場合は `regions.json` の 4 地域の抽出範囲を結合する。山が存在しない部分も取得対象に含め、地点の外接矩形は使わない。生成時に `--coverage <JSONファイル>` を指定すると、国・地域と GeoJSON の `geometry` を持つ coverage object を検証して本体・manifest・補足適用前データに記録する。形式は [共通 metadata](../../../formats/metadata.md#対象地域と提供範囲) を参照する。

追加範囲は [regions.json](../regions.json) の島ごとの矩形（西端の経度、南端の緯度、東端の経度、北端の緯度の順）で指定する。国名や行政境界のタグでは判定しない。国後島・択捉島の日本語名付き山頂が 0 件の場合は欠落として生成を止める。尖閣諸島は既存の日本 PBF の収録分を使い、日本語名のない地点の名前は推測して補わない。

複数の取得元に同じ OSM ID があれば、ノードの版、編集日時の順で新しい方を使う。同じ版・編集日時で内容が異なる場合は生成を止める。

Geofabrik の日本全国の OSM データから、`natural=peak` または `natural=volcano` の名前付きノードを抽出する。way・relation と名前のないノードは含めない。収録する地点の `type` は山頂を表す `peak` とし、火山ノードも同じ種別で出力する。名前は前後の空白を除き、`name:ja`、`name` の順に使う（`name:ja` だけのノードも含む）。

ふりがな・別名・解説リンク・標高は、以下の OSM タグから変換する。

- `nameReading`: `name:ja-Hira` のふりがな。前後の空白を除く。未登録・空欄は `null`。推測による補完はしない。補足 JSON に指定があれば、そのよみがなを適用する。
- `aliases`: `alt_name:ja`、`alt_name` の順に集めた別名の配列。セミコロンで分割し、前後の空白・空欄・表示名と同じ名前・重複を除く。未登録は `[]`。
- `wikipediaUrl`: `wikipedia` の「言語:記事名」を HTTPS URL に変換した解説へのリンク。日本語・空白・記号を URL 用に変換し、記事内の節にも対応する。未登録・形式不正は `null`。
- `wikidataUrl`: `wikidata` の項目 ID（例: `Q39231`）から作った HTTPS リンク。未登録・形式不正は `null`。

- `elevationM`: `ele` から取得する。値がない、または解釈できないときは `null`。カンマ、m・ft などの単位、セミコロン区切りの先頭値に対応する。

生成ごとの件数・圧縮前後のサイズ・元データの日時・SHA-256・検査結果は、Actions の実行概要と Release の説明で確認する。各版の manifest にも件数・サイズ・日時・ハッシュを記録する。

圧縮後のサイズが 5,000,000 バイトを超える場合は公開を止め、分割を検討する。データが空、ID が重複、座標が不正、元データの日付が取得できない場合も公開しない。

### 生成時の検査

元データと収録ノードの日時は必須とし、欠落・形式不正・収録ノードの日時が元データより新しい場合は生成・公開を止める。元データの日付はダウンロード日時ではない。同じ元データで再実行しても配布の `version` は変わる。

公開前に添付ファイルを再取得し、各 JSON と manifest の整合性、およびオリジナルに補足を適用して配布地点を再現できることを検証する。補足関連の添付がない過去の Release も検証できるが、一部だけそろっている場合は公開しない。

次のいずれかに当たる場合は、下書きの本文の先頭に「要確認」と理由を書く。公開する前に内容を確認する。

| 確認条件 | 初期の基準 |
|---|---|
| 初回 | 通常の公開済み Release がなく、比較対象がない |
| 全国の最低件数 | 10,000 件未満 |
| 全国の減少 | 前回公開版から20%以上減少 |
| 一部地域の減少 | 前回20件以上あった緯度経度1度の区画で、20%以上減少 |
| 山頂の最新編集日時が同じ | `latestPointTimestamp` が前回公開版と同じ日時。PBF の基準日時や生成した版が新しくても下書きに残す |
| 日時の逆戻り | 元データの日時が前回公開版より古い |
| 形式の変更 | `schemaVersion` が前回公開版と異なる |
| 比較不能 | 前回公開版の取得・検証ができない。通信失敗や権限不足を初回扱いしない |

地域の判定は都道府県ではなく、緯度・経度をそれぞれ切り下げた1度区画で行う。例えば北緯35度・東経139度の区画は、北緯35度以上36度未満・東経139度以上140度未満。細かな境界付近の変化で保留が多ければ、実績を見て基準を調整する。比較対象は同じ配布先の公開済みの版とし、下書きと、旧運用で「要確認」のまま公開された正式版は比較対象から外す。

件数の減少などは警告として手動で承認できる。ただしファイル破損、SHA-256・サイズ・件数の不一致、空データ、不正な ID・座標・データ形式は公開不可。手動でも同じ検証を行う。生成直後に不正が見つかった場合は下書きも作らない。

### 生成と正式公開の実行方法

Release のタイトルとタグは同じ値とし、新しい版は下書きから正式公開まで `osm-peaks-<version>` を使う。取得・検証の契約は [共通の読み込みと公開](../../../formats/manifest.md#読み込みと検証) に従う。

下書きの内容は直近の正式版と比較する。正式公開が成功したら正式版の Pages を更新する。開発版の manifest とカタログには、従来の配布情報を残す。

Pages の初期設定、サイト全体の一覧・履歴の引き継ぎ、配置確認、参照先の復旧は [共通の Pages 配置](../../../docs/publishing.md#pages-への配置と参照先の復旧) を参照する。

`main` で下書きを生成し、確認後に[共通の公開手順](../../../docs/publishing.md#確認済みデータの公開)に従って試用公開と正式公開を行う。作業ブランチで生成した場合は、配布ファイルを artifact に保存する。

正式公開と Pages の復旧は共通のグループで直列化する。正式版カタログへの反映は、公開 Action の Summary で確認する。

### 取得対象日を指定する

「地点 / OSM山頂：下書き Release 生成・検査」の Run workflow で、`source_date` に `YYYY-MM-DD` を入力すると、`latest` の転送を使わず日付付き URL を直接取得する。例えば `2026-09-29` は `https://download.geofabrik.de/asia/japan-260929.osm.pbf` になる。空欄の場合は、日本とロシア極東のそれぞれで `latest` から配布日を確定し、その日付の PBF を取得する。日付を指定した場合は、両地域とも指定日の PBF を取得する。

Actions の実行日はデータの配布日とは限らず、当日分はまだ存在しない場合がある。配布済みの日付を指定する。対象が404の場合は失敗とし、別の日付への自動切り替えはしない。サイズと日付付き URL の MD5 を照合し、別の版の途中ファイルを混ぜない。古い日付を指定しても、公開前の日時・件数・同一更新日時の検査はそのまま行う。

ローカルでは `points/osm-peaks/` 内で次のように指定する。

```bash
python -u scripts/download_source.py --source-date 2026-09-29
```

### 全国 PBF の再利用

Actions では取得前に配布元の日付付き URL・サイズ・MD5 を確認し、配布日と MD5 をキーに保存済みの全国 PBF を復元する。復元後も配布元のサイズと MD5 を照合し、一致した場合だけ使う。取得元の記録は検証後に作り直す。`latest` 指定でも実際の配布日に固定して取得するため、実行日だけで同じデータと判断しない。同じ日付でも MD5 が変われば別のキャッシュを使う。

キャッシュがない・復元に失敗した・ファイルが破損した場合は Geofabrik から取得する。検証済みの PBF は生成処理より前に保存するので、後続の生成や公開に失敗しても次回に再利用できる。キャッシュの保存に失敗してもデータの生成は続ける。復元は完全一致のキーだけを指定し、別の日付を代用しない。

これは Geofabrik からの大容量転送を減らす仕組みで、GitHub のキャッシュからの転送は発生する。キャッシュは容量や利用状況により削除されるため、永続保存ではない。ブランチ間の共有範囲は GitHub のキャッシュ規則に従う。詳細は [GitHub のキャッシュの説明](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching) を参照する。

### Summary で実行内容を確認する

ブランチ・実行者・入力項目・公開先などの共通表示は [実行概要の確認](../../../docs/publishing.md#実行概要の確認) を参照する。山頂の生成では取得対象日を表示し、空欄なら latest を使うことを明記する。

実際の件数などは「データの検査結果（生成後）」と「データの検査結果（公開前の再検査）」で区別する。生成が完了すると「生成したリリース」に、GitHub が返した実際の URL、タグ、検査結果を表示する。下書きの `untagged-...` URL もそのまま使う。

### 試用公開と正式公開

[共通の手動公開手順](../../../docs/publishing.md#確認済みデータの公開) に従い、確認した山頂 Release の URL またはタグを指定する。試用公開と正式公開には同じ `osm-peaks-<version>` を指定する。

公開 Action は指定した Release の添付ファイルを再取得し、データ本体が検査結果の SHA-256（明示した場合は入力値）と一致するかを確かめる。検査結果に SHA-256 がない場合は、確認した値を指定する。

試用公開から正式公開まで、同じタグと添付ファイルを使う。正式公開時に前回公開版の取得や検証に失敗した場合は公開を止める。形式変更時はアプリ側が新形式に対応しているかも確認する。

#### 正式公開後に Pages の参照先を復旧する

正式公開後に Pages の更新に失敗したら、[共通の復旧手順](../../../docs/publishing.md#pages-への配置と参照先の復旧)に従って公開済みの正式版のタグを指定する。

### 手元での生成

以下のコマンドは `points/osm-peaks/` を作業ディレクトリにして実行する。Python 3.12 と osmium-tool が必要（Ubuntu では `sudo apt-get install osmium-tool`）。

```bash
# リポジトリのルートから移動する。
cd points/osm-peaks
python -u scripts/download_source.py --source-date YYYY-MM-DD
python -u scripts/download_source.py --region far-eastern-fed-district \
  --source-date YYYY-MM-DD --output build/far-eastern-fed-district.osm.pbf
python scripts/build_data.py build/japan-latest.osm.pbf \
  --version local-20260930 --channel stable --output-dir dist
```

この例は下書きの生成 Action と同じタグ形式で配布ファイルを作る。取得 URL のリポジトリは `GH_REPO`、未設定なら `GITHUB_REPOSITORY`、どちらも未設定なら `shohei0205/yamamuki-data` を使う。

取得時に PBF の隣へ `<PBF のファイル名>.source.json` を保存し、URL・サイズ・MD5 を記録する。取得済みファイルを再利用した場合も記録を作る。生成時に記録と PBF を照合し、日付付き URL を manifest の `metadata.sources` の `OpenStreetMap（日本・Geofabrik 配布）` の `source` に引き継ぐ。記録の欠落や不一致は生成を止める。既存の PBF に記録がない場合は、同じ対象日で取得コマンドを再実行すると、内容が一致すれば再ダウンロードせずに記録を作れる。

元データの取得には数 GB の通信量と空き容量が必要。元データは `points/osm-peaks/build/`、配布ファイルは `points/osm-peaks/dist/` に保存し、どちらも git に入れない。

### 参考用の地点データを生成する

下書きの生成時に、山頂版と同じ 2 つの PBF から名前付きノードを抽出する。日本では `name:ja` または `name` のあるノード、ロシア極東では山頂版と同じ追加範囲にある `name:ja` 付きのノードを使う。線・面・relation から代表点は作らない。山頂には補足適用後の配布データを使い、除外された地点は収録しない。山頂以外は分類を `provenance.classification` に記録し、標高は `ele` を解釈できた場合だけ採用する。

手元では、上の手順で山頂版を生成したあとに `points/osm-peaks/` で次を実行する。

```bash
python -m pip install -r requirements-all.txt
python -m scripts.build_all --pbf build/japan-latest.osm.pbf \
  --far-eastern-pbf build/far-eastern-fed-district.osm.pbf --output dist
```


## 地点の補足対応表

[supplements.json](../supplements.json) 一つでタグと補正を管理する。補足 JSON 版3では `points` の `add: true` で、元データにない地点も追加できる。追加地点の名称・座標・出典を指定する手順は[地点ビューア](../../README.md#地点データをブラウザで確認する)を参照する。`id` で地点を指定し、補足適用前のオリジナルへタグの追加・削除、表示名・読みの補正、別名の追加・削除、配布対象からの除外を適用する。全国版の生成スクリプトでは `--supplements` で別の補足 JSON を指定できる。不正値・追加指定のない未知の ID・重複 ID・想定値の不一致はエラーとし、別の地点へ自動で付け替えない。

補足 JSON の配列は著書順を表さない。`note` は任意の管理用メモで、ビューアーで保存すると補足適用前の地点名を自動設定する。修正理由と管理用メモは補足 JSON に保持し、マージ済み地点 JSON には含めない。

共通形式は [補足データフォーマット](../../formats/supplements-data.md)、編集操作は [ビューアの編集手順](../../README.md#補足を編集する) を参照する。

### 出典の管理

補足の出典・ライセンス・帰属表示・加工内容は補足 JSON の `metadata.sources` に記録する。マージ済み地点 JSON には原本と補足の出典をまとめ、その `metadata` を配布 manifest にコピーする。出典は OpenStreetMap（日本、ロシア極東連邦管区）を先に並べ、そのあとに `supplements.json` の `metadata.sources` を入力順で並べる。出典は `note` に記載しない。項目と制約は [metadata フォーマット](../../../formats/metadata.md) を参照する。

### タグごとの記録

タグごとの記録は `notes/<タグ名>.md` に置く。新しいタグを追加するときも同じ命名にする。

収録タグと記録は[全国版の一覧](../README.md#収録タグ)を参照する。

### 対象 ID と管理用メモの補完

```bash
PYTHONPATH=points/osm-peaks python -m scripts.supplements points/osm-peaks/supplements.json --points osm-peaks-source.json.gz --output points/osm-peaks/build/supplements.json
```

`id` を指定した行は、その指定を保って検証する。`id` も osmId もない行では `note` の山名・別名を完全一致で照合して osmId を補う。osmId があり `note` が空なら地点名をメモに補う。旧形式で入力した `osmId` は、保存時に `id: "osm:<ノード番号>"` へ変換する。候補が複数ある場合は未解決とし、終了コード 1 を返す。形式の不備は終了コード 2。入力は変更せず、補足・補正・出典情報を出力へ引き継ぐ。補完には補足適用前の元データを使う。

## テスト

全部入り生成のテストも動かすため、先に `python -m pip install -r requirements-all.txt` を実行する。

Python 3.12 と osmium-tool を使い、単体テストと小さな PBF による生成テストを行う。SVG の対応表・JSON への内蔵・倍率・未対応要素の拒否・公開前の再検査も単体テストで確認する。CIの「共通：データ処理のテスト」（`.github/workflows/test.yml`）の「地点 / OSM山頂」ジョブで push・PR 時に実行する。

テストは `points/osm-peaks/` 内で、外部通信を行わず次のコマンドで実行できる。osmium がない場合は PBF を使うテストだけをスキップする。Actions では osmium を入れてすべて実行する。

```bash
python -m unittest discover -s tests -v
```

追加 PBF の取得はそれぞれ全体15分、Actions の取得ステップ20分で打ち切る。日付未指定時は地域ごとに `latest` から配布日を確定し、配布日が異なる PBF も統合する。日付指定時は両地域とも指定日を使い、その日の PBF が未配布なら失敗とする。各 PBF のサイズ・MD5 と、山頂の編集日時がその PBF の基準日時を超えないことを確認する。

追加PBFも取得元の地域・配布日・MD5ごとにキャッシュし、復元後に照合する。日本PBFに加えて追加地域のPBFを取得・保存するため、その分の空き容量が必要になる。実際のサイズと取得時間はログで確認する。

生成コマンドは追加 PBF も必須とする。保存先を変える場合は `--far-eastern-pbf` で指定する。全取得元の URL・サイズ・MD5・基準日時は manifest の `sourcePbfs` に記録する。日本 PBF の URL は `metadata.sources` の `OpenStreetMap（日本・Geofabrik 配布）`、極東連邦管区 PBF の URL は `OpenStreetMap（ロシア極東連邦管区・Geofabrik 配布）` にも記録する。どちらにもライセンスと帰属表示を付け、地点 JSON と manifest に同じ出典を記録する。

### 作業ブランチでの生成確認

Actions の手動実行で作業ブランチを選ぶと、生成と検査まで実行し、配布ファイルを artifact に 7 日間保存する。Release の作成と Pages の更新は行わない。生成された manifest の URL は確認用で、配布先への公開を意味しない。

比較に使う前回公開版を取得できない場合や、比較処理で例外が起きた場合も、生成物の検証に通っていれば理由付きの下書き Release に保存する。作業ブランチでの生成確認では前回公開版との比較を行わない。

### 提供範囲の取得と再現

日本の PBF の取得時に `japan.poly` を一度取得し、PBF と同じ場所の `.poly` と `.source.json` に保存する。URL・SHA-256・サイズ・取得日時を記録し、再生成では保存済みの境界とハッシュを照合して使う。追加通信は最大 8 MiB の境界ファイル 1 件で、山頂の問い合わせは増やさない。manifest の `coverageSource` に境界の記録と追加抽出範囲を残す。元データと補足適用後の地点が範囲内にあることも確認する。

Geofabrik は境界ポリゴンを [OpenStreetMap からの制作物（Produced Work）](https://github.com/geofabrik/polygons_download.geofabrik.de#license)として公開し、OpenStreetMap の帰属表示を求めている。このため `japan.poly` は既存の OpenStreetMap の出典と帰属表示に含め、`metadata.sources` に範囲専用の出典を重複追加しない。境界の取得元と加工の根拠は `coverageSource` に記録する。別の資料から範囲を作る GSI では、その資料の出典も `metadata.sources` に記載する。

境界 URL は日付付きではないため、古い PBF に対して初めて取得した境界が、その PBF の作成時点と一致する保証はない。過去の取得範囲が必要な場合は確認済みの図形を `--coverage` で指定する。日本の PBF キャッシュは境界と取得記録も保存する版に更新し、旧キャッシュからの復元後にも境界を追加できる。
