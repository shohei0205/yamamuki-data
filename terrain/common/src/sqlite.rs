use crate::natural_codec;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};

pub const WORLD: f64 = 40075016.68557849;
pub const FORMAT_VERSION: i64 = 1;
pub const ENCODING: &str = "natural-controls-v1";
pub const COARSE_LEVELS: [(u32, f64); 2] = [(4, 1250.), (5, 625.)];
pub const LEVELS: [(u32, f64); 8] = [
    (6, 312.5),
    (7, 250.),
    (8, 187.5),
    (9, 156.25),
    (10, 125.),
    (11, 78.125),
    (12, 37.5),
    (13, 15.625),
];
pub type Key = (u32, u32, u32);

#[derive(Clone, Debug)]
pub struct Tile {
    pub origin: [i32; 2],
    pub count: usize,
    pub parents: Vec<Key>,
    pub hash: [u8; 32],
    pub controls: Vec<u8>,
}
impl Tile {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            self.count > 0
                && u32::try_from(self.count).is_ok()
                && self.parents.len() <= 4
                && self.controls.len() <= 16777216,
            "地形タイルの上限超過"
        );
        let mut bytes = b"NTS1".to_vec();
        for v in self.origin {
            bytes.extend(v.to_le_bytes());
        }
        bytes.extend((self.count as u32).to_le_bytes());
        bytes.extend((self.parents.len() as u32).to_le_bytes());
        bytes.extend(self.hash);
        for (z, x, y) in &self.parents {
            for v in [z, x, y] {
                bytes.extend(v.to_le_bytes());
            }
        }
        bytes.extend((self.controls.len() as u32).to_le_bytes());
        bytes.extend(&self.controls);
        Self::decode(&bytes)?;
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("tile_envelope_parse");

        ensure!(
            bytes.len() >= 56 && bytes.len() <= 16777320 && &bytes[..4] == b"NTS1",
            "地形タイルの形式・長さが不正です"
        );
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let origin = [
            i32::from_le_bytes(bytes[4..8].try_into()?),
            i32::from_le_bytes(bytes[8..12].try_into()?),
        ];
        let count = u32_at(12) as usize;
        let parent_count = u32_at(16) as usize;
        ensure!(
            count > 0 && parent_count <= 4 && bytes.len() >= 56 + parent_count * 12,
            "地形タイルの点数・親数が不正です"
        );
        let mut parents = Vec::new();
        for i in 0..parent_count {
            let at = 52 + i * 12;
            let key = (u32_at(at), u32_at(at + 4), u32_at(at + 8));
            ensure!(
                key.0 <= 30 && key.1 < (1u32 << key.0) && key.2 < (1u32 << key.0),
                "親タイル座標が不正です"
            );
            parents.push(key);
        }
        let at = 52 + parent_count * 12;
        let length = u32_at(at) as usize;
        ensure!(
            length <= 16777216 && at + 4 + length == bytes.len() && length >= 24,
            "制御点BLOBの長さが不正です"
        );
        let controls = bytes[at + 4..].to_vec();
        ensure!(
            [b"NQC1", b"NDC1", b"NQZ1", b"NDZ1"].contains(&controls[..4].try_into().unwrap()),
            "制御点形式が未対応です"
        );
        ensure!(
            u32::from_le_bytes(controls[4..8].try_into()?) as usize == count
                && u32::from_le_bytes(controls[8..12].try_into()?) as usize == parent_count,
            "制御点ヘッダーと外側ヘッダーが不一致です"
        );
        if &controls[..4] == b"NQC1" || &controls[..4] == b"NQZ1" {
            ensure!(parents.is_empty(), "独立タイルに親参照があります");
        }
        Ok(Self {
            origin,
            count,
            parents,
            hash: bytes[20..52].try_into()?,
            controls,
        })
    }
}

pub fn point_hash(points: &[[i32; 3]]) -> [u8; 32] {
    #[cfg(feature = "decode-profile")]
    let _timing = crate::decode_profile::span("xyz_sha256");

    let mut hash = Sha256::new();
    for p in points {
        for v in p {
            hash.update(v.to_le_bytes());
        }
    }
    hash.finalize().into()
}

struct DecodedTile {
    points: Arc<Vec<[i32; 3]>>,
    // 自分と祖先ごとの最大相対深さ。別の子から参照しても制限を再検査できる。
    dependencies: Vec<(Key, usize)>,
}

pub struct Database {
    pub connection: Connection,
    pub dataset: i64,
    pub generation: String,
    pub credits: String,
    levels: HashMap<u32, i64>,
    pub catalog: HashMap<Key, usize>,
    /// 元DEMに対する上下の許容誤差の大きい方。表示側のLOD選択に使う。
    pub level_errors: HashMap<u32, f64>,
    pub fixed_slope_levels: HashSet<u32>,
    cache: HashMap<Key, DecodedTile>,
}
impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_internal(path, true)
    }
    /// 閲覧用索引のキャッシュを利用する呼出し元向け。XYZの復号・検査は通常と同じ。
    pub fn open_metadata(path: &Path) -> Result<Self> {
        Self::open_internal(path, false)
    }
    fn open_internal(path: &Path, read_index: bool) -> Result<Self> {
        let connection = yamamuki_data_sqlite::open(path)?;
        let sets = yamamuki_data_sqlite::datasets(&connection)?;
        let sets = sets
            .iter()
            .filter(|d| d.kind == "terrain" && d.format_version == FORMAT_VERSION)
            .collect::<Vec<_>>();
        ensure!(
            sets.len() == 1,
            "対応する地形データセットを1件収録したSQLiteを指定してください"
        );
        let credits = sets[0].metadata["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|source| source["attribution"].as_str())
            .collect::<Vec<_>>()
            .join(" ／ ");
        let dataset = sets[0].key;
        yamamuki_data_sqlite::terrain_zooms(&connection, dataset)?;
        let generation = sets[0].data_version.clone();
        let mut levels = HashMap::new();
        let mut level_errors = HashMap::new();
        let mut fixed_slope_levels = HashSet::new();
        {
            let mut query = connection.prepare(
                "SELECT z,level_key,settings_json FROM terrain_levels WHERE dataset_key=?1",
            )?;
            let rows = query.query_map([dataset], |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (z, key, raw) = row?;
                let settings: serde_json::Value = serde_json::from_str(&raw)?;
                if let Some(encoding) = settings.get("encoding") {
                    ensure!(
                        encoding == ENCODING,
                        "未対応の地形レベル形式です: {encoding}"
                    );
                }
                if let Some(mode) = settings.get("slopeMode") {
                    if mode == crate::natural_local_gradient::FIXED_SLOPE_MODE {
                        fixed_slope_levels.insert(z);
                    } else {
                        anyhow::bail!("未対応の傾き方式です: {mode}");
                    }
                }
                let up = settings["errorUpMetres"]
                    .as_f64()
                    .context("上向き許容誤差がありません")?;
                let down = settings["errorDownMetres"]
                    .as_f64()
                    .context("下向き許容誤差がありません")?;
                ensure!(
                    up.is_finite() && up > 0. && down.is_finite() && down > 0.,
                    "許容誤差が不正です"
                );
                level_errors.insert(z, up.max(down));
                ensure!(
                    z <= 30 && levels.insert(z, key).is_none(),
                    "地形のズームが不正または重複しています"
                );
            }
        }
        let catalog = if read_index {
            Self::read_index(&connection, dataset)?
        } else {
            HashMap::new()
        };
        Ok(Self {
            connection,
            dataset,
            generation,
            credits,
            levels,
            level_errors,
            fixed_slope_levels,
            catalog,
            cache: HashMap::new(),
        })
    }
    fn read_index(connection: &Connection, dataset: i64) -> Result<HashMap<Key, usize>> {
        let mut catalog = HashMap::new();
        {
            let mut stmt=connection.prepare("SELECT l.z,t.x,t.y,t.encoding,substr(t.payload,1,20) FROM terrain_tiles t JOIN terrain_levels l USING(dataset_key,level_key) WHERE dataset_key=?1")?;
            let mut rows = stmt.query([dataset])?;
            while let Some(row) = rows.next()? {
                let key = (row.get(0)?, row.get(1)?, row.get(2)?);
                ensure!(
                    row.get::<_, String>(3)? == ENCODING,
                    "未対応の地形圧縮形式です"
                );
                let header: Vec<u8> = row.get(4)?;
                ensure!(
                    header.len() == 20 && &header[..4] == b"NTS1",
                    "地形タイルヘッダーが不正です"
                );
                ensure!(
                    key.0 <= 30 && key.1 < (1u32 << key.0) && key.2 < (1u32 << key.0),
                    "地形タイル座標が範囲外です"
                );
                let count = u32::from_le_bytes(header[12..16].try_into()?) as usize;
                ensure!(count > 0, "制御点数が上限超過です");
                ensure!(
                    catalog.insert(key, count).is_none(),
                    "地形ズームが重複しています"
                );
            }
        }
        ensure!(!catalog.is_empty(), "地形タイルがありません");
        Ok(catalog)
    }
    pub fn load_catalog(&mut self) -> Result<()> {
        self.catalog = Self::read_index(&self.connection, self.dataset)?;
        Ok(())
    }
    pub fn use_catalog(&mut self, catalog: HashMap<Key, usize>) -> Result<()> {
        ensure!(!catalog.is_empty(), "地形タイルがありません");
        for (&(z, x, y), &points) in &catalog {
            ensure!(
                z <= 30
                    && self.levels.contains_key(&z)
                    && x < (1u32 << z)
                    && y < (1u32 << z)
                    && points > 0
                    && u32::try_from(points).is_ok(),
                "地形索引の値が不正です"
            );
        }
        self.catalog = catalog;
        Ok(())
    }
    pub fn tile_size(&self, key: Key) -> Result<usize> {
        Ok(self.connection.prepare_cached("SELECT length(payload) FROM terrain_tiles WHERE dataset_key=?1 AND level_key=?2 AND x=?3 AND y=?4")?
            .query_row(params![self.dataset,self.levels.get(&key.0).context("ズームがありません")?,key.1,key.2],|r|r.get(0))?)
    }
    pub fn tile(&self, key: Key) -> Result<Tile> {
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("sqlite_statement_prepare");
        let mut statement=self.connection.prepare("SELECT encoding,payload FROM terrain_tiles WHERE dataset_key=?1 AND level_key=?2 AND x=?3 AND y=?4")?;
        #[cfg(feature = "decode-profile")]
        drop(_timing);
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("sqlite_blob_read");
        let (encoding, bytes): (String, Vec<u8>) = statement.query_row(
            params![
                self.dataset,
                self.levels
                    .get(&key.0)
                    .context("親または指定ズームがありません")?,
                key.1,
                key.2
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        #[cfg(feature = "decode-profile")]
        drop(_timing);
        ensure!(encoding == ENCODING, "未対応の地形圧縮形式です");
        Tile::decode(&bytes)
    }
    pub fn points(&mut self, key: Key) -> Result<Arc<Vec<[i32; 3]>>> {
        if let Some(points) = self.cache.get(&key) {
            return Ok(points.points.clone());
        }
        // 検査で再利用する親が途中で破棄されないよう、削除は検査前に行う。
        if self
            .cache
            .values()
            .map(|p| p.points.len() * 12)
            .sum::<usize>()
            > 256 * 1024 * 1024
        {
            self.cache.retain(|k, _| k.0 == 6);
        }
        // 未読BLOBだけを検査・復号で共有し、復号済み親は検査結果も再利用する。
        let mut tiles = HashMap::new();
        self.check_dependencies(key, &mut HashSet::new(), 0, &mut tiles)?;
        self.restore(key, &mut HashSet::new(), 0, &mut tiles)
    }
    fn check_dependencies(
        &self,
        key: Key,
        deps: &mut HashSet<Key>,
        depth: usize,
        tiles: &mut HashMap<Key, Tile>,
    ) -> Result<()> {
        ensure!(depth <= 2, "地形の差分依存が深すぎます");
        if let Some(cached) = self.cache.get(&key) {
            for &(ancestor, relative_depth) in &cached.dependencies {
                ensure!(depth + relative_depth <= 2, "地形の差分依存が深すぎます");
                deps.insert(ancestor);
                ensure!(deps.len() <= 16, "地形の依存数が多すぎます");
            }
            return Ok(());
        }
        deps.insert(key);
        ensure!(deps.len() <= 16, "地形の依存数が多すぎます");
        let parents = if let Some(tile) = tiles.get(&key) {
            tile.parents.clone()
        } else {
            let tile = self.tile(key)?;
            let parents = tile.parents.clone();
            tiles.insert(key, tile);
            parents
        };
        for parent in parents {
            ensure!(parent.0 < key.0, "親は粗いズームでなければなりません");
            self.check_dependencies(parent, deps, depth + 1, tiles)?;
        }
        Ok(())
    }
    fn restore(
        &mut self,
        key: Key,
        deps: &mut HashSet<Key>,
        depth: usize,
        tiles: &mut HashMap<Key, Tile>,
    ) -> Result<Arc<Vec<[i32; 3]>>> {
        if let Some(points) = self.cache.get(&key) {
            return Ok(points.points.clone());
        }
        ensure!(depth < 3, "地形の差分依存が深すぎます");
        deps.insert(key);
        ensure!(deps.len() <= 16, "地形の依存数が多すぎます");
        let tile = tiles
            .remove(&key)
            .context("依存検査済みの地形タイルがありません")?;
        let mut parents = Vec::new();
        let mut dependencies = HashMap::from([(key, 0usize)]);
        for parent in tile.parents {
            ensure!(parent.0 < key.0, "親タイルは粗いズームでなければなりません");
            parents.push(self.restore(parent, deps, depth + 1, tiles)?);
            let cached = self
                .cache
                .get(&parent)
                .context("復号済み親の依存検査情報がありません")?;
            for &(ancestor, distance) in &cached.dependencies {
                let entry = dependencies.entry(ancestor).or_default();
                *entry = (*entry).max(distance + 1);
            }
        }
        let parent_slices = parents.iter().map(|p| p.as_slice()).collect::<Vec<_>>();
        let points =
            natural_codec::decode_global_refs(&tile.controls, tile.origin, &parent_slices)?;
        ensure!(
            points.len() == tile.count && point_hash(&points) == tile.hash,
            "地形XYZの点数またはSHA-256が一致しません"
        );
        let points = Arc::new(points);
        self.cache.insert(
            key,
            DecodedTile {
                points: points.clone(),
                dependencies: dependencies.into_iter().collect(),
            },
        );
        Ok(points)
    }
    /// 全国生成で初期点を走査するとき、復号済み全タイルを常駐させない。
    pub fn clear_decoded_cache(&mut self) {
        self.cache.clear();
    }
    pub fn validate_all(&mut self) -> Result<usize> {
        let mut keys = self.catalog.keys().copied().collect::<Vec<_>>();
        keys.sort_unstable();
        for (i, key) in keys.iter().enumerate() {
            self.points(*key)
                .and_then(|points| validate_control_geometry(&points))
                .with_context(|| format!("地形タイル {:?}", key))?;
            if (i + 1) % 1024 == 0 {
                eprintln!("地形照合 {}/{}", i + 1, keys.len());
            }
        }
        Ok(keys.len())
    }
}

fn validate_control_geometry(points: &[[i32; 3]]) -> Result<()> {
    ensure!(points.len() >= 3, "地形には3点以上の制御点が必要です");
    let mut xy = HashSet::with_capacity(points.len());
    for &[x, y, _] in points {
        ensure!(xy.insert((x, y)), "地形制御点のXYが重複しています");
    }

    let [x0, y0, _] = points[0].map(i64::from);
    let [x1, y1, _] = points[1].map(i64::from);
    // 復号時に投影範囲を検査するため、整数の外積はi64の範囲に収まる。
    ensure!(
        points[2..].iter().any(|point| {
            let [x, y, _] = point.map(i64::from);
            (x1 - x0) * (y - y0) != (y1 - y0) * (x - x0)
        }),
        "地形制御点が一直線上にあります"
    );
    Ok(())
}
