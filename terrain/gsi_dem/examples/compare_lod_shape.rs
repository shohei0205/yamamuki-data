//! 保存済みSQLiteの断面・山頂標高を同じ平滑化DEMと比較する。
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Arc};
use terrain_gsi_dem::natural_regional_surface::{Fast, Work};
use yamamuki_terrain::sqlite::{Database, Key, LEVELS, WORLD};
const STEP: f64 = WORLD / 4194304.;
struct Surface {
    db: Database,
    models: HashMap<Key, (Fast, [f64; 2], Work)>,
}
impl Surface {
    fn new(path: &Path) -> Result<Self> {
        Ok(Self {
            db: Database::open(path)?,
            models: HashMap::new(),
        })
    }
    fn at(&mut self, z: u32, q: [f64; 2]) -> Result<f64> {
        let side = WORLD / 2f64.powi(z as i32);
        let key = (
            z,
            (q[0] / side).floor() as u32,
            (q[1] / side).floor() as u32,
        );
        if !self.models.contains_key(&key) {
            let origin = [key.1 as f64 * side, key.2 as f64 * side];
            let points = self
                .db
                .points(key)
                .with_context(|| format!("地形タイル {key:?}"))?;
            let m = Fast::certified(
                points
                    .iter()
                    .map(|p| {
                        [
                            p[0] as f64 / 16. - origin[0],
                            p[1] as f64 / 16. - origin[1],
                            p[2] as f64 / 8.,
                        ]
                    })
                    .collect(),
            )?
            .with_fixed_slope(true);
            self.models.insert(key, (m, origin, Work::default()));
        }
        let (m, o, w) = self.models.get_mut(&key).unwrap();
        m.evaluate([q[0] - o[0], q[1] - o[1]], w)
    }
}
struct Dem<'a> {
    path: &'a Path,
    tiles: HashMap<(i32, i32), Arc<Vec<f64>>>,
}
impl Dem<'_> {
    fn pixel(&mut self, x: i32, y: i32) -> Result<f64> {
        let key = (x.div_euclid(256), y.div_euclid(256));
        if !self.tiles.contains_key(&key) {
            self.tiles.insert(
                key,
                Arc::new(
                    terrain_gsi_dem::national_smoothing::read_tile(self.path, key.0, key.1)?.0,
                ),
            );
        }
        Ok(self.tiles[&key][(y.rem_euclid(256) * 256 + x.rem_euclid(256)) as usize])
    }
    fn at(&mut self, q: [f64; 2]) -> Result<f64> {
        let x = q[0] / STEP - 0.5;
        let y = q[1] / STEP - 0.5;
        let (ix, iy) = (x.floor() as i32, y.floor() as i32);
        let mut h = 0.;
        for (dx, dy, w) in [
            (0, 0, (1. - x.fract()) * (1. - y.fract())),
            (1, 0, x.fract() * (1. - y.fract())),
            (0, 1, (1. - x.fract()) * y.fract()),
            (1, 1, x.fract() * y.fract()),
        ] {
            if w > 1e-12 {
                let v = self.pixel(ix + dx, iy + dy)?;
                ensure!(v.is_finite(), "断面の元DEMが欠損しています");
                h += v * w;
            }
        }
        Ok(h)
    }
    fn summit(&mut self, lat: f64, lon: f64) -> Result<([f64; 2], f64)> {
        let q = [
            (lon + 180.) / 360. * WORLD,
            (1. - (lat.to_radians().tan()).asinh() / std::f64::consts::PI) * 0.5 * WORLD,
        ];
        let (ix, iy) = ((q[0] / STEP).floor() as i32, (q[1] / STEP).floor() as i32);
        let mut best = (q, f64::NEG_INFINITY);
        for y in iy - 20..=iy + 20 {
            for x in ix - 20..=ix + 20 {
                let h = self.pixel(x, y)?;
                if h > best.1 {
                    best = ([(x as f64 + 0.5) * STEP, (y as f64 + 0.5) * STEP], h);
                }
            }
        }
        Ok(best)
    }
}
fn main() -> Result<()> {
    let args = std::env::args().collect::<Vec<_>>();
    ensure!(
        args.len() == 6,
        "旧SQLite 新SQLite 平滑化DEM 地域名 結果JSON を指定してください"
    );
    let landmarks: Vec<(&str, f64, f64, f64)> = match args[4].as_str() {
        "yari" => vec![("Yarigatake", 36.3419, 137.6476, 2500.)],
        "fuji" => vec![("Fuji", 35.3606, 138.7274, 2500.)],
        "tsukuba" => vec![
            ("Tsukuba", 36.2254, 140.1065, 2500.),
            ("Hokyo", 36.1624, 140.1267, 1500.),
        ],
        _ => anyhow::bail!("地域名が不正です"),
    };
    let mut old = Surface::new(Path::new(&args[1]))?;
    let mut new = Surface::new(Path::new(&args[2]))?;
    let mut dem = Dem {
        path: Path::new(&args[3]),
        tiles: HashMap::new(),
    };
    let mut results = Vec::<Value>::new();
    let mut accepted = true;
    for (name, lat, lon, radius) in landmarks {
        let (center, height) = dem.summit(lat, lon)?;
        let mut levels = Vec::new();
        for (z, error) in LEVELS {
            let old_peak = old.at(z, center)?;
            let new_peak = new.at(z, center)?;
            let mut profiles = Vec::new();
            let mut old_sq = 0.;
            let mut new_sq = 0.;
            let mut old_max = 0f64;
            let mut new_max = 0f64;
            let mut count = 0;
            for axis in 0..2 {
                let mut samples = Vec::new();
                for n in 0..257 {
                    let radius = if name == "Yarigatake" && axis == 0 {
                        1000.
                    } else {
                        radius
                    };
                    let d = radius * (n as f64 / 128. - 1.);
                    let mut q = center;
                    q[axis] += d;
                    let source = dem.at(q)?;
                    let a = old.at(z, q)?;
                    let b = new.at(z, q)?;
                    old_sq += (a - source).powi(2);
                    new_sq += (b - source).powi(2);
                    old_max = old_max.max((a - source).abs());
                    new_max = new_max.max((b - source).abs());
                    count += 1;
                    samples.push(json!([d, source, a, b]));
                }
                profiles.push(
                    json!({"axis":if axis==0{"east-west"}else{"north-south"},"samples":samples}),
                );
            }
            let old_rms = (old_sq / count as f64).sqrt();
            let new_rms = (new_sq / count as f64).sqrt();
            let summit_ok = (new_peak - height).abs() <= 1.;
            let shape_ok = new_rms <= old_rms * 1.25 + 1.;
            let error_ok = new_max <= error + 0.1;
            accepted &= summit_ok && shape_ok && error_ok;
            levels.push(json!({"z":z,"error_limit":error,"source_peak":height,"old_peak":old_peak,"new_peak":new_peak,"old_rms":old_rms,"new_rms":new_rms,"old_max":old_max,"new_max":new_max,"summit_ok":summit_ok,"shape_ok":shape_ok,"error_ok":error_ok,"profiles":profiles}));
        }
        results.push(json!({"name":name,"center":center,"levels":levels}));
    }
    std::fs::write(&args[5],serde_json::to_vec_pretty(&json!({"accepted":accepted,"landmarks":results,"gates":{"summit_error_m":1,"rms_limit":"old RMS * 1.25 + 1m","profile_limit":"same level error plus 0.1m for bilinear DEM reference"}}))?).context("比較結果の保存")?;
    println!("{} accepted={accepted}", args[4]);
    Ok(())
}
