# yamamuki-data

山の地点データなどを作り、誰でも使える形で配るリポジトリ。[山むきアプリ](https://github.com/shohei0205/yamamuki)もこのデータを使っている。

[データビューワ](viewer/README.md) では、地点データを地理院地図などに重ねて表示できる。地形SQLiteはGPUで曲面を再構成して3D表示できる。地表SQLiteは単独で表示することも、地図に重ねることもできる。提供範囲の表示は「設定」の「地表」「地形」「地点」の各タブで切り替えられ、地球表示でも曲面に沿って輪郭を表示する。

## データの種類

| 種類 | 収録内容 |
|---|---|
| [地点データ](points/README.md) | 山頂や[ランドマーク](points/landmarks/README.md)の名称・座標・標高、建造物の高さと近似直径 |
| [地表データ](surface/README.md) | 森林・水域・陰影・写真の画像タイルと、標高を記録したタイル |
| [地形データ](terrain/README.md) | 自由配置の制御点で山の起伏を再現する標高タイル |

収録対象、データ本体の形式、ダウンロード先、生成・公開手順、検査基準は、種類ごとの文書にまとめる。

## フォルダ構成

```text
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

地点の補足 JSON 版3では、`points` の `add: true` で元データにない地点を追加できる。[地点ビューアの操作手順](points/README.md#地点データをブラウザで確認する)と[補足データの形式](points/formats/supplements-data.md)を参照する。

## データの配布

- [リリース一覧](https://shohei0205.github.io/yamamuki-data/releases/)を開くと、データセットごとの最新の正式版が表示される。種類・公開状態・名前やタグで絞り込むと、条件が URL に残る。
- [正式版の Release 一覧](https://github.com/shohei0205/yamamuki-data/releases?q=draft%3Afalse+prerelease%3Afalse)
- [下書き Release の一覧](https://github.com/shohei0205/yamamuki-data/releases?q=draft%3Atrue)（リポジトリへの書き込み権限が必要）

### 配布の方針

生成したデータは [GitHub Releases](https://github.com/shohei0205/yamamuki-data/releases) に置く。元データとデータ本体は原則として git に含めない。国土地理院版は補足適用前の地点 JSON と出典要約 JSON をコミットし、Action で補足を適用して Release を作る。正式公開後の `manifest.json` は GitHub Pages に掲載する。

[リリース一覧の「地点」](https://shohei0205.github.io/yamamuki-data/releases/?group=points)に山頂とランドマークをまとめて表示する。旧リンクの `group=peaks` でも「地点」が開く。

リリース一覧には、GitHub Actions が認証なしで取得した正式版と試用版を載せる。ブラウザは GitHub Pages 上の静的ファイルを読み込む。GitHub 上でリリースを公開・編集・削除したときや、試用公開の Action が成功したときに一覧を更新する。正式公開の Action は、その実行内で一覧も更新する。下書きは GitHub の下書き Release 一覧で確認できる。

OSM 山頂・国土地理院山頂・ランドマークの生成 Action は、タグを付けた下書きに配布ファイルを保存する。同じ Release を Pre-release として試用公開し、アプリで確認したあとに正式公開する。利用する側で Release の版を選び、その Release に添付された manifest の URL を固定して取得する。アプリが読んでいる版のデータが消えないよう、一般公開した Pre-release・正式版とその添付ファイルは保持する。生成 Action の Draft には整理用マーカーを付ける。マーカー付き Draft は、作成から 7 日以上経つと週 1 回の整理対象になる。

データの種類ごとに公開時期と最新版の参照先を分ける。リポジトリ全体の `releases/latest` はアプリの参照先に使わない。具体的な URL とタグは各データの文書を参照する。

地点データの下書き作成・試用公開・正式公開は `main` で手動実行する。作業ブランチでは生成・検査を行い、配布ファイルを Actions の Artifacts に保存する。試用公開から正式公開まで、タグと配布ファイルの URL は同じ。

Actions とローカルのどちらで生成したデータも、配布ファイルは [Releases](https://github.com/shohei0205/yamamuki-data/releases) の **Assets** に添付する。データの種類と版は Release のタグで、試用公開と正式公開は Pre-release の設定で区別する。ローカル生成のデータは、添付するファイルと検証方法をデータごとの README に記載する。

地表データでは、ローカルで生成したファイルを、整理マーカー付きの受け渡し用Draft Releaseにアップロードする。「地表：下書き Release 加工・検査」がファイルを加工・検査し、同じReleaseを配布用Draftに整える。地形データも追加時にこの手順にそろえる。この配布用 Draft Release を、Pre-release → 正式 Release の順に公開する。Draft の間は添付ファイルを変更できる。Pre-release として公開するときから、タグ・添付ファイル・取得 URL を固定する。加工と検証の具体的な手順は、各データの追加時に用意する。

正式公開・復旧で、正式版の manifest・カタログ・履歴を更新する。既存の開発版カタログとその参照先は公開当時の内容で残す。サイトは Actions から直接配置する。

データごとの manifest と公開履歴の URL、データ本体の取得方法は、各データの文書にまとめる。

### Release名の規則

地点・地表・ネイティブビューワに共通する規則。Release名（画面に表示するタイトル）には日本語やデータのバージョン番号を含めない。

| 状態 | Release名 |
|---|---|
| Draft | `[draft] <データ名>-<UTC日時>-<Run ID>-<試行番号>` |
| 試用公開（Pre-release）・正式公開 | `<データ名>-<UTC日時>-<Run ID>-<試行番号>` |

データ名は `osm-peaks`・`gsi-peaks`・`landmarks`・`gsi-lakes-dams`・`esa-worldcover`・`gsi-photo`・`viewer`。UTC日時は `yyyyMMddTHHmmssZ`、Run IDと試行番号はGitHub Actionsの実行情報を使う。例：`[draft] osm-peaks-20261112T000032Z-43123965055-1`。試用公開時に先頭の `[draft] ` だけを外し、正式公開でも同じ名前を維持する。

地表はローカルからDraftを添付する時点では `[draft] <配布ID>-<UTC日時>` の仮名（配布IDは `esa-worldcover`・`gsi-photo`・`gsi-elevation`）を使い、加工・検査Actionの実行時UTC日時・Run ID・試行番号から配布識別子を確定する。manifestの `version`・`datasets[].dataVersion`、SQLiteの `data_version`、Releaseの予定タグと表示名は同じ識別子を使う。加工の再実行では識別子と名前を維持する。

`[draft] ` はRelease名だけに付ける。タグの予定名・添付ファイル名・manifest内のURLには付けない。Draft時点ではGitタグの実体を作らず、予定のタグ名と対象コミットSHAだけを記録する。Draftを削除すれば同じ版で作り直せる。Gitタグは試用公開時に対象コミットSHAで確定し、正式公開まで同じものを維持する。データ版はSQLiteやmanifestのメタデータで管理する。

### 配布データの取得情報（manifest.json）

データ本体の取得先・大きさ・ハッシュ・出典を記載する共通の JSON。項目・制約・読み込み方法は [manifest フォーマット](formats/manifest.md) を、各 JSON の共通情報は [metadata フォーマット](formats/metadata.md) を参照する。対象地域・GeoJSON の提供範囲は `metadata.coverage`、文字列の主な言語は `metadata.language` に記載できる。地表・地形の最も精細な範囲は `coverage.finest.geometry` に記載する。図形がない場合は範囲不明として扱う。GSI は海上保安庁の公式概念図から作った概略ポリゴン、OSM は配信元の境界と追加抽出範囲、地表・地形は各ファイルの収録タイルから図形を生成する。

## Actions の構成

共通の確認・公開操作は「共通：」、データ固有の操作は「種類 / データ名：」でそろえる。種類全体に対する操作は「種類：」とする。テストの入口は1つにまとめ、内部のジョブを共通処理・データごとに分ける。生成は取得元や実行周期に応じてデータ別のActionにする。

| Action | 対象 |
|---|---|
| 共通：データ処理のテスト | 共通処理と各データのテスト |
| 共通：文字形式の確認 | 改行コードとBOM |
| 共通：Draft-release を試用公開 | 下書きを Pre-release として公開 |
| 地点 / ランドマーク：下書き Release 生成・検査 | [地点 JSON の圧縮と下書きの作成](points/landmarks/README.md#配布ファイルの生成と公開) |
| 地点 / 国土地理院の湖沼・ダム：下書き Release 生成・検査 | [原本の検査と下書き作成](points/gsi-lakes-dams/README.md#配布手順) |
| 共通：Pre-release を正式公開 | 試用版を正式公開。地点データは配布カタログも更新 |
| 地形：下書き Release 加工・検査 | [地形SQLiteの全復号・配布用Draft作成](terrain/README.md#地形データの公開) |
| 地表：下書き Release 加工・検査 | [ローカル生成物を加工・検査し、配布用Draftを作成](surface/README.md#地表データの公開) |
| データビューワ：下書き Release 生成・検査 | [Windows・macOS のビューワのDraftを生成](viewer/README.md#配布版の公開) |

データ固有のActionと操作手順は各READMEを参照する。

## 確認済みデータの公開

データビューワも、生成した Draft を共通の試用公開・正式公開 Action で公開する。ビューワは ZIP と `SHA256SUMS.txt` を検証し、Pages やデータカタログは更新しない。操作と SHA-256 の指定方法は [ビューワの公開手順](viewer/README.md#配布版の公開) を参照する。

地点データの下書きの生成、試用公開、正式公開は別の Action として `main` で手動実行する。地表・地形データでは、上記の方針に沿ってローカルファイルのアップロードと Draft 内での加工・検査を先に行う。

1. 生成 Action の Summary から下書き Release を開き、検査結果とデータの差分を確認する。
2. 「共通：Draft-release を試用公開」で、`tag` に下書きの URL またはタグを指定する。Action が添付ファイルを再検証し、同じタグの Pre-release として一般公開する。
3. 試用公開した Release を、利用するアプリの開発版で確認する。
4. 確認が済んだら、「共通：Pre-release を正式公開」で同じタグを指定する。Actionが再検証してPre-releaseの指定を解除する。地点データは正式版カタログも更新する。

`sha256` は空欄なら Release の検査結果から取得する。確認内容と公開理由は任意で、正式公開時に Release の説明へ記録する。Pages に初めて配置する場合は `initialize_pages` を選ぶ。

公開入口の `release_tools/publish_reviewed.py` がmanifestの形式から地点・地表の処理を選ぶ。地表は検査記録に従って `surface/scripts/publish_release.ps1` を呼び、SQLiteの全添付を照合する。地点の手動公開の検証は `release_tools/point_release.py`、Release の取得・Pages・公開履歴の共通処理は `release_tools/release_data.py` にまとめる。OSM の生成時の比較と下書き作成は `points/osm-peaks/scripts/release_data.py`、GSI の検証・snapshot・配布ファイルの生成は `points/gsi-peaks/scripts/release_snapshot.py` に置き、共通の公開処理を呼び出す。OSM・国土地理院の山頂は同じ処理を使い、manifest の形式・版・取得 URL、データ本体のサイズ・SHA-256、地点の ID・座標・出典・件数、添付されたオリジナルと補足から配布地点を再現できるかを確認する。生成時の出典固有の検査は、各データの生成処理で行う。旧形式の Release は従来の検証を使う。

共通形式（manifest・地点 JSON とも版 6）の地点データは、`<データ ID>-<版>` と添付 manifest の `version` から対象を判定する。OSM 山頂は `osm-peaks-<version>`、国土地理院山頂は `gsi-peaks-<version>`、ランドマークは `landmarks-<version>`、国土地理院の湖沼・ダムは `gsi-lakes-dams-<version>` を使う。試用公開から正式公開まで添付ファイルは同じものを使う。正式公開が成功したあとに `points/<データ ID>/manifest.json` と正式版カタログを更新する。地表SQLiteも共通の試用公開・正式公開Actionを使い、manifestはReleaseのAssetsで提供する。地形データの検証は追加時に定める。

生成 Action は Draft の本文に `<!-- yamamuki-data:temporary-draft:v1 -->` を付ける。作成から 7 日以上経ったマーカー付き Draft は、削除直前の状態を確認する週次の整理 Action の対象になる。試用公開時にはマーカーを外し、以後は一般公開した版として保持する。

### 公開前の Draft を整理する

`main` で「共通：古い Draft を一覧にする」を実行し、Summary の候補を確認する。対象は作成から 7 日以上経ち、公開日時が記録されていない整理用マーカー付きの Draft。山頂・地表・地形など、データの種類やタグの命名形式は問わない。

削除する場合は「共通：古い Draft を削除する」にタグを 1 件指定する。Action は削除直前に、Release ID とタグ、整理用マーカー、作成から 7 日以上経過していること、Draft かつ公開日時が未記録であることを再確認する。状態の取得・確認に失敗した場合は停止する。Pre-release・正式版と Git タグは削除しない。公開 Action と同じグループで直列実行し、公開操作との競合を防ぐ。カタログやアプリ側の参照先は確認しない。

毎週月曜の日本時間 12:00 に「共通：古い Draft を定期整理」も同じ条件で実行する。整理用マーカーは `<!-- yamamuki-data:temporary-draft:v1 -->`。試用公開時にマーカーを外す。Draft を長く保持する場合は、本文からこのマーカーを取り除く。

Pre-release として一般公開した版は、正式公開しない場合も添付ファイルと取得 URL を保持する。

### Pages への配置と参照先の復旧

利用開始時に、リポジトリの Settings → Pages → Build and deployment の Source を **GitHub Actions** にし、`github-pages` 環境の配置元として `main` を許可する。

確認済みデータの正式公開・復旧では、Actions で manifest のサイトを生成し、`upload-pages-artifact` と `deploy-pages` で GitHub Pages に直接配置する。ソースは `main` に置き、配布専用ブランチや生成物のコミットは作らない。

サイト全体の更新には `/catalog.json` を使う。`schemaVersion: 1` とし、`manifests` にパスと manifest の対応、公開履歴も保存する。既存一覧からサイト全体を作り直し、対象のデータ・配布先だけを置き換える。他のデータ・配布先・履歴は引き継ぐ。これは [データ配布用の地点カタログ](points/README.md#公開データのカタログ) とは別の一覧である。

Pages を更新するジョブは共通の `publish-data-pages` グループで直列化する。配置後は manifest 一覧・公開履歴・地点カタログが生成内容と一致するまで最大 55 秒待ち、反映を確認してからジョブを完了する。既存一覧の取得や検証に失敗した場合は配置しない。404 の場合も通常の公開では停止し、初期化を明示した初回の手動公開だけが一覧を新しく作る。

配置時にファイルを削除してから上げ直す時間は生じない。キャッシュにより更新前の manifest が返る場合はあるが、履歴版を残すため、その manifest でも対応するデータ本体を取得できる。アプリは通信や検証に失敗したら保存済みデータを維持して再試行する。

参照先の更新に失敗した場合は、「共通：Pre-release を正式公開」で、公開済みの正式版の URL またはタグを指定して復旧する。履歴版のデータ本体は再生成・再アップロードしない。公開済みの履歴 Release には不変化を適用できる。

### 実行概要の確認

OSM 山頂の生成と共通の公開 Action は、処理の冒頭に Summary へ実行パラメーターを表示する。ブランチ・イベント・実行者・実行回数・配布先に加え、手動公開では操作と入力 URL またはタグ・SHA-256・確認内容と公開理由・Pages 初期化の指定を表示する。空欄の場合の扱いも明記する。データ固有の入力項目と検査結果は各 README を参照する。

Pages を更新する公開ジョブの Summary には、公開後の Release の URL、配置する manifest の固定 URL と Pages の配置結果を表示する。`main` で山頂データを生成したときは、Summary に下書き Release の URL とタグを表示する。試用公開では Release の URL とタグを表示し、Pages の参照先は正式公開・復旧時に更新する。単体テストのダミーデータは Summary に出さない。過去の実行に保存された Summary は書き換わらない。

## 公開履歴

各データセット・配布先の `history.json` に、最新版として公開した記録を古い順で残す。URL は各データの README を参照する。形式は `schemaVersion: 1` と `entries` 配列で、各要素は次の項目を持つ。

| 項目 | 内容 |
|---|---|
| `kind` | 通常の公開は `publication`。履歴記録を始める時点の既存の最新版は `snapshot` |
| `publishedAt` | 公開処理で履歴を生成した UTC 日時。配置の完了日時ではない。既存の最新版は日時を推測せず `null` |
| `version` | データの版 |
| `releaseUrl` | データ本体を保存した Release のページ |
| `downloadUrl` | データ本体の取得 URL |
| `actionsRunUrl` | 公開した Actions の実行 URL（再実行番号付き）。既存の最新版や手元での生成は `null` |

再公開や古い版への差し戻しも、その都度追加する。下書きで保留された場合や、Pages の配置に進む前に失敗した場合は公開サイトに履歴を追加しない。Pages の配置後に反映確認だけが失敗した場合は、配置された履歴が残る。

履歴も `catalog.json` に含め、次回の配置で他の配布先の履歴と一緒に引き継ぐ。配置後は manifest と履歴の両方が生成内容と一致することを確認する。各版のアセット本体は Release に残し、Pages に複製しない。記録を始める前の公開日時や再公開の経緯は復元しない。

## 開発ルール

作業の進め方は [AGENTS.md](AGENTS.md)、データセットの追加手順は [データセットを追加するとき](AGENTS.md#データセットを追加するとき) を参照する。


### ブランチのマージ方針

作業ブランチから `main` に PR を作り、スカッシュマージで取り込む。GitHub のリポジトリ設定でスカッシュマージを許可し、`main` のブランチ保護で PR と必要な CI を要求する。


### 変更の確かめ方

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

データ固有のテストは各 README を参照する。

- [地表データの公開テスト](surface/esa_worldcover/README.md#テスト)
- [地形データの検査](terrain/README.md#検査)
- [地点データのテスト](points/README.md#変更の確かめ方)

## ライセンス

配布データの利用条件は出典ごとに異なる。利用する Release の manifest と、各データセットの「出典とライセンス」を確認する。補足適用後のデータを使う場合は、元データと補足の両方の出典・利用条件を確認する。

### 配布データと補足

| 対象 | 出典・帰属表示 | 利用条件 | 詳細 |
|---|---|---|---|
| OpenStreetMap 由来の地点データ | © OpenStreetMap contributors | [ODbL 1.0](https://opendatacommons.org/licenses/odbl/1-0/) | [OSM 山頂の出典とライセンス](points/osm-peaks/README.md#出典とライセンス)。補足適用前の原本と旧形式のデータも含む |
| 国土地理院由来の地点データ・OSM版の地点照合と補正に用いた情報 | 出典：国土地理院。資料名と加工内容を記録する | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [GSI 山頂](points/gsi-peaks/README.md#出典とライセンス)・[OSM 山頂](points/osm-peaks/README.md#出典とライセンス) の出典とライセンス |
| ランドマーク | 出典：国土地理院（標準地図・標高タイル）を加工して作成。高さと直径は各施設の公式資料や構造設計資料を参照 | 地図・標高は [PDL-1.0](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)。施設の資料は各提供元の条件に従う | [ランドマークの出典とライセンス](points/landmarks/README.md#出典とライセンス) |
| 国土地理院の湖沼・ダム | 出典：国土地理院（最適化ベクトルタイル・標高タイル）を加工して作成。堤頂線の一部とダムの天端標高は標高タイルから推定 | 国土地理院は [PDL-1.0](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html) | [国土地理院の湖沼・ダムの出典](points/gsi-lakes-dams/README.md#出典とライセンス) |
| GSI 山頂データの概略提供範囲 | 出典：「日本の領海等概念図」（海上保安庁海洋情報部）を加工して作成 | [海洋情報部ホームページ利用ルール](https://www1.kaiho.mlit.go.jp/copyright.html)（政府標準利用規約第2.0版準拠） | [提供範囲の作成方法](points/gsi-peaks/README.md#提供範囲の更新)。公式概念図から陸域・領海・EEZ を含む概略ポリゴンを作成。加工した範囲を公式の境界として扱わない |
| GSI の概略提供範囲の位置合わせに用いた情報 | 出典：地球地図日本 第2.1版（国土地理院）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [地球地図日本](https://www.gsi.go.jp/kankyochiri/gm_jpn.html)。6島の陸域重心を位置合わせに使用 |
| ESA WorldCover 由来の地表データ（森林・水域） | © ESA WorldCover project 2021 / Contains modified Copernicus Sentinel data (2021) processed by ESA WorldCover consortium | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) | [ESA WorldCover の出典とライセンス](surface/esa_worldcover/README.md#出典とライセンス)。分類・穴埋め・ノイズ除去・縮小を行って作成 |
| 国土地理院の標高タイル由来の陰影・地表分類の補助情報 | 地理院タイル（標高タイル）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [ESA WorldCover の出典とライセンス](surface/esa_worldcover/README.md#出典とライセンス)。DEM10Bから陰影を生成し、地表分類の補助判定にも使用 |
| 国土地理院の写真（衛星画像） | 地理院タイル（写真）。世界衛星モザイク画像（NASA LP DAAC・USGS EROS）、Landsat8 画像（GSI・TSIC・GEO Grid/AIST・USGS）、海底地形（GEBCO） | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)と[写真の出所表示](https://maps.gsi.go.jp/development/ichiran.html) | [写真の出典とライセンス](surface/gsi_photo/README.md#出典とライセンス)。日本周辺の JPEG を非可逆 WebP に変換して収録 |
| 国土地理院の標高タイル由来の地表データ（標高） | 地理院タイル（標高タイル）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [標高データの生成と配布](surface/gsi_elevation/README.md#全国標高-sqlite-の生成と配布)。DEM10B の標高を量子化し、可逆 WebP で収録 |
| 国土地理院の標高タイル由来の地形 | 地理院タイル（標高タイル）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [国土地理院DEMの出典とライセンス](terrain/gsi_dem/README.md#出典とライセンス)。山頂・稜線を保つ平滑化（最大15m）を行い、標高を自由配置の制御点へ適合し、上下の許容誤差で削減・差分圧縮 |
| 日本百名山の山名一覧 | Wikipedia「日本百名山」の投稿者 | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/) | [GSI 山頂](points/gsi-peaks/README.md#出典とライセンス)・[OSM 山頂](points/osm-peaks/README.md#出典とライセンス) |
| 公開済みの動作確認用地点データ | このリポジトリで作成 | [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/) | [開発版カタログ](https://shohei0205.github.io/yamamuki-data/points/catalog-dev.json) の `testdata` |

地点に追加する画像は、画像ごとの出典・利用条件を各データセットの文書で確認する。

### 配布データの作成者と利用条件のファイル

配布データは、上の表の元データを [The yamamuki Authors](AUTHORS.md) が選び、照合・補正・加工して作っている。作成者は manifest の `metadata.authors` に記録し、元データの作者とは分けて扱う。元データの出典・利用条件・帰属表示は、これまでどおり `metadata.sources` に記録する。

各 Release には、そのデータの利用条件をまとめた `LICENSE.txt` を添付し、manifest の `licenseUrl` から参照できるようにする。`LICENSE.txt` には、データ全体のライセンス、出典ごとの利用条件と帰属表示、作成者、表示のお願いを記載する。OpenStreetMap 由来のデータは ODbL 1.0 の派生データベースとして配るため、本文 `ODbL-1.0.txt`（[LICENSES/ODbL-1.0.txt](LICENSES/ODbL-1.0.txt) の写し）も添付する。国土地理院由来のデータは、データ全体に一つのライセンスを定めず、出典ごとの利用条件に従う。

元データのライセンスが求める表示に加えて、できれば作成者も表示してほしい。表示の例は次のとおり。この表示はお願いで、義務ではない。

```text
山データ：yamamuki-data（The yamamuki Authors）
```

### ビューアーが利用する外部データ

ビューアーが実行時に取得する背景地図・行政区域の境界データは、配布する地点データ・地表SQLite・補足には収録しない。ローカルで開くデータの出典と利用条件は、上の「配布データと補足」と各ファイルの出典メタデータを参照する。

#### ブラウザー版

[地点データビューアー](points/viewer.html) は、背景地図と所在地判定用の境界データを取得する。

| 用途 | 出典 | 利用条件・詳細 |
|---|---|---|
| 背景地図 | 地理院タイル | [地理院タイルの案内](https://maps.gsi.go.jp/development/ichiran.html) |
| 所在地判定 | 共同通信社の [japan-choropleth](https://github.com/kyodo-official/japan-choropleth) が加工した国土交通省「国土数値情報 行政区域データ 2025 年版」 | CC BY 4.0。[ビューアーの説明](points/README.md#地点データをブラウザで確認する) |

#### ネイティブ版

[データビューワ](viewer/README.md) は、選択したオンライン地図の表示範囲のタイルを取得する。地表SQLiteだけを表示する場合、背景地図の取得は不要。地点の所在地を座標から判定するときは、市区町村の行政区域を表す境界データを取得する。境界データは所在地の参考判定に使い、地形・地表や海岸線の描画には使わない。

| 用途 | 出典 | 利用条件・詳細 |
|---|---|---|
| 背景地図（標準地図・淡色地図・白地図・写真・色別標高図・陰影起伏図・傾斜量図） | 地理院タイル | [地理院タイルの案内](https://maps.gsi.go.jp/development/ichiran.html)。種類やズームに応じた追加の出典も画面に表示する |
| 背景地図（OpenStreetMap標準） | © OpenStreetMap contributors | [著作権・ライセンス](https://www.openstreetmap.org/copyright)・[タイル利用方針](https://operations.osmfoundation.org/policies/tiles/) |
| 背景地図（OpenTopoMap） | OpenStreetMap、標高：SRTM・Sonny、© OpenTopoMap | [OpenTopoMapの出典とライセンス](https://opentopomap.org/about) |
| 背景地図（CyclOSM） | OpenStreetMap・CyclOSM、配信：OpenStreetMap France | [CyclOSM](https://www.cyclosm.org/)・[配信元の利用方針](https://www.openstreetmap.fr/usage/) |
| 背景地図（HOT） | OpenStreetMap・Humanitarian OpenStreetMap Team、配信：OpenStreetMap France | [HOT](https://www.hotosm.org/)・[配信元の利用方針](https://www.openstreetmap.fr/usage/) |
| 所在地判定 | 共同通信社の [japan-choropleth](https://github.com/kyodo-official/japan-choropleth#行政区域) が加工した国土交通省の行政区域データ | CC BY 4.0。[ネイティブ版の説明](viewer/README.md#地点一覧と地図) |

### コード・文書

リポジトリのコード・文書全体に適用するライセンスファイルは置いていない。配布データの利用条件を、コードや文書全体のライセンスとして扱わない。

ネイティブビューワの輪郭優先補間は AMD FidelityFX FSR 1 EASU を基にした WGSL 実装を含む。該当部分は MIT License。[著作権表示と利用条件](viewer/THIRD_PARTY_NOTICES.txt)を配布物にも同梱する。
