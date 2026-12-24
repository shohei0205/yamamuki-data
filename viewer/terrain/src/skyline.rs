//! 写真の照合用に、読み込み済みの地形から全方位の最高仰角を求める。
use crate::{
    TerrainView, globe,
    shared_data::{Packet, WORLD},
};
use std::{f64::consts::TAU, sync::Arc};

pub struct TerrainSkyline {
    packets: Vec<Arc<Packet>>,
    origin: [f64; 2],
    height: f64,
    slope: f64,
}

impl TerrainView {
    pub fn photo_terrain(&self, world: [f64; 2], height: f64) -> TerrainSkyline {
        TerrainSkyline {
            packets: self.app.packets.values().cloned().collect(),
            origin: world.map(|x| x * WORLD),
            height,
            slope: self.app.settings[0] as f64,
        }
    }
}

// 表示中のカメラを動かさず、撮影地点ごとに全方位の地形を選ぶ。
pub struct PhotoTerrain {
    db: crate::Database,
    camera: crate::selection::Camera,
    slope: f64,
}

impl TerrainView {
    pub fn photo_reader(
        &self,
    ) -> impl FnOnce(&AtomicBool) -> anyhow::Result<PhotoTerrain> + Send + use<> {
        let path = self.app.path.clone();
        let camera = self.app.camera.clone();
        let slope = self.app.settings[0] as f64;
        move |stop| PhotoTerrain::open(std::path::Path::new(&path), camera, slope, stop)
    }
}

use std::sync::atomic::{AtomicBool, Ordering};

impl PhotoTerrain {
    pub fn from_path(path: &std::path::Path, stop: &AtomicBool) -> anyhow::Result<Self> {
        Self::open(path, crate::selection::Camera::default(), 0., stop)
    }

    fn open(
        path: &std::path::Path,
        mut camera: crate::selection::Camera,
        slope: f64,
        stop: &AtomicBool,
    ) -> anyhow::Result<Self> {
        let mut db = crate::Database::open(path)?;
        db.prepare(&|_, _| !stop.load(Ordering::Relaxed))?;
        camera.level_errors_m = db.level_errors;
        camera.coarse_level_errors_m = db.coarse_level_errors;
        camera.auto = true;
        camera.roll = 0.;
        Ok(Self { db, camera, slope })
    }

    pub fn load(
        &mut self,
        world: [f64; 2],
        altitude: Option<f64>,
        eye_offset: f64,
        stop: &AtomicBool,
    ) -> anyhow::Result<(TerrainSkyline, f64)> {
        let origin = world.map(|x| x * WORLD);
        self.camera.set_observer(
            origin,
            altitude.unwrap_or(0.),
            0.,
            0.,
            std::f64::consts::FRAC_PI_4,
            [1200., 900.],
        );
        let mut data = TerrainSkyline {
            packets: Vec::new(),
            origin,
            height: 0.,
            slope: self.slope,
        };
        let keys = if self.db.generation.starts_with("smoothed-dem-") {
            // 格子の全画素を描画用の面数に換算すると、足元まで粗い縮小版になる。
            // 写真では近景を原寸で読み、遠景は距離に応じて段階的に縮小する。
            let mut keys: Vec<_> = self
                .db
                .catalog
                .keys()
                .copied()
                .filter(|&key| dem_tile_for_photo(key, origin))
                .collect();
            keys.sort_unstable();
            keys
        } else {
            self.db.select(&self.camera, &[])
        };
        for key in keys {
            anyhow::ensure!(!stop.load(Ordering::Relaxed), "照合を中止しました");
            data.packets.push(self.db.packet(key)?);
        }
        let ground = data
            .ground(world)
            .ok_or_else(|| anyhow::anyhow!("撮影地点の地形がありません"))?;
        let height = altitude
            .filter(|h| h.is_finite() && *h > ground)
            .unwrap_or(ground + eye_offset);
        data.height = height;
        Ok((data, height))
    }
}

fn dem_tile_for_photo((z, x, y): crate::shared_data::Key, origin: [f64; 2]) -> bool {
    let scale = globe::latitude(origin[1]).cos();
    let distance = |level: u32, x: i32, y: i32| {
        let [left, top, right, bottom] = crate::shared_data::bounds((level, x, y));
        (origin[0] - origin[0].clamp(left, right)).hypot(origin[1] - origin[1].clamp(top, bottom))
            * scale
    };
    let radius = |level: u32| match level {
        13 => 8_000.,
        12 => 48_000.,
        11 => 96_000.,
        10 => 192_000.,
        _ => 350_000.,
    };
    // 親を分割したら、境界にかかる子もすべて使い、空白や重複を防ぐ。
    (z == 6 || distance(z - 1, x / 2, y / 2) <= radius(z))
        && (z == 13 || distance(z, x, y) > radius(z + 1))
}

const BINS: usize = 7200;
const BANDS: usize = 160;

// 方角ごとに距離順に地形をたどる。手前より高く見え、奥で斜面が
// いったん下がる地点を残す。最高仰角の線は別に保持する。
fn visible_ridges(bands: &[f32; BANDS], sky: f64) -> Vec<f64> {
    let mut result = Vec::new();
    let mut high = f32::NEG_INFINITY;
    let mut descending = false;
    let mut count = 0;
    for &h in bands {
        if !h.is_finite() {
            continue;
        }
        if h > high {
            high = h;
            descending = false;
        } else if !descending && count >= 2 && high - h > 0.0025 && high + 0.003 < sky as f32 {
            result.push(high as f64);
            descending = true;
        }
        count += 1;
    }
    result
}

// 距離帯ごとの仰角から、同じ地点で視点だけを上下したときの見え方を近似する。
pub struct HeightSweep {
    bands: Vec<[f32; BANDS]>,
    above_ground: f64,
}

fn near_limit(above_ground: f64) -> f64 {
    // 標高データより低い仮想視点では足元の地面を山と誤認しないようにする。
    // 地表との高低差による見かけの勾配が 10% を超える近景を除く。
    (-above_ground * 10.).max(40.)
}

impl HeightSweep {
    pub fn at(&self, delta: i32) -> (Vec<f64>, Vec<Vec<f64>>) {
        let dz = delta as f64;
        let near = near_limit(self.above_ground + dz);
        let distances: [f64; BANDS] =
            std::array::from_fn(|k| 40. * ((k as f64 + 0.5) / 12.).exp2());
        let mut sky = Vec::with_capacity(BINS);
        let mut shifted = self.bands.clone();
        for column in &mut shifted {
            let mut high = f64::NAN;
            for (angle, &d) in column.iter_mut().zip(&distances) {
                if !angle.is_finite() {
                    continue;
                }
                if d < near {
                    *angle = f32::NEG_INFINITY;
                    continue;
                }
                let value = ((*angle as f64).tan() - dz / d).atan();
                high = high.max(value);
                *angle = value as f32;
            }
            sky.push(high);
        }
        let ridges = TerrainSkyline::ridges(&shifted, &sky);
        (sky, ridges)
    }
}

impl TerrainSkyline {
    pub fn ground(&self, world: [f64; 2]) -> Option<f64> {
        let meters = world.map(|x| x * WORLD);
        let tile = self
            .packets
            .iter()
            .filter(|tile| (0..2).all(|i| (0.0..tile.side).contains(&(meters[i] - tile.origin[i]))))
            .max_by_key(|tile| tile.key.0)?;
        tile.elevation_at(meters, self.slope)
            .ok()
            .filter(|h| h.is_finite())
    }

    /// 真北から時計回りに仰角と水平距離を返す。地形がない方角は NaN のままにする。
    pub fn profile(&self) -> (Vec<f64>, Vec<f64>) {
        self.trace(self.origin, self.height, &mut [])
    }

    pub fn layers(&self) -> (Vec<f64>, Vec<f64>, Vec<Vec<f64>>) {
        self.layers_from(self.origin, self.height)
    }

    pub fn alignment_layers(&self) -> ((Vec<f64>, Vec<f64>, Vec<Vec<f64>>), Option<HeightSweep>) {
        let mut bands = vec![[f32::NEG_INFINITY; BANDS]; BINS];
        let (sky, distance) = self.trace(self.origin, self.height, &mut bands);
        let ridges = Self::ridges(&bands, &sky);
        let sweep = self
            .ground(self.origin.map(|x| x / WORLD))
            .map(|ground| HeightSweep {
                bands,
                above_ground: self.height - ground,
            });
        ((sky, distance, ridges), sweep)
    }

    pub fn layers_at(&self, world: [f64; 2], height: f64) -> (Vec<f64>, Vec<f64>, Vec<Vec<f64>>) {
        self.layers_from(world.map(|x| x * WORLD), height)
    }

    fn layers_from(&self, origin: [f64; 2], height: f64) -> (Vec<f64>, Vec<f64>, Vec<Vec<f64>>) {
        let mut bands = vec![[f32::NEG_INFINITY; BANDS]; BINS];
        let (sky, distance) = self.trace(origin, height, &mut bands);
        let ridges = Self::ridges(&bands, &sky);
        (sky, distance, ridges)
    }

    fn ridges(bands: &[[f32; BANDS]], sky: &[f64]) -> Vec<Vec<f64>> {
        let mut ridges: Vec<_> = bands
            .iter()
            .zip(sky)
            .map(|(b, &h)| visible_ridges(b, h))
            .collect();
        let raw = ridges.clone();
        for (i, column) in ridges.iter_mut().enumerate() {
            column.retain(|&h| {
                [-3isize, -2, -1, 1, 2, 3]
                    .into_iter()
                    .filter(|&dx| {
                        let j = (i as isize + dx).rem_euclid(BINS as isize) as usize;
                        raw[j].iter().any(|v| (v - h).abs() < 0.004)
                    })
                    .count()
                    >= 4
            });
        }
        ridges
    }

    fn trace(
        &self,
        origin: [f64; 2],
        height: f64,
        bands: &mut [[f32; BANDS]],
    ) -> (Vec<f64>, Vec<f64>) {
        let mut line = vec![f64::NAN; BINS];
        let mut distances = vec![f64::NAN; BINS];
        let scale = globe::latitude(origin[1]).cos();
        let minimum = near_limit(height - self.ground(origin.map(|x| x / WORLD)).unwrap_or(height));
        for tile in &self.packets {
            let nearest = (0..2)
                .map(|i| {
                    let offset = origin[i] - tile.origin[i];
                    offset - offset.clamp(0., tile.side)
                })
                .fold(0., f64::hypot)
                * scale;
            if nearest > 350_000. {
                continue;
            }
            // 粗いタイルの補間誤差が視点のすぐ近くで稜線にならないようにする。
            let near = (tile.side * scale / 32.).max(minimum);
            let project = |x: f64, y: f64, z: f64| {
                let local = globe::local(origin, [tile.origin[0] + x, tile.origin[1] + y], z);
                let d = local.x.hypot(local.z);
                if !(near..=350_000.).contains(&d) || !z.is_finite() {
                    return None;
                }
                Some((
                    local.x.atan2(-local.z) * BINS as f64 / TAU,
                    (local.y - height).atan2(d),
                    d,
                ))
            };
            if let Some(grid) = &tile.dem_grid {
                let n = grid.cells as usize;
                let step = tile.side / n as f64;
                let mut previous = vec![None; n];
                for y in 0..n {
                    let mut left = None;
                    for (x, above) in previous.iter_mut().enumerate() {
                        let z = grid.values[(y + 1) * grid.width() + x + 1];
                        let p = project((x as f64 + 0.5) * step, (y as f64 + 0.5) * step, z as f64);
                        edge(&mut line, &mut distances, bands, left, p);
                        edge(&mut line, &mut distances, bands, *above, p);
                        left = p;
                        *above = p;
                    }
                }
            } else {
                let vertices: Vec<_> = tile
                    .vertices
                    .iter()
                    .map(|v| project(v[0] as f64, v[1] as f64, v[2] as f64))
                    .collect();
                for tri in tile.triangles.chunks_exact(3) {
                    for i in 0..3 {
                        let a = tri[i] as usize;
                        let b = tri[(i + 1) % 3] as usize;
                        edge(&mut line, &mut distances, bands, vertices[a], vertices[b]);
                    }
                }
            }
        }
        (line, distances)
    }
}

fn edge(
    line: &mut [f64],
    distances: &mut [f64],
    bands: &mut [[f32; BANDS]],
    a: Option<(f64, f64, f64)>,
    b: Option<(f64, f64, f64)>,
) {
    let (Some((x, y, da)), Some((u, v, db))) = (a, b) else {
        return;
    };
    let n = line.len() as f64;
    let dx = (u - x + n / 2.).rem_euclid(n) - n / 2.;
    // 視点をまたぐ長い辺は補間しない。
    if dx.abs() > n / 36. {
        return;
    }
    let steps = (dx.abs().ceil() as usize).max(1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let bin = ((x + t * dx).round() as i32).rem_euclid(line.len() as i32) as usize;
        let angle = y + t * (v - y);
        let d = 1. / ((1. - t) / da + t / db);
        if !bands.is_empty() {
            let k = (((d / 40.).log2() * 12.) as usize).min(BANDS - 1);
            bands[bin][k] = bands[bin][k].max(angle as f32);
        }
        if !line[bin].is_finite() || angle > line[bin] {
            line[bin] = angle;
            distances[bin] = d;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dem_selection_covers_each_position_once() {
        let origin = [WORLD / 2., WORLD / 2.];
        for dx in [0., 7000., 12000., 49000., 98000., 200000., 345000.] {
            let levels: Vec<_> = (6..=13)
                .filter(|&z| {
                    let side = WORLD / (1 << z) as f64;
                    dem_tile_for_photo(
                        (
                            z,
                            ((origin[0] + dx) / side) as i32,
                            (origin[1] / side) as i32,
                        ),
                        origin,
                    )
                })
                .collect();
            assert_eq!(levels.len(), 1, "{dx} m: {levels:?}");
            if dx < 8000. {
                assert_eq!(levels, [13]);
            }
        }
    }

    #[test]
    fn lower_eye_excludes_local_ground_and_raises_distant_ridge() {
        let mut bands = vec![[f32::NEG_INFINITY; BANDS]; BINS];
        for column in &mut bands {
            column[16] = -0.02;
            column[84] = 0.04;
        }
        let sweep = HeightSweep {
            bands,
            above_ground: 2.,
        };
        let (lower, _) = sweep.at(-100);
        let (higher, _) = sweep.at(100);
        assert!(lower[0] > 0.05 && lower[0] < 0.07);
        assert!(higher[0] < 0.03 && higher[0] > 0.);
    }

    #[test]
    fn ground_uses_detailed_tile_and_rejects_missing_terrain() -> anyhow::Result<()> {
        let coarse = Packet::constant_plane((12, 2048, 2048), 100.)?;
        let fine = Packet::constant_plane((13, 4096, 4096), 145.)?;
        let origin = fine.origin.map(|v| v + 1200.);
        let data = TerrainSkyline {
            origin,
            height: 150.,
            slope: 0.,
            packets: vec![Arc::new(fine), Arc::new(coarse)],
        };
        assert!((data.ground(origin.map(|v| v / WORLD)).unwrap() - 145.).abs() < 0.01);
        assert_eq!(data.ground([0., 0.]), None);
        Ok(())
    }

    #[test]
    fn skyline_follows_terrain_height_and_direction() -> anyhow::Result<()> {
        let mut tile = Packet::constant_plane((13, 4096, 4096), 0.)?;
        tile.vertices = vec![
            [1900., 500., 100., 1.],
            [2000., 500., 300., 1.],
            [2100., 500., 100., 1.],
        ];
        tile.triangles = vec![0, 1, 2];
        let origin = tile.origin.map(|x| x + 2000.);
        let line = TerrainSkyline {
            packets: vec![Arc::new(tile)],
            origin,
            height: 150.,
            slope: 0.,
        }
        .profile()
        .0;
        assert!((line[0] - 0.1_f64.atan()).abs() < 0.001);
        assert!(line[50] < line[0] && line[BINS - 50] < line[0]);
        assert!(line[BINS / 2].is_nan());
        Ok(())
    }

    #[test]
    #[ignore = "富士山の山頂周辺を含む地形 SQLite での確認"]
    fn fuji_skyline_from_the_north() -> anyhow::Result<()> {
        let path = std::env::var("YAMAMUKI_TERRAIN_BENCH_DB")?;
        let mut db = crate::shared_data::Database::open(std::path::Path::new(&path))?;
        let keys: Vec<_> = db
            .catalog
            .keys()
            .copied()
            .filter(|&(z, x, y)| {
                z == 13 && (7252..=7253).contains(&x) && (3234..=3235).contains(&y)
            })
            .collect();
        let packets = keys
            .into_iter()
            .map(|key| db.packet(key))
            .collect::<anyhow::Result<_>>()?;
        let origin = [
            WORLD * (0.5 + 138.7274 / 360.),
            WORLD * 0.5 - globe::RADIUS * 35.5_f64.to_radians().tan().asinh(),
        ];
        let line = TerrainSkyline {
            packets,
            origin,
            height: 900.,
            slope: 0.,
        }
        .profile()
        .0;
        let (bin, el) = line
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_finite())
            .max_by(|a, b| a.1.total_cmp(b.1))
            .expect("富士山の稜線がありません");
        let bearing = 360. * bin as f64 / BINS as f64;
        eprintln!("富士山の方角 {bearing:.2}°、仰角 {:.2}°", el.to_degrees());
        assert!((bearing - 180.).abs() < 3.);
        assert!((8.0..12.0).contains(&el.to_degrees()));
        Ok(())
    }

    #[test]
    fn inner_ridges_exclude_hidden_peaks() {
        let mut bands = [f32::NEG_INFINITY; BANDS];
        bands[..10].copy_from_slice(&[-0.2, -0.1, 0.02, 0., 0.01, -0.01, 0.05, 0.04, 0.09, 0.]);
        assert_eq!(
            visible_ridges(&bands, 0.09),
            vec![0.02f32 as f64, 0.05f32 as f64]
        );
    }

    #[test]
    fn skyline_wraps_and_keeps_highest_edge() {
        let mut line = vec![f64::NAN; 360];
        let mut distances = vec![f64::NAN; 360];
        edge(
            &mut line,
            &mut distances,
            &mut [],
            Some((359., 0.1, 100.)),
            Some((1., 0.3, 100.)),
        );
        edge(
            &mut line,
            &mut distances,
            &mut [],
            Some((-1., 0., 50.)),
            Some((2., 0., 50.)),
        );
        assert_eq!(distances[0], 100.);
        assert!((line[0] - 0.2).abs() < 1e-8);
        assert!(line[180].is_nan());
    }
}
