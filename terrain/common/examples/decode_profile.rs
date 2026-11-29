//! 実データの差分復号を処理別に測る。OSのファイルキャッシュは消去しない。
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, path::Path, time::Instant};
use yamamuki_terrain::{
    decode_profile, natural_codec,
    sqlite::{Database, Key, point_hash},
};
#[derive(Default)]
struct Measurement {
    ms: Vec<f64>,
    stages: BTreeMap<String, (u64, u128)>,
}
impl Measurement {
    fn add(&mut self, ms: f64, stats: serde_json::Value) {
        self.ms.push(ms);
        for (k, v) in stats.as_object().unwrap() {
            let entry = self.stages.entry(k.clone()).or_default();
            entry.0 += v[0].as_u64().unwrap();
            entry.1 += v[1].as_u64().unwrap() as u128;
        }
    }
    fn json(mut self) -> serde_json::Value {
        self.ms.sort_by(f64::total_cmp);
        let n = self.ms.len();
        serde_json::json!({"calls":n,"mean_ms":self.ms.iter().sum::<f64>()/n as f64,"median_ms":self.ms[n/2],"p95_ms":self.ms[((n as f64*0.95).ceil()as usize).saturating_sub(1).min(n-1)],"stages":self.stages.iter().map(|(k,(count,ns))|(k.clone(),serde_json::json!({"calls":count,"mean_ms_per_request":*ns as f64/1e6/n as f64,"total_ms":*ns as f64/1e6}))).collect::<BTreeMap<_,_>>()})
    }
}
fn main() -> Result<()> {
    let args = std::env::args().collect::<Vec<_>>();
    ensure!(
        args.len() == 5,
        "decode_profile <SQLite> <samples_per_level> <repeats> <output.json>"
    );
    let sample_count = args[2].parse::<usize>()?;
    let repeats = args[3].parse::<usize>()?;
    ensure!(sample_count > 0 && repeats > 0, "件数は正数");
    let mut db = Database::open(Path::new(&args[1]))?;
    let mut report = Vec::new();
    for z in 6..=13 {
        let mut keys = db
            .catalog
            .iter()
            .filter(|(k, _)| k.0 == z)
            .map(|(k, n)| (*n, *k))
            .collect::<Vec<_>>();
        keys.sort_unstable();
        if keys.is_empty() {
            continue;
        }
        let count = sample_count.min(keys.len());
        let selected = (0..count)
            .map(|i| {
                keys[if count == 1 {
                    keys.len() / 2
                } else {
                    i * (keys.len() - 1) / (count - 1)
                }]
                .1
            })
            .collect::<Vec<Key>>();
        let mut samples = Vec::new();
        let mut keys = Vec::new();
        for key in &selected {
            let tile = db.tile(*key)?;
            if ![6, 9, 12].contains(&z) && tile.parents.is_empty() {
                continue;
            }
            keys.push(*key);
            let parents = tile
                .parents
                .iter()
                .map(|k| db.points(*k))
                .collect::<Result<Vec<_>>>()?;
            let slices = parents.iter().map(|p| p.as_slice()).collect::<Vec<_>>();
            let p = natural_codec::decode_global_refs(&tile.controls, tile.origin, &slices)?;
            ensure!(point_hash(&p) == tile.hash, "XYZハッシュ不一致");
            samples.push((tile, parents));
        }
        let mut modes = serde_json::Map::new();
        for mode in [
            "codec_only",
            "parents_uncached",
            "parents_cached",
            "child_cached",
        ] {
            let mut m = Measurement::default();
            for _ in 0..repeats {
                for (key, (tile, parents)) in keys.iter().zip(&samples) {
                    if mode != "codec_only" {
                        db.clear_decoded_cache();
                        if mode == "parents_cached" {
                            for parent in &tile.parents {
                                std::hint::black_box(db.points(*parent)?);
                            }
                        }
                        if mode == "child_cached" {
                            std::hint::black_box(db.points(*key)?);
                        }
                    }
                    let slices = parents.iter().map(|p| p.as_slice()).collect::<Vec<_>>();
                    decode_profile::reset();
                    let t = Instant::now();
                    if mode == "codec_only" {
                        std::hint::black_box(natural_codec::decode_global_refs(
                            &tile.controls,
                            tile.origin,
                            &slices,
                        )?);
                    } else {
                        std::hint::black_box(db.points(*key)?);
                    }
                    let ms = t.elapsed().as_secs_f64() * 1000.;
                    m.add(ms, decode_profile::take());
                }
            }
            modes.insert(mode.into(), m.json());
        }
        // 計測無効時の生の復号時間も取り、区間タイマーの影響を示す。
        let mut plain = Vec::new();
        for _ in 0..repeats {
            for (tile, parents) in &samples {
                let slices = parents.iter().map(|p| p.as_slice()).collect::<Vec<_>>();
                let t = Instant::now();
                std::hint::black_box(natural_codec::decode_global_refs(
                    &tile.controls,
                    tile.origin,
                    &slices,
                )?);
                plain.push(t.elapsed().as_secs_f64() * 1000.);
            }
        }
        let n = keys.len();
        let row = serde_json::json!({"z":z,"samples":n,"keys":keys,"mean_points":samples.iter().map(|(t,_)|t.count).sum::<usize>()as f64/n as f64,"mean_parent_tiles":samples.iter().map(|(t,_)|t.parents.len()).sum::<usize>()as f64/n as f64,"mean_compressed_bytes":samples.iter().map(|(t,_)|t.controls.len()).sum::<usize>()as f64/n as f64,"encodings":samples.iter().fold(BTreeMap::<String,usize>::new(),|mut map,(t,_)|{*map.entry(String::from_utf8_lossy(&t.controls[..4]).into_owned()).or_default()+=1;map}),"codec_without_timers_mean_ms":plain.iter().sum::<f64>()/plain.len()as f64,"modes":modes});
        println!(
            "z{z} samples={n} codec_ms={:.4} uncached_ms={:.4} parents_cached_ms={:.4}",
            row["modes"]["codec_only"]["mean_ms"].as_f64().unwrap(),
            row["modes"]["parents_uncached"]["mean_ms"]
                .as_f64()
                .unwrap(),
            row["modes"]["parents_cached"]["mean_ms"].as_f64().unwrap()
        );
        report.push(row);
    }
    let output = serde_json::json!({"source":args[1],"repeats":repeats,"selection":"each level, evenly spaced quantiles of control count, including minimum and maximum","os_file_cache":"not cleared; uncached means decoded control-point cache only","units":"milliseconds per child request; cold includes parent dependency decoding; stage timers are non-overlapping","levels":report});
    std::fs::write(&args[4], serde_json::to_vec_pretty(&output)?)?;
    Ok(())
}
