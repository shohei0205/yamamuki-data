# ランドマークの開発ガイド

[ランドマークの利用方法](../README.md) · [地点データの開発ガイド](../../docs/development.md) · [共通の公開手順](../../../docs/publishing.md)

## 更新手順

1. 標準地図と標高タイル、施設の公式資料や設計図で位置と寸法を調べ、`landmarks.json` の `points` を直接編集する。手元で確認する場合は原本をそのまま開ける。
2. 新しい施設には `landmarks:` に英小文字・数字をハイフンで区切った識別子を続ける。施設名が変わっても ID は変えず、廃止した ID は別の施設に使わない。
3. `metadata.pointCount` と `metadata.sources`、[収録地点と測り方](../README.md#収録地点と測り方)、テストの期待値を更新する。出典に変更があれば[リポジトリの出典一覧](../../../README.md#配布データと補足)も更新する。

## テスト

リポジトリ直下で Python 3.12 を使う。共通の読み込み処理と[専用スキーマ](../../schemas/landmarks-v6.schema.json)で原本を検証し、ID の重複、地点数、座標、寸法、国土地理院の出典表示、アイコンを含まないことを確かめる。

```bash
python -m pip install -r points/requirements-geometry.txt -r points/landmarks/requirements.txt
python -m unittest discover -s points/landmarks/tests -v
```

## 配布ファイルの生成と公開

[テスト](#テスト)と同じ環境で次のコマンドを実行すると、公開せずに `points/landmarks/dist/` へ配布ファイルを作れる。版は例。

```bash
GH_REPO=shohei0205/yamamuki-data python -m points.landmarks.scripts.release_landmarks prepare --version 20261225T000000Z-1-1
```

- `landmarks.json.gz` は原本の共通情報に作成者を加え、gzip で圧縮した[地点 JSON 版 6](../../formats/data.md)。
- `manifest.json` は取得 URL・SHA-256・圧縮前後のサイズ・地点数・出典を含む[版 6 の manifest](../../../formats/manifest.md)。生成時に共通の公開処理で内容を照合する。
- `LICENSE.txt` には出典・利用条件・作成者を記載する。

[生成 Action](../../../.github/workflows/release-landmarks.yml) は手動で実行する。作業ブランチでは上記 3 ファイルを artifact に 7 日間保存する。`main` では同じファイルを下書き Release に添付し、再取得して照合する。施設名の利用条件と内容を確認したら、[共通の公開手順](../../../docs/publishing.md#確認済みデータの公開)で試用公開し、確認後に正式公開する。正式版の manifest は `points/landmarks/manifest.json` に掲載する。
