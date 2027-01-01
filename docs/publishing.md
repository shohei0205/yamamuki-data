# 公開ガイド

[開発ガイド](development.md) · [リリース一覧](https://shohei0205.github.io/yamamuki-data/releases/) · [正式版の Release 一覧](https://github.com/shohei0205/yamamuki-data/releases?q=draft%3Afalse+prerelease%3Afalse)

## 下書きを準備する

作業ブランチでは地点データを生成・検査し、成果物を Actions の Artifacts に保存する。下書きの作成、試用公開、正式公開は `main` で行う。

[下書き Release の一覧](https://github.com/shohei0205/yamamuki-data/releases?q=draft%3Atrue)（リポジトリへの書き込み権限が必要）

生成したデータは [GitHub Releases](https://github.com/shohei0205/yamamuki-data/releases) に置く。元データとデータ本体は原則として git に含めない。国土地理院の山頂は補足適用前の地点 JSON と出典要約 JSON をコミットし、Action で補足を適用して Release を作る。

- **地点**は[データセットごとの生成手順](development.md#データを作る)に従い、生成 Action で配布ファイルを下書きに添付する。
- **[地表](../surface/docs/development.md#地表データの公開)・[地形](../terrain/docs/development.md#地形データの公開)** はローカルで生成したファイルを受け渡し用の下書きに添付する。種類ごとの加工・検査 Action で同じ下書きを配布用に整える。

下書きの間は添付ファイルを変更できる。試用公開した時点でタグ・添付ファイル・取得 URL を固定し、正式公開後も維持する。

## 確認済みデータの公開

データビューワも、生成した Draft を共通の試用公開・正式公開 Action で公開する。ビューワは ZIP と `SHA256SUMS.txt` を検証し、Pages やデータカタログは更新しない。操作と SHA-256 の指定方法は [ビューワの公開手順](../viewer/docs/development.md#配布版の公開) を参照する。

1. 生成または加工・検査 Action の Summary から下書き Release を開き、検査結果とデータの差分を確認する。
2. 「共通：Draft-release を試用公開」で、`tag` に下書きの URL またはタグを指定する。Action が添付ファイルを再検証し、同じタグの Pre-release として一般公開する。
3. 試用公開した Release を、利用するアプリの開発版で確認する。
4. 確認が済んだら、「共通：Pre-release を正式公開」で同じタグを指定する。Actionが再検証してPre-releaseの指定を解除する。地点データは正式版カタログも更新する。

`sha256` は空欄なら Release の検査結果から取得する。確認内容と公開理由は任意で、正式公開時に Release の説明へ記録する。Pages に初めて配置する場合は `initialize_pages` を選ぶ。

共通形式（manifest・地点 JSON とも版 6）の地点データは、`<データ ID>-<版>` と添付 manifest の `version` から対象を判定する。

OSM 山頂は `osm-peaks-<version>`、国土地理院山頂は `gsi-peaks-<version>`、山域は `mountain-areas-<version>`、ランドマークは `landmarks-<version>`、国土地理院の湖沼・ダムは `gsi-lakes-dams-<version>` を使う。

正式公開が成功したあとに `points/<データ ID>/manifest.json` と正式版カタログを更新する。地表・地形の SQLite に対応する manifest は Release の Assets で提供する。

## Release名の規則

地点・地表・地形・ネイティブビューワに共通する規則。Release名（画面に表示するタイトル）には日本語やデータのバージョン番号を含めない。

| 状態 | Release名 |
|---|---|
| Draft | `[draft] <データ名>-<UTC日時>-<Run ID>-<試行番号>` |
| 試用公開（Pre-release）・正式公開 | `<データ名>-<UTC日時>-<Run ID>-<試行番号>` |

データ名は `osm-peaks`・`gsi-peaks`・`mountain-areas`・`landmarks`・`gsi-lakes-dams`・`esa-worldcover`・`gsi-photo`・`gsi-elevation`・`gsi-terrain`・`viewer`。UTC日時は `yyyyMMddTHHmmssZ`、Run IDと試行番号はGitHub Actionsの実行情報を使う。例：`[draft] osm-peaks-20261112T000032Z-43123965055-1`。試用公開時に先頭の `[draft] ` だけを外し、正式公開でも同じ名前を維持する。

地表はローカルからDraftを添付する時点では `[draft] <配布ID>-<UTC日時>` の仮名（配布IDは `esa-worldcover`・`gsi-photo`・`gsi-elevation`）を使い、加工・検査Actionの実行時UTC日時・Run ID・試行番号から配布識別子を確定する。manifestの `version`・`datasets[].dataVersion`、SQLiteの `data_version`、Releaseの予定タグと表示名は同じ識別子を使う。加工の再実行では識別子と名前を維持する。

`[draft] ` はRelease名だけに付ける。タグの予定名・添付ファイル名・manifest内のURLには付けない。Draft時点ではGitタグの実体を作らず、予定のタグ名と対象コミットSHAだけを記録する。Draftを削除すれば同じ版で作り直せる。Gitタグは試用公開時に対象コミットSHAで確定し、正式公開まで同じものを維持する。データ版はSQLiteやmanifestのメタデータで管理する。

## 実行概要の確認

OSM 山頂の生成と共通の公開 Action は、処理の冒頭に Summary へ実行パラメーターを表示する。ブランチ・イベント・実行者・実行回数・配布先に加え、手動公開では操作と入力 URL またはタグ・SHA-256・確認内容と公開理由・Pages 初期化の指定を表示する。空欄の場合の扱いも明記する。データ固有の入力項目と検査結果は各 README を参照する。

Pages を更新する公開ジョブの Summary には、公開後の Release の URL、配置する manifest の固定 URL と Pages の配置結果を表示する。`main` で山頂データを生成したときは、Summary に下書き Release の URL とタグを表示する。試用公開では Release の URL とタグを表示し、Pages の参照先は正式公開・復旧時に更新する。単体テストのダミーデータは Summary に出さない。過去の実行に保存された Summary は書き換わらない。

## 公開前の Draft を整理する

`main` で「共通：古い Draft を一覧にする」を実行し、Summary の候補を確認する。対象は作成から 7 日以上経ち、公開日時が記録されていない整理用マーカー付きの Draft。山頂・地表・地形など、データの種類やタグの命名形式は問わない。

削除する場合は「共通：古い Draft を削除する」にタグを 1 件指定する。Action は削除直前に、Release ID とタグ、整理用マーカー、作成から 7 日以上経過していること、Draft かつ公開日時が未記録であることを再確認する。状態の取得・確認に失敗した場合は停止する。Pre-release・正式版と Git タグは削除しない。公開 Action と同じグループで直列実行し、公開操作との競合を防ぐ。カタログやアプリ側の参照先は確認しない。

毎週月曜の日本時間 12:00 に「共通：古い Draft を定期整理」も同じ条件で実行する。整理用マーカーは `<!-- yamamuki-data:temporary-draft:v1 -->`。試用公開時にマーカーを外す。Draft を長く保持する場合は、本文からこのマーカーを取り除く。

Pre-release として一般公開した版は、正式公開しない場合も添付ファイルと取得 URL を保持する。

## リリース一覧の更新

[リリース一覧の「地点」](https://shohei0205.github.io/yamamuki-data/releases/?group=points)に山頂とランドマークをまとめて表示する。旧リンクの `group=peaks` でも「地点」が開く。

リリース一覧には、GitHub Actions が認証なしで取得した正式版と試用版を載せる。ブラウザは GitHub Pages 上の静的ファイルを読み込む。GitHub 上でリリースを公開・編集・削除したときや、試用公開の Action が成功したときに一覧を更新する。正式公開の Action は、その実行内で一覧も更新する。下書きは GitHub の下書き Release 一覧で確認できる。

正式公開・復旧で、正式版の manifest・カタログ・履歴を更新する。既存の開発版カタログとその参照先は公開当時の内容で残す。サイトは Actions から直接配置する。

## Pages への配置と参照先の復旧

利用開始時に、リポジトリの Settings → Pages → Build and deployment の Source を **GitHub Actions** にし、`github-pages` 環境の配置元として `main` を許可する。

確認済みデータの正式公開・復旧では、Actions で manifest のサイトを生成し、`upload-pages-artifact` と `deploy-pages` で GitHub Pages に直接配置する。ソースは `main` に置き、配布専用ブランチや生成物のコミットは作らない。

サイト全体の更新には `/catalog.json` を使う。`schemaVersion: 1` とし、`manifests` にパスと manifest の対応、公開履歴も保存する。既存一覧からサイト全体を作り直し、対象のデータ・配布先だけを置き換える。他のデータ・配布先・履歴は引き継ぐ。これは [データ配布用の地点カタログ](../points/README.md#公開データのカタログ) とは別の一覧である。

Pages を更新するジョブは共通の `publish-data-pages` グループで直列化する。配置後は manifest 一覧・公開履歴・地点カタログが生成内容と一致するまで最大 55 秒待ち、反映を確認してからジョブを完了する。既存一覧の取得や検証に失敗した場合は配置しない。404 の場合も通常の公開では停止し、初期化を明示した初回の手動公開だけが一覧を新しく作る。

配置時にファイルを削除してから上げ直す時間は生じない。キャッシュにより更新前の manifest が返る場合はあるが、履歴版を残すため、その manifest でも対応するデータ本体を取得できる。アプリは通信や検証に失敗したら保存済みデータを維持して再試行する。

参照先の更新に失敗した場合は、「共通：Pre-release を正式公開」で、公開済みの正式版の URL またはタグを指定して復旧する。履歴版のデータ本体は再生成・再アップロードしない。公開済みの履歴 Release には不変化を適用できる。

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

## 公開処理の実装

公開入口の `release_tools/publish_reviewed.py` がmanifestの形式から地点・地表の処理を選ぶ。地表は検査記録に従って `surface/scripts/publish_release.ps1` を呼び、SQLiteの全添付を照合する。地点の手動公開の検証は `release_tools/point_release.py`、Release の取得・Pages・公開履歴の共通処理は `release_tools/release_data.py` にまとめる。OSM の生成時の比較と下書き作成は `points/osm-peaks/scripts/release_data.py`、GSI の検証・snapshot・配布ファイルの生成は `points/gsi-peaks/scripts/release_snapshot.py` に置き、共通の公開処理を呼び出す。OSM・国土地理院の山頂は同じ処理を使い、manifest の形式・版・取得 URL、データ本体のサイズ・SHA-256、地点の ID・座標・出典・件数、添付されたオリジナルと補足から配布地点を再現できるかを確認する。生成時の出典固有の検査は、各データの生成処理で行う。旧形式の Release は従来の検証を使う。
