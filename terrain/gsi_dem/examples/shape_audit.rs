use anyhow::{Context, Result};
fn main() -> Result<()> {
    let a = std::env::args().collect::<Vec<_>>();
    anyhow::ensure!(
        a.len() == 6,
        "作業コピー z 開始位置 件数 結果JSON を指定してください"
    );
    rayon::ThreadPoolBuilder::new()
        .num_threads(10)
        .build_global()?;
    terrain_gsi_dem::natural_shared_pipeline::benchmark_shape(
        std::path::Path::new(&a[1]),
        a[2].parse().context("z")?,
        a[3].parse()?,
        a[4].parse()?,
        std::path::Path::new(&a[5]),
    )
}
