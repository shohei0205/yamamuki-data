//! 地形公開処理の模擬テスト専用。実際の標高・全国生成物ではない。
use anyhow::{Result, ensure};
use serde_json::json;
use std::path::PathBuf;
use yamamuki_data_sqlite as db;
fn main() -> Result<()> {
    let output = PathBuf::from(std::env::args_os().nth(1).expect("出力先SQLite"));
    ensure!(!output.exists(), "新しい出力先を指定してください");
    let mut conn = db::rusqlite::Connection::open(output)?;
    db::initialize(&conn)?;
    yamamuki_terrain::fixture::create(&mut conn)?;
    let metadata = json!({"generation":{"scope":"national"},"sources":[{
        "name":"公開テスト専用の架空地形", "source":"外部データなしの合成値", "license":"CC0-1.0",
        "attribution":"模擬テスト専用・配布禁止", "changes":"合成制御点で全公開手順を検査"}]});
    conn.execute("UPDATE datasets SET id='gsi-terrain-japan', data_version='20261112T000000Z-12345-1', metadata_json=?1", [metadata.to_string()])?;
    db::validate(&conn)?;
    Ok(())
}
