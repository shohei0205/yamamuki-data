use crate::{natural_local_gradient, natural_regional_gpu, natural_regional_surface::Fast};
use anyhow::{Context, Result, ensure};

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
};

pub const WORLD: f64 = 40075016.68557849;
pub type Key = (u32, i32, i32);
pub const ERRORS: [f64; 8] = [500., 400., 300., 250., 200., 125., 60., 25.];
pub fn bounds((z, x, y): Key) -> [f64; 4] {
    let side = WORLD / 2f64.powi(z as i32);
    [
        x as f64 * side,
        y as f64 * side,
        (x + 1) as f64 * side,
        (y + 1) as f64 * side,
    ]
}
pub struct Packet {
    pub dem_grid: Option<Arc<crate::dem_preview::Grid>>,
    pub key: Key,
    pub origin: [f64; 2],
    pub side: f64,
    pub sections: [Vec<u8>; 4],
    pub index_bounds: [f32; 4],
    pub controls: usize,
    pub compressed_bytes: usize,
    pub density: Vec<u32>,
    pub vertices: Vec<[f32; 4]>,
    pub triangles: Vec<u32>,
    pub timings_ms: [f64; 4],
}
impl Packet {
    /// 地形OFFの景色表示に使う、標高0mの一枚の平面。
    pub fn flat() -> Result<Self> {
        Self::constant_plane((0, 0, 0), 0.)
    }
    pub(crate) fn constant_plane(key: Key, height: f64) -> Result<Self> {
        let area = bounds(key);
        let side = area[2] - area[0];
        let model = Fast::certified(vec![
            [0., 0., height],
            [side, 0., height],
            [0., side, height],
            [side, side, height],
        ])?;
        let gradients = natural_local_gradient::local_gradients(&model);
        let (bytes, info) = natural_regional_gpu::packet(
            &model,
            &gradients,
            [0., 0., side, side],
            serde_json::json!({}),
        )?;
        let mut at = 4 + u32::from_le_bytes(bytes[..4].try_into()?) as usize;
        let mut sections = std::array::from_fn(|_| Vec::new());
        for (section, name) in
            sections
                .iter_mut()
                .zip(["pointBytes", "cellBytes", "nodeBytes", "referenceBytes"])
        {
            let length = info[name].as_u64().context("平面パケット長なし")? as usize;
            *section = bytes[at..at + length].to_vec();
            at += length;
        }
        Ok(Self {
            dem_grid: None,
            key,
            origin: [area[0], area[1]],
            side,
            sections,
            index_bounds: std::array::from_fn(|j| {
                info["indexBounds"][j].as_f64().unwrap() as f32 / 1000.
            }),
            controls: 4,
            compressed_bytes: 0,
            density: vec![0; 1024],
            vertices: model
                .base
                .points
                .iter()
                .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, 1.])
                .collect(),
            triangles: model
                .base
                .topology
                .triangles
                .iter()
                .map(|i| *i as u32)
                .collect(),
            timings_ms: [0.; 4],
        })
    }
    pub fn elevation_at(&self, world: [f64; 2], amount: f64) -> Result<f64> {
        if let Some(grid) = &self.dem_grid {
            return grid
                .sample(
                    (world[0] - self.origin[0]) / self.side,
                    (world[1] - self.origin[1]) / self.side,
                )
                .context("選択座標のDEMは欠損です");
        }

        let model = Fast::certified(
            self.vertices
                .iter()
                .map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
                .collect(),
        )?;
        let q = [world[0] - self.origin[0], world[1] - self.origin[1]];
        let gradients = natural_local_gradient::local_gradients(&model);
        let basis = model.basis(q, &mut crate::natural_regional_surface::Work::default())?;
        let mut h0 = 0.;
        let mut tangent = 0.;
        let mut den = 0.;
        let mut alpha = 0.;
        let mut beta = 0.;
        for (i, w) in basis {
            let p = model.base.points[i];
            let d = [p[0] - q[0], p[1] - q[1]];
            let r2 = d[0] * d[0] + d[1] * d[1];
            if r2 < 1e-16 {
                return Ok(p[2]);
            }
            let r = r2.sqrt();
            let inv = w / r;
            h0 += w * p[2];
            den += inv;
            tangent += inv * (p[2] - gradients[i][0] * d[0] - gradients[i][1] * d[1]);
            alpha += w * r;
            beta += w * r2;
        }
        ensure!(den > 0., "選択座標の標高を補間できません");
        alpha /= den;
        let h1 = (alpha * h0 + beta * tangent / den) / (alpha + beta);
        Ok(h0 + (h1 - h0) * amount.clamp(0., 1.))
    }
    pub fn bytes(&self) -> usize {
        self.dem_grid.as_ref().map_or(0, |g| g.values.len() * 4)
            + self.sections.iter().map(Vec::len).sum::<usize>()
            + self.vertices.len() * 16
            + self.triangles.len() * 4
    }
}
fn default_slope(metadata: &serde_json::Value) -> f32 {
    metadata["generation"]["errorEvaluationMultiplier"]
        .as_f64()
        .or_else(|| metadata["generation"]["fixedSlopeAdjustment"]["certifiedMultiplier"].as_f64())
        .filter(|v| (0.0..=1.0).contains(v))
        .map_or(0.25, |v| v as f32)
}
struct Shards {
    parts: Vec<crate::terrain_shards::Part>,
    owners: HashMap<Key, usize>,
    open: VecDeque<(usize, yamamuki_terrain::sqlite::Database)>,
}

pub struct Database {
    db: Option<yamamuki_terrain::sqlite::Database>,
    dem: Option<crate::dem_preview::Source>,
    shards: Option<Shards>,
    pub catalog: HashMap<Key, usize>,
    pub level_errors: [f64; 8],
    pub coarse_level_errors: [f64; 2],
    pub generation: String,
    pub credits: String,
    pub default_slope: f32,
    packets: HashMap<Key, Arc<Packet>>,
    order: VecDeque<Key>,
}
impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if crate::terrain_shards::recognizes(path) {
            return Self::open_shards(path);
        }
        if let Some(raw) = yamamuki_terrain::dem_cache::Source::try_open(path)? {
            let generation = format!("smoothed-dem-{}", raw.header.stamp);
            let dem = crate::dem_preview::Source::from_raw(raw);
            return Ok(Self {
                catalog: dem.catalog.clone(),
                dem: Some(dem),
                shards: None,
                db: None,
                level_errors: ERRORS,
                coarse_level_errors: [1250., 625.],
                generation,
                credits: "地理院タイル（標高タイル）を加工して作成".into(),
                default_slope: 0.,
                packets: HashMap::new(),
                order: VecDeque::new(),
            });
        }

        let started = std::time::Instant::now();
        let mut db = yamamuki_terrain::sqlite::Database::open_metadata(path)?;
        crate::catalog_cache::load(&mut db, path)?;
        let catalog = db
            .catalog
            .iter()
            .map(|(&(z, x, y), &n)| ((z, x as i32, y as i32), n))
            .collect();
        let mut level_errors = ERRORS;
        let mut coarse_level_errors = [1250., 625.];
        for (&z, &error) in &db.level_errors {
            if (6..=13).contains(&z) {
                level_errors[(z - 6) as usize] = error;
            } else if (4..=5).contains(&z) {
                coarse_level_errors[(z - 4) as usize] = error;
            }
        }
        let raw: String = db.connection.query_row(
            "SELECT metadata_json FROM datasets WHERE dataset_key=?1",
            [db.dataset],
            |r| r.get(0),
        )?;
        let default_slope = default_slope(&serde_json::from_str(&raw)?);
        let generation = db.generation.clone();
        let credits = db.credits.clone();
        eprintln!(
            "地形SQLite索引: {}タイル / {:.2}ms",
            db.catalog.len(),
            started.elapsed().as_secs_f64() * 1000.
        );
        Ok(Self {
            db: Some(db),
            dem: None,
            shards: None,
            catalog,
            level_errors,
            coarse_level_errors,
            default_slope,
            generation,
            credits,
            packets: HashMap::new(),
            order: VecDeque::new(),
        })
    }
    fn open_shards(path: &Path) -> Result<Self> {
        use crate::terrain_shards::{Index, owns};

        let (index, parts) = Index::open(path)?;
        let mut catalog = HashMap::new();
        let mut owners: HashMap<Key, usize> = HashMap::new();
        let mut level_errors = ERRORS;
        let mut coarse_level_errors = [1250., 625.];
        let mut settings = None;
        for (part_id, part) in parts.iter().enumerate() {
            let db = yamamuki_terrain::sqlite::Database::open(&part.path)?;
            let dataset = index.dataset(&db.connection)?;
            settings.get_or_insert_with(|| (db.credits.clone(), default_slope(&dataset.metadata)));
            for (&z, &error) in &db.level_errors {
                if (6..=13).contains(&z) {
                    level_errors[(z - 6) as usize] = error;
                } else if (4..=5).contains(&z) {
                    coarse_level_errors[(z - 4) as usize] = error;
                }
            }
            for (xyz, count) in db.catalog {
                let key = (xyz.0, xyz.1 as i32, xyz.2 as i32);
                // 粗い区画に重複する親は、本来の区画が取得済みならそちらを使う。
                if !owners.contains_key(&key) || owns(xyz, part.region) {
                    owners.insert(key, part_id);
                    catalog.insert(key, count);
                }
            }
        }
        let (credits, default_slope) = settings.context("保存済みの地形区画がありません")?;
        Ok(Self {
            db: None,
            dem: None,
            shards: Some(Shards { parts, owners, open: VecDeque::new() }),
            catalog,
            level_errors,
            coarse_level_errors,
            generation: index.version,
            credits,
            default_slope,
            packets: HashMap::new(),
            order: VecDeque::new(),
        })
    }

    pub(crate) fn select(&self, camera: &crate::selection::Camera, previous: &[Key]) -> Vec<Key> {
        crate::selection::select_with_coverage(&self.catalog, camera, previous, |(z, x, y), next| {
            let Some(shards) = &self.shards else {
                return true;
            };
            if z >= 9 || next < 9 {
                return true;
            }

            // 詳細区画が未取得の部分を残したまま、表示中の親を外さない。
            let scale = 1 << (9 - z);
            (y * scale..(y + 1) * scale).all(|sy| {
                (x * scale..(x + 1) * scale).all(|sx| {
                    !camera.projected((9, sx, sy)).0
                        || shards.parts.iter().any(|part| part.region == (9, sx as u32, sy as u32))
                })
            })
        })
    }

    fn sqlite_for(&mut self, key: Key) -> Result<&mut yamamuki_terrain::sqlite::Database> {
        if let Some(shards) = &mut self.shards {
            let id = *shards.owners.get(&key).context("地形タイルの区画がありません")?;
            if let Some(position) = shards.open.iter().position(|(open_id, _)| *open_id == id) {
                let reader = shards.open.remove(position).unwrap();
                shards.open.push_front(reader);
            } else {
                let reader = yamamuki_terrain::sqlite::Database::open_metadata(&shards.parts[id].path)?;
                if shards.open.len() >= 8 {
                    shards.open.pop_back();
                }
                shards.open.push_front((id, reader));
            }
            return Ok(&mut shards.open.front_mut().unwrap().1);
        }
        self.db.as_mut().context("地形 SQLite がありません")
    }

    pub fn prepare(&mut self, progress: &impl Fn(usize, usize) -> bool) -> Result<()> {
        if let Some(dem) = &mut self.dem {
            dem.prepare(progress)?;
        }
        Ok(())
    }
    pub fn packet(&mut self, key: Key) -> Result<Arc<Packet>> {
        if let Some(packet) = self.packets.get(&key) {
            return Ok(packet.clone());
        }
        if let Some(dem) = &mut self.dem {
            let packet = dem.packet(key)?;
            self.order.push_back(key);
            self.packets.insert(key, packet.clone());
            self.trim();
            return Ok(packet);
        }
        let started = std::time::Instant::now();
        let db = self.sqlite_for(key)?;
        let xyz = (key.0, key.1 as u32, key.2 as u32);
        let integers = db.points(xyz)?;
        let decoded = started.elapsed();
        let compressed_bytes = db.tile_size(xyz)?;
        let packet = prepare_packet(key, integers, compressed_bytes, started, decoded)?;
        self.order.push_back(key);
        self.packets.insert(key, packet.clone());
        self.trim();
        Ok(packet)
    }
    /// 復号と親キャッシュは同じ接続で共有し、CPU補助情報だけを並列に作る。
    pub fn packet_batch(
        &mut self,
        keys: &[Key],
        emit: &(impl Fn(Arc<Packet>) + Sync),
    ) -> Result<()> {
        if self.dem.is_some() {
            for &key in keys {
                emit(self.packet(key)?);
            }
            return Ok(());
        }
        let mut jobs = Vec::new();
        for &key in keys {
            if let Some(packet) = self.packets.get(&key) {
                emit(packet.clone());
                continue;
            }
            let started = std::time::Instant::now();
            let db = self.sqlite_for(key)?;
            let xyz = (key.0, key.1 as u32, key.2 as u32);
            let points = db.points(xyz)?;
            let decoded = started.elapsed();
            let bytes = db.tile_size(xyz)?;
            jobs.push((key, points, bytes, started, decoded));
        }
        let ready = std::thread::scope(|scope| {
            let handles = jobs
                .into_iter()
                .map(|(key, points, bytes, started, decoded)| {
                    scope.spawn(move || {
                        let packet = prepare_packet(key, points, bytes, started, decoded)?;
                        emit(packet.clone());
                        Ok::<_, anyhow::Error>((key, packet))
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .map_err(|_| anyhow::anyhow!("タイル準備スレッドが停止しました"))?
                })
                .collect::<Result<Vec<_>>>()
        })?;
        for (key, packet) in ready {
            self.order.push_back(key);
            self.packets.insert(key, packet);
        }
        self.trim();
        Ok(())
    }
    fn trim(&mut self) {
        let mut bytes = self.packets.values().map(|p| p.bytes()).sum::<usize>();
        let attempts = self.order.len();
        for _ in 0..attempts {
            if bytes <= 256 * 1024 * 1024 {
                break;
            }
            let Some(key) = self.order.pop_front() else {
                break;
            };
            if key.0 == 6 {
                self.order.push_back(key);
                continue;
            }
            if let Some(packet) = self.packets.remove(&key) {
                bytes -= packet.bytes();
            }
        }
    }
    pub fn check(path: &Path) -> Result<()> {
        let mut db = Self::open(path)?;
        db.prepare(&|done, total| {
            eprintln!("DEMの広域表示を準備中 {done}/{total}");
            true
        })?;
        let mut report = Vec::new();
        let levels = db
            .catalog
            .keys()
            .map(|k| k.0)
            .collect::<std::collections::BTreeSet<_>>();
        for z in levels {
            let key = db
                .catalog
                .keys()
                .filter(|k| k.0 == z)
                .min()
                .copied()
                .context("レベルなし")?;
            let packet = db.packet(key)?;
            report.push(serde_json::json!({"key":key,"controls":packet.controls,"gpu_bytes":packet.bytes(),"timings_ms":packet.timings_ms}));
        }
        println!("{}", serde_json::to_string_pretty(&report)?);
        Ok(())
    }
}

fn prepare_packet(
    key: Key,
    integers: Arc<Vec<[i32; 3]>>,
    compressed_bytes: usize,
    _started: std::time::Instant,
    decoded: std::time::Duration,
) -> Result<Arc<Packet>> {
    let started = std::time::Instant::now() - decoded;
    let b = bounds(key);
    let side = b[2] - b[0];
    let points = integers
        .iter()
        .map(|p| {
            [
                p[0] as f64 / 16. - b[0],
                p[1] as f64 / 16. - b[1],
                p[2] as f64 / 8.,
            ]
        })
        .collect();
    let model = Fast::certified(points)?;
    let modeled = started.elapsed();
    let gradients = natural_local_gradient::local_gradients(&model);
    let graded = started.elapsed();
    let (bytes, info) = natural_regional_gpu::packet(
        &model,
        &gradients,
        [0., 0., side, side],
        serde_json::json!({}),
    )?;
    let packed = started.elapsed();
    ensure!(
        info["maxCandidates"].as_u64().unwrap_or(257) <= 256,
        "GPU候補点が上限超過"
    );
    ensure!(
        info["maxCellVertices"].as_u64().unwrap_or(129) <= 128,
        "VoronoiセルがGPU上限超過"
    );
    let header = u32::from_le_bytes(bytes[..4].try_into()?) as usize;
    let mut at = 4 + header;
    let mut sections = std::array::from_fn(|_| Vec::new());
    for (section, name) in
        sections
            .iter_mut()
            .zip(["pointBytes", "cellBytes", "nodeBytes", "referenceBytes"])
    {
        let length = info[name].as_u64().context("GPUパケット長なし")? as usize;
        *section = bytes
            .get(at..at + length)
            .context("GPUパケット長が不正")?
            .to_vec();
        at += length;
    }

    let mut density = vec![0u32; 1024];
    for p in &model.base.points {
        if p[0] >= 0. && p[1] >= 0. && p[0] <= side && p[1] <= side {
            let x = (p[0] / side * 32.).floor().clamp(0., 31.) as usize;
            let y = (p[1] / side * 32.).floor().clamp(0., 31.) as usize;
            density[y * 32 + x] += 1;
        }
    }
    let packet = Arc::new(Packet {
        dem_grid: None,
        timings_ms: [
            decoded,
            modeled - decoded,
            graded - modeled,
            packed - graded,
        ]
        .map(|t| t.as_secs_f64() * 1000.),
        density,
        vertices: model
            .base
            .points
            .iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, 1.])
            .collect(),
        triangles: model
            .base
            .topology
            .triangles
            .iter()
            .map(|&i| i as u32)
            .collect(),
        key,
        origin: [b[0], b[1]],
        side,
        sections,
        index_bounds: std::array::from_fn(|j| {
            info["indexBounds"][j].as_f64().unwrap() as f32 / 1000.
        }),
        controls: integers.len(),
        compressed_bytes,
    });
    Ok(packet)
}

#[cfg(test)]
mod benchmarks {
    use super::*;
    #[test]
    #[ignore = "実データのレベル切替に伴う標高差を計測する"]
    fn measure_level_height_bias() -> Result<()> {
        let path = std::env::var("YAMAMUKI_TERRAIN_BENCH_DB")?;
        let mut db = Database::open(Path::new(&path))?;
        for (name, lon, lat) in [
            ("fuji", 138.7274, 35.3606),
            ("yari", 137.647, 36.342),
            ("tsukuba", 140.1069, 36.2254),
        ] {
            if std::env::var("YAMAMUKI_TERRAIN_BENCH_REGION")
                .ok()
                .is_some_and(|v| v != name)
            {
                continue;
            }
            let center = crate::selection::lonlat(lon, lat);
            let mut models = HashMap::new();
            for z in 6..13u32 {
                let mut differences = Vec::new();
                for y in -4..=4 {
                    for x in -4..=4 {
                        let q = [
                            center[0] + f64::from(x) * 2000.,
                            center[1] + f64::from(y) * 2000.,
                        ];
                        let mut h = [0.; 2];
                        let mut valid = true;
                        for (j, level) in [z, z + 1].into_iter().enumerate() {
                            let side = WORLD / 2f64.powi(level as i32);
                            let key = (level, (q[0] / side) as i32, (q[1] / side) as i32);
                            if !db.catalog.contains_key(&key) {
                                valid = false;
                                break;
                            }
                            if !models.contains_key(&key) {
                                let b = bounds(key);
                                let points = db.db.as_mut().unwrap().points((
                                    level,
                                    key.1 as u32,
                                    key.2 as u32,
                                ))?;
                                models.insert(
                                    key,
                                    Fast::certified(
                                        points
                                            .iter()
                                            .map(|p| {
                                                [
                                                    p[0] as f64 / 16. - b[0],
                                                    p[1] as f64 / 16. - b[1],
                                                    p[2] as f64 / 8.,
                                                ]
                                            })
                                            .collect(),
                                    )?,
                                );
                            }
                            let b = bounds(key);
                            h[j] = models[&key].evaluate(
                                [q[0] - b[0], q[1] - b[1]],
                                &mut crate::natural_regional_surface::Work::default(),
                            )?;
                        }
                        if valid {
                            differences.push(h[1] - h[0]);
                        }
                    }
                }
                if differences.is_empty() {
                    continue;
                }
                eprintln!(
                    "{name} z{z}->z{} count={} mean_fine_minus_coarse={:.3}m rising={} falling={} max_rise={:.3}m max_fall={:.3}m",
                    z + 1,
                    differences.len(),
                    differences.iter().sum::<f64>() / differences.len() as f64,
                    differences.iter().filter(|v| **v > 0.).count(),
                    differences.iter().filter(|v| **v < 0.).count(),
                    differences.iter().copied().fold(0., f64::max),
                    differences.iter().copied().fold(0., f64::min)
                );
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "全国SQLiteの索引とGPU初期化の時間を実測する"]
    fn benchmark_open_national_database() -> Result<()> {
        let path = std::env::var("YAMAMUKI_TERRAIN_BENCH_DB")?;
        for i in 0..2 {
            let started = std::time::Instant::now();
            let db = Database::open(Path::new(&path))?;
            eprintln!(
                "SQLite open {i}: {}タイル / {:.2}ms",
                db.catalog.len(),
                started.elapsed().as_secs_f64() * 1000.
            );
        }
        Ok(())
    }
    #[test]
    #[ignore = "実データの並列準備を手元で計測する"]
    fn benchmark_parallel_packet_preparation() -> Result<()> {
        let path = std::env::var("YAMAMUKI_TERRAIN_BENCH_DB")?;
        let mut serial = Database::open(Path::new(&path))?;
        let mut keys = serial
            .catalog
            .keys()
            .filter(|k| k.0 == 6)
            .copied()
            .collect::<Vec<_>>();
        keys.sort();
        let start = std::time::Instant::now();
        let baseline = keys
            .iter()
            .map(|&k| serial.packet(k))
            .collect::<Result<Vec<_>>>()?;
        let serial_ms = start.elapsed().as_secs_f64() * 1000.;
        let mut parallel = Database::open(Path::new(&path))?;
        let start = std::time::Instant::now();
        for batch in keys.chunks(4) {
            parallel.packet_batch(batch, &|_| {})?;
        }
        let parallel_ms = start.elapsed().as_secs_f64() * 1000.;
        for (key, expected) in keys.iter().zip(baseline) {
            let actual = parallel.packet(*key)?;
            assert_eq!(expected.sections, actual.sections);
            assert_eq!(expected.vertices, actual.vertices);
            assert_eq!(expected.triangles, actual.triangles);
        }
        eprintln!(
            "{}タイル: 直列 {:.2} ms / 並列 {:.2} ms（補助情報・頂点・三角形は同一）",
            keys.len(),
            serial_ms,
            parallel_ms
        );
        Ok(())
    }
    #[test]
    #[ignore = "実データのタイル準備を手元で計測する"]
    fn benchmark_packet_preparation() -> Result<()> {
        let path =
            std::env::var("YAMAMUKI_TERRAIN_BENCH_DB").context("DBのパスを指定してください")?;
        let now = std::time::Instant::now();
        let mut db = Database::open(Path::new(&path))?;
        eprintln!("DB初期化 {:.1} ms", now.elapsed().as_secs_f64() * 1000.);
        let xy = crate::selection::lonlat(138.7274, 35.3606);
        for z in [6, 10, 13] {
            let side = WORLD / 2f64.powi(z);
            let key = (z as u32, (xy[0] / side) as i32, (xy[1] / side) as i32);
            if !db.catalog.contains_key(&key) {
                continue;
            }
            let p = db.packet(key)?;
            eprintln!(
                "{key:?} {}点: 復号 {:.2} / 位相 {:.2} / 勾配 {:.2} / 補助情報 {:.2} ms",
                p.controls, p.timings_ms[0], p.timings_ms[1], p.timings_ms[2], p.timings_ms[3]
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod height_tests {
    use super::*;
    #[test]
    fn downloaded_detail_keeps_visible_parent_until_its_sections_are_available() {
        let parent = (8, 226, 100);
        let child = (9, 452, 200);
        let [west, north, east, south] = bounds(parent);
        let mut camera = crate::selection::Camera {
            center: [(west + east) / 2., (north + south) / 2.],
            distance: 160_000.,
            pitch: 1.56,
            maximum: 9,
            level_errors_m: [1000.; 8],
            ..Default::default()
        };
        let part = |region| crate::terrain_shards::Part {
            region,
            path: Default::default(),
        };
        let mut db = Database {
            db: None,
            dem: None,
            shards: Some(Shards {
                parts: vec![part((9, 452, 200))],
                owners: HashMap::new(),
                open: VecDeque::new(),
            }),
            catalog: HashMap::from([(parent, 10), (child, 10)]),
            level_errors: ERRORS,
            coarse_level_errors: [1250., 625.],
            generation: String::new(),
            credits: String::new(),
            default_slope: 0.25,
            packets: HashMap::new(),
            order: VecDeque::new(),
        };

        assert_eq!(crate::selection::select(&db.catalog, &camera), vec![child]);
        assert_eq!(db.select(&camera, &[]), vec![parent]);

        let [west, north, east, south] = bounds(child);
        let wide = camera.clone();
        camera.center = [(west + east) / 2., (north + south) / 2.];
        camera.distance = 4000.;
        assert_eq!(db.select(&camera, &[]), vec![child]);

        // 取得済みの区画には、海など詳細タイルが存在しない場所もある。
        db.shards.as_mut().unwrap().parts.extend([
            part((9, 453, 200)),
            part((9, 452, 201)),
            part((9, 453, 201)),
        ]);
        assert_eq!(db.select(&wide, &[]), vec![child]);
    }

    #[test]
    fn locally_certified_data_starts_at_its_evaluation_multiplier() {
        assert_eq!(default_slope(&serde_json::json!({})), 0.25);
        assert_eq!(
            default_slope(&serde_json::json!({"generation":{"errorEvaluationMultiplier":0}})),
            0.
        );
        assert_eq!(
            default_slope(
                &serde_json::json!({"generation":{"fixedSlopeAdjustment":{"certifiedMultiplier":1}}})
            ),
            1.
        );
    }
    #[test]
    fn no_terrain_plane_has_zero_height_and_gpu_data() {
        let packet = Packet::flat().unwrap();
        assert!(packet.sections.iter().all(|s| !s.is_empty()));
        assert_eq!(packet.triangles.len(), 6);
        for p in [[WORLD * 0.8, WORLD * 0.4], [WORLD * 0.1, WORLD * 0.7]] {
            assert!(packet.elevation_at(p, 0.25).unwrap().abs() < 1e-6);
        }
    }
    #[test]
    fn snapshot_and_fixed_surface_use_the_same_height_rule() -> Result<()> {
        let points = (0..9)
            .flat_map(|y| {
                (0..9).map(move |x| {
                    [
                        x as f64 * 10.,
                        y as f64 * 10.,
                        (x * x + 2 * y * y + x * y) as f64,
                    ]
                })
            })
            .collect::<Vec<_>>();
        let model = Fast::new(points.clone())?;
        let prepared = yamamuki_terrain::local_slope::Prepared::new(&model);
        let q = [35., 36.];
        let mut work = crate::natural_regional_surface::Work::default();
        let pair = prepared.pair(q, model.basis_borrowed(q, &mut work)?)?;
        let mut packet = plane(false);
        packet.origin = [0., 0.];
        packet.vertices = points
            .iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, 0.])
            .collect();
        assert!((packet.elevation_at(q, 1.)? - pair.corrected).abs() < 1e-8);
        for amount in [0., 0.5, 1.] {
            assert!((packet.elevation_at(q, amount)? - pair.value(amount)).abs() < 1e-8);
        }
        Ok(())
    }
    fn plane(flat: bool) -> Packet {
        Packet {
            dem_grid: None,
            key: (13, 0, 0),
            origin: [10000., 20000.],
            side: 1000.,
            sections: std::array::from_fn(|_| Vec::new()),
            index_bounds: [0.; 4],
            controls: 5,
            compressed_bytes: 0,
            density: Vec::new(),
            triangles: Vec::new(),
            timings_ms: [0.; 4],
            vertices: [
                [0f32, 0.],
                [1000., 0.],
                [0., 1000.],
                [1000., 1000.],
                [500., 500.],
            ]
            .map(|[x, y]| {
                [
                    x,
                    y,
                    if flat {
                        150.
                    } else {
                        100. + 0.5 * x + 0.25 * y
                    },
                    0.,
                ]
            })
            .to_vec(),
        }
    }
    #[test]
    fn coordinate_height_uses_natural_surface_and_control_values() {
        let plane = plane(false);
        assert!(
            (plane.elevation_at([10345., 20642.], 0.).unwrap() - (100. + 0.5 * 345. + 0.25 * 642.))
                .abs()
                < 0.001
        );
        for amount in [0., 0.25, 1.] {
            assert!((plane.elevation_at([10500., 20500.], amount).unwrap() - 475.).abs() < 0.001);
            assert!(
                (super::height_tests::plane(true)
                    .elevation_at([10345., 20642.], amount)
                    .unwrap()
                    - 150.)
                    .abs()
                    < 0.001
            );
        }
    }
}
