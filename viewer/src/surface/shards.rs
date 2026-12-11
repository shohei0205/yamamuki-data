use super::{Dataset, LevelStats, Source, TileReader, read_layer_stats};
use crate::map::Tile;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};
use yamamuki_data_sqlite::{self as db, rusqlite::Connection};

#[derive(Deserialize, Serialize)]
pub(crate) struct Index {
    pub dataset_id: String,
    pub version: String,
    pub sections: Vec<Section>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Section {
    pub z: u32,
    pub x: u32,
    pub y: u32,
    pub sha256: String,
}

pub(super) fn recognizes(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".range-surface.json")
}

pub(crate) struct Catalog {
    paths: HashMap<Tile, PathBuf>,
}

fn max_level(dataset: &Dataset) -> Option<u32> {
    dataset
        .layers
        .iter()
        .flat_map(|layer| &layer.levels)
        .chain(dataset.elevation.iter().flat_map(|layer| layer.levels()))
        .map(|level| level.z)
        .max()
}

impl Catalog {
    pub(super) fn open(path: PathBuf) -> Result<Source> {
        let index: Index = serde_json::from_reader(std::fs::File::open(&path)?)?;
        let dir = path.parent().context("区画の保存先がありません")?;
        let mut paths = HashMap::new();
        let mut dataset: Option<Dataset> = None;
        let mut finest = None;
        let mut bytes = 0;
        for section in index.sections {
            ensure!(
                matches!(section.z, 5 | 9)
                    && section.x < 1 << section.z
                    && section.y < 1 << section.z
                    && section.sha256.len() == 64
                    && section.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "地表区画の索引が不正です"
            );
            let tile = Tile {
                z: section.z,
                x: section.x,
                y: section.y,
            };
            let shard = dir.join(format!("{}.sqlite3", section.sha256.to_ascii_lowercase()));
            let mut source = Source::open_sqlite(shard.clone(), true)?;
            ensure!(
                source.datasets.len() == 1,
                "地表区画に複数のデータセットがあります"
            );
            let part = Arc::try_unwrap(source.datasets.pop().unwrap())
                .ok()
                .context("地表区画の情報を取得できません")?;
            ensure!(
                part.info.id == index.dataset_id && part.info.data_version == index.version,
                "地表区画のデータセットが索引と一致しません"
            );
            ensure!(
                paths.insert(tile, shard).is_none(),
                "地表の区画が重複しています"
            );
            bytes += source.size_bytes.unwrap_or_default();
            let part_finest = max_level(&part);
            if let Some(dataset) = &mut dataset {
                ensure!(
                    dataset.key == part.key,
                    "地表区画のデータセット番号が一致しません"
                );
                ensure!(dataset.info.format_version == part.info.format_version, "地表区画の形式の版が一致しません");
                if let Some(layer) = part.elevation {
                    if let Some(existing) = &mut dataset.elevation {
                        existing.append(layer)?;
                    } else {
                        dataset.elevation = Some(layer);
                    }
                }
                for mut layer in part.layers {
                    if let Some(existing) =
                        dataset.layers.iter_mut().find(|item| item.key == layer.key)
                    {
                        ensure!(existing.id == layer.id, "地表区画のレイヤーが一致しません");
                        for level in layer.levels.drain(..) {
                            if !existing.levels.iter().any(|item| item.z == level.z) {
                                existing.levels.push(level);
                            }
                        }
                        existing.levels.sort_by_key(|level| level.z);
                    } else {
                        dataset.layers.push(layer);
                    }
                }
                for axis in 0..2 {
                    dataset.bounds[0][axis] = dataset.bounds[0][axis].min(part.bounds[0][axis]);
                    dataset.bounds[1][axis] = dataset.bounds[1][axis].max(part.bounds[1][axis]);
                }
                dataset
                    .coverage
                    .append(part.coverage, part_finest.cmp(&finest));
            } else {
                dataset = Some(part);
            }
            finest = finest.max(part_finest);
        }
        let mut dataset = dataset.context("表示できる地表区画がありません")?;
        dataset
            .layers
            .sort_by_key(|layer| (layer.draw_order, layer.key));
        Ok(Source {
            identity: path.canonicalize().unwrap_or_else(|_| path.clone()),
            path,
            shards: Some(Arc::new(Self { paths })),
            size_bytes: Some(bytes),
            datasets: vec![Arc::new(dataset)],
        })
    }

    pub(super) fn layer_stats(&self, dataset: i64, layer: i64) -> Result<Vec<LevelStats>> {
        let mut totals = BTreeMap::<u32, LevelStats>::new();
        for path in self.paths.values() {
            for stat in read_layer_stats(path, dataset, layer)? {
                let total = totals.entry(stat.z).or_insert(LevelStats {
                    z: stat.z,
                    pixels: stat.pixels,
                    tiles: 0,
                    bytes: 0,
                });
                total.tiles += stat.tiles;
                total.bytes += stat.bytes;
            }
        }
        Ok(totals.into_values().rev().collect())
    }
}

pub(crate) struct Reader {
    catalog: Arc<Catalog>,
    opened: RefCell<HashMap<Tile, Connection>>,
}

impl Reader {
    pub(crate) fn new(catalog: Arc<Catalog>) -> Self {
        Self {
            catalog,
            opened: RefCell::default(),
        }
    }
}

impl TileReader for Reader {
    fn read_tile(
        &self,
        dataset: i64,
        layer: i64,
        tile: Tile,
    ) -> Result<Option<image::DynamicImage>> {
        let z = if tile.z < 9 { 5 } else { 9 };
        let shift = tile.z.saturating_sub(z);
        let section = Tile {
            z,
            x: tile.x >> shift,
            y: tile.y >> shift,
        };
        let Some(path) = self.catalog.paths.get(&section) else {
            return Ok(None);
        };
        let mut opened = self.opened.borrow_mut();
        if !opened.contains_key(&section) {
            if opened.len() >= 16 {
                opened.clear();
            }
            opened.insert(section, db::open(path)?);
        }
        opened[&section].read_tile(dataset, layer, tile)
    }
}
