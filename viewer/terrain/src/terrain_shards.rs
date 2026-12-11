//! 保存した地形区画の一覧を開く。
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use yamamuki_data_sqlite as db;
use yamamuki_terrain::sqlite::Key;

pub struct Part {
    pub region: Key,
    pub path: PathBuf,
}

#[derive(Deserialize)]
pub struct Index {
    pub dataset_id: String,
    pub version: String,
    sections: Vec<Section>,
}

#[derive(Deserialize)]
struct Section {
    z: u32,
    x: u32,
    y: u32,
    sha256: String,
}

pub fn recognizes(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".range-terrain.json")
}

impl Index {
    pub fn open(path: &Path) -> Result<(Self, Vec<Part>)> {
        let index: Self = serde_json::from_reader(std::fs::File::open(path)?)?;
        let dir = path.parent().context("区画の保存先がありません")?;
        ensure!(!index.sections.is_empty(), "保存済みの地形区画がありません");
        let mut regions = BTreeSet::new();
        let mut parts = Vec::with_capacity(index.sections.len());
        for s in &index.sections {
            let region = (s.z, s.x, s.y);
            ensure!(
                matches!(s.z, 5 | 9)
                    && s.x < 1 << s.z
                    && s.y < 1 << s.z
                    && s.sha256.len() == 64
                    && s.sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && regions.insert(region),
                "保存済みの地形区画の索引が不正です"
            );
            parts.push(Part {
                region,
                path: dir.join(format!("{}.sqlite3", s.sha256)),
            });
        }
        Ok((index, parts))
    }

    pub fn dataset(&self, conn: &db::rusqlite::Connection) -> Result<db::Dataset> {
        let mut datasets = db::datasets(conn)?;
        ensure!(
            datasets.len() == 1
                && datasets[0].kind == "terrain"
                && datasets[0].id == self.dataset_id
                && datasets[0].data_version == self.version,
            "地形区画のデータセットが索引と一致しません"
        );
        Ok(datasets.remove(0))
    }
}

pub fn owns((z, x, y): Key, (band, sx, sy): Key) -> bool {
    let expected = if z < 9 { 5 } else { 9 };
    band == expected && z >= band && x >> (z - band) == sx && y >> (z - band) == sy
}
