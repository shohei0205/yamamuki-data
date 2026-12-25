use super::*;
use db::rusqlite::Connection;
use image::{RgbImage, codecs::jpeg::JpegEncoder};
use serde_json::Value;
use surface_tool::photo::{pack, pack_rows};
use tempfile::tempdir;

fn rows() -> Vec<Tile> {
    (5..=12)
        .map(|z| [z, 3620 >> (12 - z), 1613 >> (12 - z)])
        .collect()
}

fn jpeg() -> Vec<u8> {
    let mut data = Vec::new();
    JpegEncoder::new(&mut data)
        .encode_image(&RgbImage::new(256, 256))
        .unwrap();
    data
}

#[test]
fn coordinates_filter_dataset_layers_and_zoom() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("reference.sqlite3");
    let conn = Connection::open(&path)?;
    db::initialize(&conn)?;
    conn.execute_batch(
        "
        INSERT INTO datasets VALUES(1,'esa-worldcover-japan','surface','ESA','test',1,'{}'),
                                   (2,'other','surface','other','test',1,'{}');
        INSERT INTO surface_layers VALUES(1,1,'forest','mask',0,'[]','{}'),
                                         (1,2,'water','mask',1,'[]','{}'),
                                         (2,1,'other','mask',0,'[]','{}');
        INSERT INTO surface_levels VALUES(2,1,5,'z5',256);
        INSERT INTO surface_tiles VALUES(2,1,5,0,0,1,x'00');",
    )?;
    for &[z, x, y] in &rows()[..7] {
        for layer in [1, 2] {
            conn.execute(
                "INSERT INTO surface_levels VALUES(1,?1,?2,?3,256)",
                (layer, z, format!("z{z}")),
            )?;
            conn.execute(
                "INSERT INTO surface_tiles VALUES(1,?1,?2,?3,?4,1,x'00')",
                (layer, z, x, y),
            )?;
        }
    }
    assert_eq!(coordinates(&path, 9)?, rows()[..5]);
    assert!(coordinates(&path, 12).is_err());
    Ok(())
}

#[test]
fn retry_and_reuse_cache() -> Result<()> {
    let dir = tempdir()?;
    let tile = &rows()[..1];
    let path = dir.path().join("5/28/12.jpg");
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, b"broken")?;
    let mut delays = Vec::new();
    let found = download(tile, dir.path(), |name, delay| {
        assert_eq!(name, "5/28/12.jpg");
        delays.push(delay.as_millis());
        match delays.len() {
            1 => Ok((503, vec![])),
            2 => Ok((200, b"invalid".to_vec())),
            _ => Ok((200, jpeg())),
        }
    })?;
    assert_eq!(delays, [250, 5000, 15000]);
    assert_eq!(found, tile);
    assert_eq!(fs::read(path)?, jpeg());
    assert_eq!(download(tile, dir.path(), |_, _| panic!("再取得"))?, tile);
    Ok(())
}

#[test]
fn missing_and_rate_limit() -> Result<()> {
    let dir = tempdir()?;
    let tiles = [[5, 28, 12], [5, 28, 13]];
    let found = download(&tiles, dir.path(), |name, _| {
        if name.ends_with("12.jpg") {
            Ok((200, jpeg()))
        } else {
            Ok((404, vec![]))
        }
    })?;
    assert_eq!(found, tiles[..1]);
    for (status, expected) in [(404, 1), (429, 1), (500, 3)] {
        let mut calls = 0;
        assert!(
            download(&tiles[1..], dir.path(), |_, _| {
                calls += 1;
                Ok((status, vec![]))
            })
            .is_err()
        );
        assert_eq!(calls, expected);
    }
    Ok(())
}

#[test]
fn reject_invalid_input_without_output() -> Result<()> {
    let dir = tempdir()?;
    let output = dir.path().join("bad.sqlite3");
    let list = dir.path().join("tiles.json");
    let rows = download(&rows(), dir.path(), |_, _| Ok((200, jpeg())))?;
    for invalid in [
        vec![],
        rows[1..].to_vec(),
        [rows.clone(), vec![rows[0]]].concat(),
        [rows.clone(), vec![[5, 32, 0]]].concat(),
        [rows.clone(), vec![[5, 0, 0]]].concat(),
    ] {
        fs::write(&list, serde_json::to_vec(&invalid)?)?;
        assert!(pack(&output, "test", &list).is_err());
        assert!(!output.exists());
    }
    fs::write(dir.path().join("5/28/12.jpg"), b"bad")?;
    assert!(pack_rows(&output, "test", dir.path(), &rows).is_err());
    assert!(!output.exists());
    Ok(())
}

#[test]
fn packages_keep_images_sources_and_coverage() -> Result<()> {
    let dir = tempdir()?;
    let config: Value = serde_json::from_str(include_str!("../release.json"))?;
    let full = &config["packages"]["all"];
    let output = dir.path().join(full["fileName"].as_str().unwrap());
    let rows = download(&rows(), dir.path(), |_, _| Ok((200, jpeg())))?;
    pack_rows(&output, "test", dir.path(), &rows)?;
    assert!(pack_rows(&output, "test", dir.path(), &rows).is_err());
    let source = db::open(&output)?;
    for package in std::iter::once(full).chain(full["splitPackages"].as_array().unwrap()) {
        let path = dir.path().join(package["fileName"].as_str().unwrap());
        let selection: db::SurfaceSelection = serde_json::from_value(package["levels"].clone())?;
        if path != output {
            surface_tool::write_database(&path, true, |conn| {
                db::copy_surface_selection(conn, &source, &selection)
            })?;
        }
        let conn = db::open(&path)?;
        let dataset = &db::datasets(&conn)?[0];
        assert_eq!(dataset.id, config["datasetId"]);
        assert!(dataset.metadata["coverage"]["geometry"].is_object());
        assert!(
            dataset.metadata["sources"][0]["attribution"]
                .as_str()
                .unwrap()
                .contains("Landsat8")
        );
        let layers = db::surface_layers(&conn, dataset.key)?;
        assert_eq!(layers.len(), 1);
        assert_eq!((&*layers[0].id, &*layers[0].role), ("photo", "rgb"));
        let mut stmt = conn.prepare("SELECT z,encoding,payload FROM surface_tiles ORDER BY z")?;
        let actual = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(layers[0].settings["webpQuality"], 85);
        assert_eq!(layers[0].settings["completeTileExtent"], true);
        assert_eq!(
            &actual.iter().map(|row| row.0).collect::<Vec<_>>(),
            selection["photo"].as_ref().unwrap()
        );
        for (z, encoding, bytes) in actual {
            assert_eq!(encoding, 2);
            assert_eq!(&bytes[12..16], b"VP8 ");
            db::decode_tile(2, &bytes, 256)?;
            let original: Vec<u8> =
                source.query_row("SELECT payload FROM surface_tiles WHERE z=?1", [z], |r| {
                    r.get(0)
                })?;
            assert_eq!(bytes, original);
        }
    }
    Ok(())
}
