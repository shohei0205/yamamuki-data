# 地形データの開発ガイド

[地形データの利用方法](../README.md) · [共通の開発ガイド](../../docs/development.md) · [公開ガイド](../../docs/publishing.md)

[国土地理院 DEM の地形データ](../gsi_dem/docs/development.md)はローカルの Rust 生成器で作る。元 DEM、作業用 SQLite、配布用 SQLite はコミットせず、配布物は GitHub Releases に添付する。

[提供範囲](../README.md#提供範囲と言語)は実際に収録したタイルから求める。分割後も各ファイルのタイルから再計算し、国・地域や言語の指定は保持する。

## フォルダー構成

```text
terrain/
  docs/            開発ガイド
  common/          地形の圧縮・復号・補間と共通SQLite読取
  formats/         地形固有のSQLite形式
  gsi_dem/         国土地理院データの生成器・設定・公開設定
  tools/           作業結果を配布形式へ格納するCLIと全XYZ検証
  scripts/         共通Release処理の地形用入口
```

共通コンテナの実装は `surface/common`、manifest・Draftの共通処理は既存の `surface/tools`・`surface/scripts`・`release_tools` を共有する。データセット固有の地形生成は `gsi_dem` に閉じる。

## 検査

```sh
cargo test --locked --workspace --manifest-path terrain/Cargo.toml
cargo test --locked --workspace --manifest-path viewer/Cargo.toml
```

外部データを使わずに、描画確認用のSQLiteを作れる。リポジトリのルートで実行する。

```sh
mkdir -p build/terrain
cargo run --locked --release --manifest-path terrain/Cargo.toml --bin terrain-tool -- fixture build/terrain/fixture.sqlite3
cargo run --locked --release --manifest-path terrain/Cargo.toml --bin terrain-tool -- validate build/terrain/fixture.sqlite3
cargo run --locked --release --manifest-path viewer/Cargo.toml -- --check-terrain build/terrain/fixture.sqlite3
```

地形のDraft加工・試用公開・正式公開の模擬検査も通常CIで実行する。外部データ不要の専用SQLiteを使い、GitHubへの通信・公開をモックする。手元での実行例:

```powershell
cargo run --locked --release --manifest-path terrain/Cargo.toml -p yamamuki-terrain --example release_fixture -- build/terrain/release-fixture.sqlite3
./surface/tests/publish_release.ps1 -Kind terrain -Database build/terrain/release-fixture.sqlite3 -DataTimestamp '2026-11-12T00:00:00Z'
```

この合成SQLiteは公開テスト専用で、配布データとして利用しない。

## 地形データの公開

生成・全画素監査をローカルで終えてから、[データセットの公開設定](../gsi_dem/release.json) を使う。手順は [国土地理院DEM](../gsi_dem/docs/development.md#配布sqliteと公開) を参照。Release名、DraftではGitタグを作らないこと、試用公開から正式公開へ進める規則は [公開ガイド](../../docs/publishing.md#release名の規則) に従う。

「地形：下書き Release 加工・検査」はアップロードされたSQLiteを再復号して確認し、配布識別子をUTC日時・Run ID・試行番号で確定する。SQLite内の `data_version`、manifestの `version`、Releaseの予定タグをそろえる。加工だけでは一般公開しない。その後の試用公開・正式公開には共通Actionを使う。

Windowsで空き容量30GB以上のドライブを指定できる場合、PNG準備から全レベル生成・保存後監査までのCLI試験も実行できる。

```powershell
$env:TERRAIN_SMOKE_ROOT = (Resolve-Path build/terrain).Path
cargo test --locked --release --manifest-path terrain/Cargo.toml -p terrain-gsi-dem --test cli -- --ignored --nocapture
```

## 既存SQLiteの再圧縮

整数XYZ・点の順序・親参照・データセット情報を保ち、制御点本文だけを最適化する。

```powershell
cargo run --release --locked --manifest-path terrain/Cargo.toml -p terrain-tool -- recompress build/terrain/gsi-terrain.sqlite3 build/terrain/gsi-terrain-optimized.sqlite3
```

出力は新規ファイルとし、既存のファイルを上書きしない。変換中と変換後に全XYZ・SHA-256・親依存を照合する。レベルごとの本文容量と復号時間も表示する。計測はI/O・親復元・SHA検査を除いた本文復号で、アプリの読み込み全体とは区別する。SQLiteの他のデータも保持する。

通常生成も、小さくなるタイルに大きなRiceブロック＋Zstandardを採用する。本文が増える場合はNQC1・NDC1を維持する。形式の詳細は[地形SQLite形式](../formats/sqlite.md#nqz1ndz1大きなriceブロックzstandard)を参照する。

圧縮候補の比較は `cargo run --release --locked --manifest-path terrain/Cargo.toml -p yamamuki-terrain --example codec_probe -- <SQLite> 1000` で実行できる。入力にはNQC1・NDC1を収録したSQLiteを指定する。全域から一定間隔で約1,000タイルを抽出し、全XYZを照合して容量・復号時間を比較する。
