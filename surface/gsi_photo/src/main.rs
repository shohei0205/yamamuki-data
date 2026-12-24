use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use reqwest::blocking::Client;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use tempfile::NamedTempFile;
use time::{OffsetDateTime, macros::format_description};
use yamamuki_data_sqlite as db;

type Tile = [u32; 3];

/// ESA WorldCover と同じ範囲の地理院タイル（写真）を取得する。
#[derive(Parser)]
struct Args {
    /// ESA WorldCover の配布 SQLite
    reference: PathBuf,
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(9..=12))]
    max_zoom: u32,
    #[arg(long, default_value = "build/gsi-photo/cache")]
    cache: PathBuf,
    /// 新しい SQLite の出力先。省略時は通信せず対象枚数だけを表示する。
    #[arg(long)]
    output: Option<PathBuf>,
}

fn coordinates(reference: &Path, maximum: u32) -> Result<Vec<Tile>> {
    let db = db::open(reference)?;
    let mut query = db.prepare(
        "SELECT DISTINCT z,x,y FROM surface_tiles JOIN datasets USING(dataset_key)
         WHERE id='esa-worldcover-japan' AND kind='surface' AND z BETWEEN 5 AND ?1
         ORDER BY z,x,y",
    )?;
    let rows = query
        .query_map([maximum], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]))?
        .collect::<Result<Vec<Tile>, _>>()?;
    let counts = counts(&rows);
    ensure!(
        counts.keys().copied().eq(5..=maximum),
        "指定したズームをすべて含む ESA WorldCover の SQLite が必要です"
    );
    ensure!(
        rows.iter().all(|&[z, x, y]| x < 1 << z && y < 1 << z),
        "写真の対象座標が範囲外です"
    );
    println!("対象枚数 {counts:?} 合計 {}", rows.len());
    Ok(rows)
}

fn counts(rows: &[Tile]) -> BTreeMap<u32, usize> {
    let mut result = BTreeMap::new();
    for &[z, _, _] in rows {
        *result.entry(z).or_default() += 1;
    }
    result
}

fn request(client: &Client, name: &str) -> Result<(u16, Vec<u8>)> {
    let url = format!("https://cyberjapandata.gsi.go.jp/xyz/seamlessphoto/{name}");
    let response = client.get(url).send()?;
    let status = response.status().as_u16();
    let mut data = Vec::new();
    if status == 200 {
        response.take(2_000_001).read_to_end(&mut data)?;
        ensure!(data.len() <= 2_000_000, "写真のサイズが上限を超えました");
    }
    Ok((status, data))
}

fn fetch_photo(
    name: &str,
    fetch: &mut impl FnMut(&str, Duration) -> Result<(u16, Vec<u8>)>,
) -> Result<Option<Vec<u8>>> {
    let mut delays = [250, 5000, 15000].into_iter().peekable();
    while let Some(delay) = delays.next() {
        let failure = match fetch(name, Duration::from_millis(delay)) {
            Ok((404, _)) => return Ok(None),
            Ok((200, bytes)) => match db::decode_tile(3, &bytes, 256) {
                Ok(_) => return Ok(Some(bytes)),
                Err(e) => e,
            },
            Ok((status @ 500..=599, _)) => anyhow::anyhow!("HTTP {status}"),
            Ok((status, _)) => bail!("{name} の取得を停止しました: HTTP {status}"),
            Err(e) => e,
        };
        if delays.peek().is_none() {
            return Err(failure).with_context(|| format!("{name} を取得できません"));
        }
    }
    unreachable!()
}

fn download(
    rows: &[Tile],
    cache: &Path,
    mut fetch: impl FnMut(&str, Duration) -> Result<(u16, Vec<u8>)>,
) -> Result<Vec<Tile>> {
    let mut available = Vec::new();
    for (index, &[z, x, y]) in rows.iter().enumerate() {
        let name = format!("{z}/{x}/{y}.jpg");
        let path = cache.join(&name);
        let cached = match fs::read(&path) {
            Ok(bytes) => db::decode_tile(3, &bytes, 256).is_ok(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        if cached {
            available.push([z, x, y]);
        } else if let Some(bytes) = fetch_photo(&name, &mut fetch)? {
            let dir = path.parent().context("キャッシュの保存先が不明です")?;
            fs::create_dir_all(dir)?;
            let mut tmp = NamedTempFile::new_in(dir)?;
            tmp.write_all(&bytes)?;
            tmp.persist(&path)?;
            available.push([z, x, y]);
        }
        if (index + 1) % 100 == 0 {
            println!("{}/{}", index + 1, rows.len());
        }
    }
    let found = counts(&available);
    ensure!(
        !found.is_empty() && found.keys().eq(counts(rows).keys()),
        "写真が 1 枚もないズームがあります"
    );
    println!(
        "収録枚数 {found:?} 提供なし {}",
        rows.len() - available.len()
    );
    Ok(available)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let rows = coordinates(&args.reference, args.max_zoom)?;
    let Some(output) = args.output else {
        return Ok(());
    };
    ensure!(
        !output.exists(),
        "出力先がすでに存在します: {}",
        output.display()
    );
    if let Some(dir) = output.parent() {
        fs::create_dir_all(dir)?;
    }
    let client = Client::builder()
        .user_agent("yamamuki-data (+https://github.com/shohei0205/yamamuki-data)")
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let available = download(&rows, &args.cache, |name, delay| {
        thread::sleep(delay);
        request(&client, name)
    })?;
    let version = OffsetDateTime::now_utc().format(format_description!(
        "[year][month][day]T[hour][minute][second]Z"
    ))?;
    surface_tool::photo::pack_rows(&output, &version, &args.cache, &available)
}

#[cfg(test)]
mod tests;
