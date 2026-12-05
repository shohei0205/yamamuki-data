use serde_json::{Value, json};
use yamamuki_data_sqlite::{
    self as db,
    rusqlite::{Connection, params},
};

fn container() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db::initialize(&db).unwrap();
    db.execute(
        "INSERT INTO datasets VALUES(1,'terrain','terrain','地形','1',1,?1)",
        [json!({"coverage":{"regions":["JP","KR"]},"language":"ja"}).to_string()],
    )
    .unwrap();
    db
}

fn level(db: &Connection, key: i64, z: u32, tiles: &[(u32, u32)]) {
    db.execute(
        "INSERT INTO terrain_levels VALUES(1,?1,?2,'{}')",
        params![key, z],
    )
    .unwrap();
    for &(x, y) in tiles {
        db.execute(
            "INSERT INTO terrain_tiles VALUES(1,?1,?2,?3,'test',x'01')",
            params![key, x, y],
        )
        .unwrap();
    }
}

fn coverage(db: &Connection) -> Value {
    db::datasets(db).unwrap()[0].metadata["coverage"].clone()
}

#[test]
fn all_actual_levels_and_finest_zoom_are_used_even_with_empty_levels() {
    let db = container();
    // level_key は z と一致するとは限らない。
    level(&db, 10, 2, &[(0, 0)]);
    level(&db, 20, 4, &[(12, 12)]);
    level(&db, 30, 12, &[]);
    db::recompute_terrain_coverage(&db, 1).unwrap();
    let saved = coverage(&db);
    assert_eq!(saved["geometry"]["type"], "MultiPolygon");
    assert_eq!(saved["regions"], json!(["JP", "KR"]));
    assert_eq!(db::datasets(&db).unwrap()[0].metadata["language"], "ja");
    assert_ne!(saved["geometry"], saved["finest"]["geometry"]);
    db.execute("DELETE FROM terrain_tiles WHERE level_key=10", [])
        .unwrap();
    db::recompute_terrain_coverage(&db, 1).unwrap();
    assert_eq!(coverage(&db)["geometry"], saved["finest"]["geometry"]);
    assert_eq!(
        coverage(&db)["geometry"],
        coverage(&db)["finest"]["geometry"]
    );
    db.execute("DELETE FROM terrain_levels WHERE NOT EXISTS(SELECT 1 FROM terrain_tiles t WHERE t.level_key=terrain_levels.level_key)", []).unwrap();
    db::validate(&db).unwrap();
}

#[test]
fn holes_islands_and_world_are_not_replaced_with_a_bounding_rectangle() {
    let db = container();
    let mut tiles = vec![(0, 0)];
    tiles.extend(
        (3..6).flat_map(|x| (3..6).filter_map(move |y| ((x, y) != (4, 4)).then_some((x, y)))),
    );
    level(&db, 77, 3, &tiles);
    db::recompute_terrain_coverage(&db, 1).unwrap();
    let polygons = coverage(&db)["geometry"]["coordinates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(polygons.len(), 2);
    assert_eq!(
        polygons
            .iter()
            .map(|p| p.as_array().unwrap().len() - 1)
            .sum::<usize>(),
        1
    );
    db.execute("DELETE FROM terrain_tiles", []).unwrap();
    db::recompute_terrain_coverage(&db, 1).unwrap();
    assert_eq!(coverage(&db), json!({"regions":["JP","KR"]}));
    level(&db, 88, 0, &[(0, 0)]);
    db::recompute_terrain_coverage(&db, 1).unwrap();
    assert_eq!(
        coverage(&db)["geometry"],
        coverage(&db)["finest"]["geometry"]
    );
    db.execute("DELETE FROM terrain_levels WHERE NOT EXISTS(SELECT 1 FROM terrain_tiles t WHERE t.level_key=terrain_levels.level_key)", []).unwrap();
    db::validate(&db).unwrap();
}
