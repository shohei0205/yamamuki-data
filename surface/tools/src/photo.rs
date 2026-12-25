use crate::write_database;
use anyhow::{Context, Result, ensure};
use libwebp_sys::{WebPEncodeRGB, WebPFree};
use serde_json::json;
use std::{collections::BTreeSet, fs, path::Path};
use yamamuki_data_sqlite as db;

const SOURCE: &str = "地理院タイル（写真）";

const MAX_BYTES: u64 = 300_000_000;
const QUALITIES: &[u8] = &[85, 80, 75, 65, 50];

fn compress(jpeg: &[u8], quality: u8) -> Result<Vec<u8>> {
    let rgb = db::decode_tile(3, jpeg, 256)?.into_rgb8();
    let mut output = std::ptr::null_mut();
    // decode_tile で検査した 256 × 256 の RGB 画像を渡し、libwebp の領域はコピー後に解放する。
    let len =
        unsafe { WebPEncodeRGB(rgb.as_ptr(), 256, 256, 256 * 3, quality.into(), &mut output) };
    ensure!(
        len > 0 && !output.is_null(),
        "写真の WebP 圧縮に失敗しました"
    );
    let bytes = unsafe { std::slice::from_raw_parts(output, len) }.to_vec();
    unsafe { WebPFree(output.cast()) };
    Ok(bytes)
}

pub fn pack(output: &Path, version: &str, tiles: &Path) -> Result<()> {
    let root = tiles.parent().context("写真タイル一覧の場所が不明です")?;
    let rows: Vec<[u32; 3]> = serde_json::from_slice(&fs::read(tiles)?)?;
    pack_rows(output, version, root, &rows)
}

pub fn pack_rows(output: &Path, version: &str, root: &Path, rows: &[[u32; 3]]) -> Result<()> {
    ensure!(
        version
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && version
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "データ版が不正です"
    );
    let mut unique = BTreeSet::new();
    let mut levels = BTreeSet::new();
    for &[z, x, y] in rows {
        ensure!(
            (5..=12).contains(&z) && x < 1 << z && y < 1 << z && unique.insert([z, x, y]),
            "写真のタイル座標が範囲外または重複しています: {z}/{x}/{y}"
        );
        levels.insert(z);
    }
    let maximum = *levels.last().context("写真タイル一覧が空です")?;
    ensure!(
        maximum >= 9 && levels.iter().copied().eq(5..=maximum),
        "写真には z5 から上限までの各ズームが必要です（上限は z9〜12）"
    );
    write_database(output, true, |connection| {
        write_photos(
            connection, version, root, rows, &levels, QUALITIES, MAX_BYTES,
        )
    })
}

fn write_photos(
    connection: &mut db::rusqlite::Connection,
    version: &str,
    root: &Path,
    rows: &[[u32; 3]],
    levels: &BTreeSet<u32>,
    qualities: &[u8],
    limit: u64,
) -> Result<()> {
    for &quality in qualities {
        let metadata = json!({
            "coverage": {"regions": ["JP"]},
            "authors": [{
                "name": "The yamamuki Authors",
                "role": "配布データの編集・加工",
                "url": "https://github.com/shohei0205/yamamuki-data/blob/main/AUTHORS.md",
            }],
            "sources": [{
                "name": SOURCE,
                "source": "https://maps.gsi.go.jp/development/ichiran.html",
                "license": "国土地理院コンテンツ利用規約 https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html",
                "attribution": concat!(
                    "出典：国土地理院（地理院タイル・写真）。",
                    "Images on 世界衛星モザイク画像 obtained from site https://lpdaac.usgs.gov/data_access ",
                    "maintained by the NASA Land Processes Distributed Active Archive Center (LP DAAC), ",
                    "USGS/Earth Resources Observation and Science (EROS) Center, Sioux Falls, South Dakota, ",
                    "(2015). Source of image data product. ",
                    "データソース：Landsat8画像（GSI,TSIC,GEO Grid/AIST）, ",
                    "Landsat8画像（courtesy of the U.S. Geological Survey）, 海底地形（GEBCO）"
                ),
                "changes": format!("日本周辺の写真タイルを選び、JPEG から非可逆 WebP（品質 {quality}）に変換して SQLite に収録"),
            }],
        });
        let tx = connection.transaction()?;
        tx.execute(
            "INSERT INTO datasets VALUES(1,'gsi-photo-japan','surface','日本全国の写真（国土地理院）',?1,1,?2)",
            (version, metadata.to_string()),
        )?;
        tx.execute(
            "INSERT INTO surface_layers VALUES(1,1,'photo','rgb',0,?1,?2)",
            (
                json!([SOURCE]).to_string(),
                json!({"webpQuality":quality,"completeTileExtent":true}).to_string(),
            ),
        )?;
        for z in levels {
            tx.execute(
                "INSERT INTO surface_levels VALUES(1,1,?1,?2,256)",
                (z, format!("z{z}")),
            )?;
        }
        {
            let mut insert = tx.prepare("INSERT INTO surface_tiles VALUES(1,1,?1,?2,?3,2,?4)")?;
            for &[z, x, y] in rows {
                let path = root.join(format!("{z}/{x}/{y}.jpg"));
                let payload = fs::read(&path).with_context(|| path.display().to_string())?;
                let payload =
                    compress(&payload, quality).with_context(|| path.display().to_string())?;
                insert.execute((z, x, y, payload))?;
            }
        }
        db::recompute_surface_coverage(&tx, 1)?;
        // 提供範囲と索引を含む確定時のサイズを調べ、上限を超えたら原本から作り直す。
        let pages: u64 = tx.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let page_size: u64 = tx.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let bytes = pages * page_size;
        eprintln!("写真の WebP 品質 {quality}: {bytes} バイト");
        if bytes <= limit {
            tx.commit()?;
            return Ok(());
        }
        tx.rollback()?;
    }
    anyhow::bail!("写真の SQLite を {limit} バイト以内に収められませんでした")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{RgbImage, codecs::jpeg::JpegEncoder};

    #[test]
    fn retry_from_original_and_enforce_file_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut jpeg = Vec::new();
        let rgb = RgbImage::from_fn(256, 256, |x, y| {
            image::Rgb([(x * y) as u8, x as u8, y as u8])
        });
        JpegEncoder::new_with_quality(&mut jpeg, 100).encode_image(&rgb)?;
        fs::create_dir_all(dir.path().join("5/0"))?;
        fs::write(dir.path().join("5/0/0.jpg"), &jpeg)?;
        let generate = |path: &Path, qualities: &[u8], limit| {
            write_database(path, true, |conn| {
                write_photos(
                    conn,
                    "test",
                    dir.path(),
                    &[[5, 0, 0]],
                    &BTreeSet::from([5]),
                    qualities,
                    limit,
                )
            })
        };
        let base = dir.path().join("base.sqlite3");
        generate(&base, &[50], MAX_BYTES)?;
        let limit = fs::metadata(base)?.len();
        let output = dir.path().join("test.sqlite3");
        assert!(generate(&output, &[85, 50], limit - 1).is_err());
        assert!(!output.exists());
        generate(&output, &[85, 50], limit)?;
        assert_eq!(fs::metadata(&output)?.len(), limit);
        let conn = db::open(&output)?;
        let payload: Vec<u8> =
            conn.query_row("SELECT payload FROM surface_tiles", [], |r| r.get(0))?;
        assert_eq!(payload, compress(&jpeg, 50)?);
        assert_eq!(db::surface_layers(&conn, 1)?[0].settings["webpQuality"], 50);
        Ok(())
    }
}
