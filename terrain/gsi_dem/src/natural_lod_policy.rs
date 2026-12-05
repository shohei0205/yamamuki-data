//! レベルの表現尺度に応じて山頂・谷底を保護する。
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
#[derive(Clone, Copy, Debug)]
pub struct Policy {
    pub radius: i32,
    pub prominence: f64,
    pub peak_guard: f64,
}
pub fn policy(z: i64) -> Policy {
    let (radius, error) = match z {
        6 => (128, 312.5),
        7 => (96, 250.),
        8 => (64, 187.5),
        9 => (48, 156.25),
        10 => (32, 125.),
        11 => (24, 78.125),
        12 => (16, 37.5),
        _ => (12, 15.625),
    };
    Policy {
        radius,
        prominence: if z == 13 {
            3.
        } else {
            (error * 0.25_f64).max(3.)
        },
        peak_guard: (error * 0.025_f64).max(0.5),
    }
}
pub fn descriptor() -> Value {
    json!({
        "id":"level-extrema-and-peak-guard-v3",
        "broadShapeAnchor":{"cellPixels":256,"minimumReliefMetres":78.125,"minimumLevel":13,"coarseRetention":"quality-tests-only"},
        "levels":(6..=13).map(|z| {
            let p=policy(z);
            let nominal=yamamuki_terrain::sqlite::LEVELS.iter().find(|v|v.0 as i64==z).unwrap().1;
            json!({"z":z,"protectionRadiusPixels":p.radius,"protectionReliefMetres":p.prominence,
                "peakGuardMetres":p.peak_guard,"pruneTargetMetres":prune_target(z,nominal)})
        }).collect::<Vec<_>>()
    })
}

struct Tile {
    values: Arc<Vec<f64>>,
    blocks: Vec<[f64; 2]>,
}
pub struct Field {
    tiles: HashMap<(i32, i32), Tile>,
}
impl Field {
    pub fn new(neighbors: &HashMap<(i32, i32), Arc<Vec<f64>>>) -> Self {
        let tiles = neighbors
            .iter()
            .map(|(&key, values)| {
                let mut blocks = vec![[f64::INFINITY, f64::NEG_INFINITY]; 256];
                for y in 0..256 {
                    for x in 0..256 {
                        let v = values[y * 256 + x];
                        if v.is_finite() {
                            let b = &mut blocks[(y / 16) * 16 + x / 16];
                            b[0] = b[0].min(v);
                            b[1] = b[1].max(v);
                        }
                    }
                }
                (
                    key,
                    Tile {
                        values: values.clone(),
                        blocks,
                    },
                )
            })
            .collect();
        Self { tiles }
    }
    pub fn range(&self, x: i32, y: i32, radius: i32) -> [f64; 2] {
        let (x0, x1, y0, y1) = (x - radius, x + radius + 1, y - radius, y + radius + 1);
        let mut result = [f64::INFINITY, f64::NEG_INFINITY];
        for by in y0.div_euclid(16)..=(y1 - 1).div_euclid(16) {
            for bx in x0.div_euclid(16)..=(x1 - 1).div_euclid(16) {
                let left = bx * 16;
                let top = by * 16;
                let Some(tile) = self.tiles.get(&(left.div_euclid(256), top.div_euclid(256)))
                else {
                    continue;
                };
                if left >= x0 && left + 16 <= x1 && top >= y0 && top + 16 <= y1 {
                    let b = tile.blocks[(by.rem_euclid(16) * 16 + bx.rem_euclid(16)) as usize];
                    result[0] = result[0].min(b[0]);
                    result[1] = result[1].max(b[1]);
                } else {
                    for yy in top.max(y0)..(top + 16).min(y1) {
                        for xx in left.max(x0)..(left + 16).min(x1) {
                            let v = tile.values
                                [(yy.rem_euclid(256) * 256 + xx.rem_euclid(256)) as usize];
                            if v.is_finite() {
                                result[0] = result[0].min(v);
                                result[1] = result[1].max(v);
                            }
                        }
                    }
                }
            }
        }
        result
    }
    pub fn minimum_level(
        &self,
        x: i32,
        y: i32,
        h: f64,
        peak: bool,
        pit: bool,
    ) -> Option<(i64, f64)> {
        for z in 6..=13 {
            let p = policy(z);
            let [low, high] = self.range(x, y, p.radius);
            let relief = if peak && h >= high - 1e-9 {
                h - low
            } else if pit && h <= low + 1e-9 {
                high - h
            } else {
                continue;
            };
            if relief >= p.prominence {
                return Some((z, relief));
            }
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_ranges_match_pixel_oracle_across_tile_corners() {
        let tiles = (-1..=1)
            .flat_map(|y| {
                (-1..=1).map(move |x| {
                    (
                        (x, y),
                        Arc::new(
                            (0..65536)
                                .map(|k| {
                                    if k % 127 == 0 {
                                        f64::NAN
                                    } else {
                                        ((k * 37) % 1000) as f64
                                    }
                                })
                                .collect(),
                        ),
                    )
                })
            })
            .collect::<HashMap<_, _>>();
        let field = Field::new(&tiles);
        for (x, y, r) in [
            (0i32, 0i32, 12i32),
            (255, 255, 128),
            (31, 241, 48),
            (127, 128, 96),
        ] {
            let mut expected = [f64::INFINITY, f64::NEG_INFINITY];
            for yy in y - r..=y + r {
                for xx in x - r..=x + r {
                    if let Some(t) = tiles.get(&(xx.div_euclid(256), yy.div_euclid(256))) {
                        let v = t[(yy.rem_euclid(256) * 256 + xx.rem_euclid(256)) as usize];
                        if v.is_finite() {
                            expected[0] = expected[0].min(v);
                            expected[1] = expected[1].max(v);
                        }
                    }
                }
            }
            assert_eq!(field.range(x, y, r), expected);
        }
    }
    #[test]
    fn fine_features_are_not_forced_into_coarse_levels() {
        assert_eq!(policy(13).peak_guard, 0.5);
        assert_eq!(policy(6).peak_guard, 7.8125);
        let values = (0..65536)
            .map(|k| {
                let x = (k % 256) as f64 - 128.;
                let y = (k / 256) as f64 - 128.;
                10. * (-(x * x + y * y) / 20.).exp()
            })
            .collect();
        let field = Field::new(&HashMap::from([((0, 0), Arc::new(values))]));
        let (z, _) = field.minimum_level(128, 128, 10., true, false).unwrap();
        assert!(z >= 12);
    }
    #[test]
    fn broad_major_summits_are_retained_at_the_coarsest_level() {
        let values = (0..65536)
            .map(|k| {
                let x = (k % 256) as f64 - 128.;
                let y = (k / 256) as f64 - 128.;
                1000. * (-(x * x + y * y) / 20000.).exp()
            })
            .collect();
        let field = Field::new(&HashMap::from([((0, 0), Arc::new(values))]));
        assert_eq!(
            field.minimum_level(128, 128, 1000., true, false).unwrap().0,
            6
        );
    }
    #[test]
    fn stricter_prune_targets_are_still_feasible_from_the_finer_level() {
        for (z, error) in yamamuki_terrain::sqlite::LEVELS {
            if z == 13 {
                continue;
            }
            let finer = yamamuki_terrain::sqlite::LEVELS
                .iter()
                .find(|v| v.0 == z + 1)
                .unwrap()
                .1;
            let target = prune_target(z as i64, error);
            assert!(target >= finer && target <= error);
        }
    }
}

pub fn prune_target(z: i64, nominal: f64) -> f64 {
    match z {
        6 => 250.,
        7 => 187.5,
        8 => 156.25,
        9 => 125.,
        10 => 100.,
        11 => 62.5,
        _ => nominal,
    }
}
