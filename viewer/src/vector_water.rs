//! 地表 SQLite に収録した水域 MVT を復号し、画面座標のメッシュとして描く。
use crate::{
    lod_fade,
    map::{Tile, View, transition_regions},
};
use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Color32, Mesh, Pos2, Rect};
use flate2::read::GzDecoder;
use prost::Message;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
};
use yamamuki_data_sqlite::{
    self as db,
    rusqlite::{Connection, OptionalExtension},
};

pub const TABLE: &str = "surface_vector_tiles";
const MAX_TILE_EXTENT: u32 = 1 << 21;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const CACHE_BYTES: usize = 192 * 1024 * 1024;
const PENDING: usize = 8;

#[derive(Clone, PartialEq, Message)]
struct VectorTile {
    #[prost(message, repeated, tag = "3")]
    layers: Vec<VectorLayer>,
}

#[derive(Clone, PartialEq, Message)]
struct VectorLayer {
    #[prost(string, required, tag = "1")]
    name: String,
    #[prost(message, repeated, tag = "2")]
    features: Vec<Feature>,
    #[prost(uint32, optional, tag = "5")]
    extent: Option<u32>,
    #[prost(uint32, required, tag = "15")]
    version: u32,
}

#[derive(Clone, PartialEq, Message)]
struct Feature {
    #[prost(uint32, optional, tag = "3")]
    kind: Option<u32>,
    #[prost(uint32, repeated, packed = "true", tag = "4")]
    geometry: Vec<u32>,
}

#[derive(Default)]
struct Geometry {
    vertices: Vec<[f32; 2]>,
    indices: Vec<u32>,
    parts: Vec<Part>,
}

struct Part {
    bounds: [f32; 4],
    vertices: std::ops::Range<usize>,
    indices: std::ops::Range<usize>,
}

fn offset(value: u32) -> i64 {
    i64::from(value >> 1) ^ -i64::from(value & 1)
}

fn rings(commands: &[u32], extent: u32) -> Result<Vec<Vec<[i64; 2]>>> {
    let mut rest = commands;
    let mut rings = Vec::new();
    let mut at = [0i64; 2];
    while let Some((&move_to, remaining)) = rest.split_first() {
        ensure!(move_to == 9 && remaining.len() >= 3, "水域の始点が不正です");
        let line_to = remaining[2];
        let count = (line_to >> 3) as usize;
        ensure!(
            line_to & 7 == 2 && count >= 2 && remaining.len() > 3 + count * 2,
            "水域の頂点数が不正です"
        );
        let mut ring = Vec::with_capacity(count + 1);
        for values in
            std::iter::once(&remaining[..2]).chain(remaining[3..3 + count * 2].chunks_exact(2))
        {
            for axis in 0..2 {
                at[axis] += offset(values[axis]);
                ensure!(
                    (0..=i64::from(extent)).contains(&at[axis]),
                    "水域の頂点がタイル範囲外です"
                );
            }
            ring.push(at);
        }
        ensure!(remaining[3 + count * 2] == 15, "水域の輪郭が閉じていません");
        rings.push(ring);
        rest = &remaining[4 + count * 2..];
    }
    Ok(rings)
}

fn area(ring: &[[i64; 2]]) -> i64 {
    ring.iter()
        .zip(ring.iter().cycle().skip(1))
        .map(|([ax, ay], [bx, by])| ax * by - ay * bx)
        .sum()
}

fn triangulate(
    result: &mut Geometry,
    positions: &[f64],
    holes: &[usize],
    extent: u32,
) -> Result<()> {
    if positions.is_empty() {
        return Ok(());
    }
    let first = result.vertices.len();
    let first_index = result.indices.len();
    let base = u32::try_from(first)?;
    let indices = earcutr::earcut(positions, holes, 2).context("水域の三角形分割に失敗しました")?;
    result
        .indices
        .extend(indices.into_iter().map(|i| base + i as u32));
    result.vertices.extend(
        positions
            .chunks_exact(2)
            .map(|xy| [xy[0] as f32 / extent as f32, xy[1] as f32 / extent as f32]),
    );
    let mut bounds = [1_f32, 1., 0., 0.];
    for &[x, y] in &result.vertices[first..] {
        bounds[0] = bounds[0].min(x);
        bounds[1] = bounds[1].min(y);
        bounds[2] = bounds[2].max(x);
        bounds[3] = bounds[3].max(y);
    }
    result.parts.push(Part {
        bounds,
        vertices: first..result.vertices.len(),
        indices: first_index..result.indices.len(),
    });
    Ok(())
}

fn water_layer(payload: &[u8]) -> Result<VectorLayer> {
    let mut raw = Vec::new();
    GzDecoder::new(payload)
        .take(MAX_DECODE_BYTES + 1)
        .read_to_end(&mut raw)?;
    ensure!(
        raw.len() as u64 <= MAX_DECODE_BYTES,
        "水域タイルが大きすぎます"
    );
    let tile = VectorTile::decode(raw.as_slice())?;
    let layer = tile
        .layers
        .into_iter()
        .find(|layer| layer.name == "water")
        .context("水域 MVT レイヤーがありません")?;
    let extent = layer.extent.unwrap_or(4096);
    ensure!(
        layer.version == 2 && (1..=MAX_TILE_EXTENT).contains(&extent),
        "水域 MVT の形式が不正です"
    );
    Ok(layer)
}

fn decode(payload: &[u8]) -> Result<Geometry> {
    let layer = water_layer(payload)?;
    let extent = layer.extent.unwrap_or(4096);
    let mut result = Geometry::default();
    for feature in layer.features {
        ensure!(feature.kind == Some(3), "水域 MVT に面以外の地物があります");
        let mut positions = Vec::new();
        let mut holes = Vec::new();
        for ring in rings(&feature.geometry, extent)? {
            match area(&ring).cmp(&0) {
                std::cmp::Ordering::Greater => {
                    triangulate(&mut result, &positions, &holes, extent)?;
                    positions.clear();
                    holes.clear();
                }
                std::cmp::Ordering::Less => {
                    ensure!(!positions.is_empty(), "外周がない水域の穴です");
                    holes.push(positions.len() / 2);
                }
                std::cmp::Ordering::Equal => continue,
            }
            positions.extend(ring.into_iter().flatten().map(|value| value as f64));
        }
        triangulate(&mut result, &positions, &holes, extent)?;
    }
    Ok(result)
}

fn payload(conn: &Connection, (dataset, layer, tile): Key) -> Result<Option<Vec<u8>>> {
    Ok(conn.query_row(
        "SELECT payload FROM surface_vector_tiles WHERE dataset_key=?1 AND layer_key=?2 AND z=?3 AND x=?4 AND y=?5",
        (dataset, layer, tile.z, tile.x, tile.y), |row| row.get(0),
    ).optional()?)
}

fn read(conn: &Connection, key: Key) -> Result<Option<Geometry>> {
    payload(conn, key)?.as_deref().map(decode).transpose()
}

pub fn rasterize(
    conn: &Connection,
    dataset: i64,
    layer: i64,
    tile: Tile,
) -> Result<Option<image::RgbaImage>> {
    let Some(payload) = payload(conn, (dataset, layer, tile))? else {
        return Ok(None);
    };
    Ok(Some(rasterize_payload(&payload, 512)?))
}

fn rasterize_payload(payload: &[u8], side: u32) -> Result<image::RgbaImage> {
    let layer = water_layer(payload)?;
    let extent = layer.extent.unwrap_or(4096);
    let scale = side as f32 / extent as f32;
    let mut path = tiny_skia::PathBuilder::new();
    for feature in layer.features {
        ensure!(feature.kind == Some(3), "水域 MVT に面以外の地物があります");
        for ring in rings(&feature.geometry, extent)? {
            let mut points = ring
                .into_iter()
                .map(|[x, y]| [x as f32 * scale, y as f32 * scale]);
            let first = points.next().unwrap();
            path.move_to(first[0], first[1]);
            for [x, y] in points {
                path.line_to(x, y);
            }
            path.close();
        }
    }
    let mut coverage = tiny_skia::Pixmap::new(side, side).context("水域マスクを確保できません")?;
    if let Some(path) = path.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(tiny_skia::Color::WHITE);
        coverage.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }
    image::RgbaImage::from_raw(side, side, coverage.take())
        .context("水域マスクの画素数が一致しません")
}

type Key = (i64, i64, Tile);

pub struct Overlay {
    jobs: mpsc::Sender<Key>,
    replies: mpsc::Receiver<(Key, Result<Option<Geometry>>)>,
    pending: HashSet<Key>,
    cache: HashMap<Key, (u64, Option<Geometry>)>,
    bytes: usize,
    displayed: HashMap<(i64, i64), lod_fade::State<u32>>,
    mesh_view: Option<(View, Rect, bool)>,
    meshes: HashMap<(Key, Tile, Color32), Arc<Mesh>>,
    pub error: Option<String>,
}

fn bytes(value: &Option<Geometry>) -> usize {
    value.as_ref().map_or(0, |g| {
        g.vertices.len() * 8 + g.indices.len() * 4 + g.parts.len() * std::mem::size_of::<Part>()
    })
}

fn project_mesh(
    geometry: &Geometry,
    visible: [f64; 4],
    color: Color32,
    screen: impl Fn([f32; 2]) -> Option<Pos2>,
) -> Mesh {
    let mut mesh = Mesh::default();
    let mut projected = Vec::new();
    for part in &geometry.parts {
        let [left, top, right, bottom] = part.bounds.map(f64::from);
        if right < visible[0] || bottom < visible[1] || left > visible[2] || top > visible[3] {
            continue;
        }
        projected.clear();
        for &vertex in &geometry.vertices[part.vertices.clone()] {
            projected.push(
                screen(vertex)
                    .filter(|point| point.x.is_finite() && point.y.is_finite())
                    .map(|point| {
                        let index = mesh.vertices.len() as u32;
                        mesh.colored_vertex(point, color);
                        index
                    }),
            );
        }
        mesh.indices.extend(
            geometry.indices[part.indices.clone()]
                .chunks_exact(3)
                .filter_map(|triangle| {
                    let index = |i: u32| projected[i as usize - part.vertices.start];
                    Some([
                        index(triangle[0])?,
                        index(triangle[1])?,
                        index(triangle[2])?,
                    ])
                })
                .flatten(),
        );
    }
    mesh
}

fn intersects_view(tile: Tile, bounds: [f64; 4]) -> bool {
    let scale = f64::from(1u32 << tile.z);
    let top = f64::from(tile.y) / scale;
    let left = f64::from(tile.x) / scale;
    let step = 1. / scale;
    top + step >= bounds[1]
        && top <= bounds[3]
        && [-1., 0., 1.]
            .into_iter()
            .any(|offset| left + offset + step >= bounds[0] && left + offset <= bounds[2])
}

fn distance_to_center(tile: Tile, center: [f64; 2]) -> f64 {
    let scale = f64::from(1u32 << tile.z);
    let dx = ((f64::from(tile.x) + 0.5) / scale - center[0] + 0.5).rem_euclid(1.) - 0.5;
    let dy = (f64::from(tile.y) + 0.5) / scale - center[1];
    dx * dx + dy * dy
}

#[cfg(test)]
fn visible_tiles(stored: &[Tile], bounds: [f64; 4], center: [f64; 2]) -> Vec<Tile> {
    let mut tiles: Vec<_> = stored
        .iter()
        .copied()
        .filter(|&tile| intersects_view(tile, bounds))
        .collect();
    tiles.sort_by(|&a, &b| distance_to_center(a, center).total_cmp(&distance_to_center(b, center)));
    tiles
}

fn water_regions(
    available: &HashMap<u32, Vec<Tile>>,
    zoom: u32,
    bounds: [f64; 4],
    center: [f64; 2],
) -> Vec<(Tile, Tile)> {
    let visible: HashSet<_> = available
        .iter()
        .filter(|&(&z, _)| z <= zoom)
        .flat_map(|(_, tiles)| tiles.iter().copied())
        .filter(|&tile| intersects_view(tile, bounds))
        .collect();
    let Some(minimum) = visible.iter().map(|tile| tile.z).min() else {
        return Vec::new();
    };
    let source = |region: Tile, max_zoom: u32| {
        (minimum..=max_zoom)
            .rev()
            .map(|z| lod_fade::sample(region, z, lod_fade::FULL_UV).0)
            .find(|tile| visible.contains(tile))
    };
    let mut roots = Vec::new();
    let mut details = Vec::new();
    for &tile in &visible {
        if tile.z == minimum || source(tile, tile.z - 1).is_none() {
            roots.push(tile);
        } else {
            details.push(tile);
        }
    }
    roots.sort_unstable_by_key(|tile| tile.z);
    let mut regions: Vec<_> = transition_regions(roots, details.into_iter())
        .into_iter()
        .filter(|&region| intersects_view(region, bounds))
        .filter_map(|region| source(region, region.z).map(|tile| (region, tile)))
        .collect();
    regions.sort_by(|&(a, _), &(b, _)| {
        distance_to_center(a, center)
            .total_cmp(&distance_to_center(b, center))
            .then_with(|| (a.z, a.x, a.y).cmp(&(b.z, b.x, b.y)))
    });
    regions
}

fn clip_triangle(
    triangle: [[f32; 2]; 3],
    uv: Rect,
    points: &mut Vec<[f32; 2]>,
    scratch: &mut Vec<[f32; 2]>,
) {
    points.clear();
    points.extend(triangle);
    for (axis, edge, is_minimum) in [
        (0, uv.min.x, true),
        (0, uv.max.x, false),
        (1, uv.min.y, true),
        (1, uv.max.y, false),
    ] {
        let Some(&last) = points.last() else { break };
        let inside = |p: [f32; 2]| {
            if is_minimum {
                p[axis] >= edge
            } else {
                p[axis] <= edge
            }
        };
        scratch.clear();
        let mut previous = last;
        for &next in &*points {
            if inside(previous) != inside(next) {
                let other = 1 - axis;
                let t = (edge - previous[axis]) / (next[axis] - previous[axis]);
                let mut intersection = [0.; 2];
                intersection[axis] = edge;
                intersection[other] = previous[other] + (next[other] - previous[other]) * t;
                scratch.push(intersection);
            }
            if inside(next) {
                scratch.push(next);
            }
            previous = next;
        }
        std::mem::swap(points, scratch);
    }
}

fn project_clipped_mesh(
    geometry: &Geometry,
    visible: [f64; 4],
    uv: Rect,
    color: Color32,
    screen: impl Fn([f32; 2]) -> Option<Pos2>,
) -> Mesh {
    let mut mesh = Mesh::default();
    let mut points = Vec::with_capacity(7);
    let mut scratch = Vec::with_capacity(7);
    let mut projected = Vec::with_capacity(7);
    for part in &geometry.parts {
        let [left, top, right, bottom] = part.bounds;
        if f64::from(right) < visible[0].max(f64::from(uv.min.x))
            || f64::from(bottom) < visible[1].max(f64::from(uv.min.y))
            || f64::from(left) > visible[2].min(f64::from(uv.max.x))
            || f64::from(top) > visible[3].min(f64::from(uv.max.y))
        {
            continue;
        }
        for triangle in geometry.indices[part.indices.clone()].chunks_exact(3) {
            clip_triangle(
                std::array::from_fn(|i| geometry.vertices[triangle[i] as usize]),
                uv,
                &mut points,
                &mut scratch,
            );
            if points.len() < 3 {
                continue;
            }
            projected.clear();
            projected.extend(
                points
                    .iter()
                    .copied()
                    .filter_map(|p| screen(p).filter(|p| p.x.is_finite() && p.y.is_finite())),
            );
            if projected.len() != points.len() {
                continue;
            }
            let first = mesh.vertices.len() as u32;
            for &point in &projected {
                mesh.colored_vertex(point, color);
            }
            for i in 2..points.len() as u32 {
                mesh.add_triangle(first, first + i - 1, first + i);
            }
        }
    }
    mesh
}

fn water_opacities(alpha: f32, progress: f32) -> (f32, f32) {
    let next = alpha * progress;
    // 重なる水面を順に描いても、元の不透明度を保つ。
    let remaining = 1. - next;
    let previous = if remaining > 0. {
        (1. - progress) / remaining
    } else {
        0.
    };
    (previous, progress)
}

impl Overlay {
    pub fn new(ctx: egui::Context, path: PathBuf) -> Self {
        let (jobs, incoming) = mpsc::channel();
        let (replies, outgoing) = mpsc::channel();
        let incoming = Arc::new(Mutex::new(incoming));
        for _ in 0..4 {
            let (incoming, replies, ctx, path) =
                (incoming.clone(), replies.clone(), ctx.clone(), path.clone());
            std::thread::spawn(move || {
                let conn = db::open(&path);
                loop {
                    let job = incoming.lock().expect("vector tile queue").recv();
                    let Ok(key) = job else { break };
                    let result = match &conn {
                        Ok(conn) => read(conn, key),
                        Err(error) => Err(anyhow::anyhow!("{error:#}")),
                    };
                    if replies.send((key, result)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Self {
            jobs,
            replies: outgoing,
            pending: HashSet::new(),
            cache: HashMap::new(),
            bytes: 0,
            displayed: HashMap::new(),
            mesh_view: None,
            meshes: HashMap::new(),
            error: None,
        }
    }

    pub fn paint(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        view: &View,
        projection: Option<&yamamuki_terrain_view::Projection>,
        dataset: i64,
        layer: i64,
        zoom: u32,
        prefetch: Option<u32>,
        available: &HashMap<u32, Vec<Tile>>,
        color: Color32,
    ) {
        let frame = painter.ctx().cumulative_pass_nr();
        let current_view = (*view, rect, projection.is_some());
        if self.mesh_view != Some(current_view) {
            self.meshes.clear();
            self.mesh_view = Some(current_view);
        }
        for (key, result) in self.replies.try_iter() {
            self.pending.remove(&key);
            let geometry = result.unwrap_or_else(|error| {
                self.error = Some(format!("水域ベクトルを読み込めません: {error:#}"));
                None
            });
            self.bytes += bytes(&geometry);
            self.cache.insert(key, (frame, geometry));
        }
        let [min, max] = view.area(rect);
        let mut bounds = [min[0], min[1], max[0], max[1]];
        if let Some(projection) = projection {
            let projected = projection.material_bounds(rect);
            if projected.iter().all(|value| value.is_finite()) {
                for axis in 0..2 {
                    bounds[axis] = bounds[axis].min(projected[axis]);
                    bounds[axis + 2] = bounds[axis + 2].max(projected[axis + 2]);
                }
            }
        }
        let visible = |z| water_regions(available, z, bounds, view.center);
        let target = visible(zoom);
        let current = (dataset, layer);
        let ready = target
            .iter()
            .all(|&(_, tile)| self.cache.contains_key(&(dataset, layer, tile)));
        let now = painter.ctx().input(|input| input.time);
        let state = self.displayed.entry(current).or_default();
        let coarsest = available.keys().copied().min().unwrap_or(zoom);
        let gap = state.current.unwrap_or(coarsest).abs_diff(zoom);
        state.update_with_gap(zoom, ready, true, now, gap);
        let display = state.current.unwrap_or(coarsest);
        let blend = state.blend(painter.ctx(), now).map(|(&z, t)| (z, t));
        let (previous_alpha, alpha) = blend.map_or((0., 1.), |(_, t)| {
            water_opacities(f32::from(color.a()) / 255., t)
        });
        let mut passes = Vec::with_capacity(2);
        if let Some((previous, _)) = blend {
            passes.push((visible(previous), previous_alpha));
        }
        passes.push((
            if display == zoom {
                target.clone()
            } else {
                visible(display)
            },
            alpha,
        ));
        let upcoming = if ready {
            prefetch.map_or_else(Vec::new, visible)
        } else {
            Vec::new()
        };
        for &(_, tile) in passes
            .iter()
            .flat_map(|(tiles, _)| tiles)
            .chain(&target)
            .chain(&upcoming)
        {
            let key = (dataset, layer, tile);
            if let Some((touched, _)) = self.cache.get_mut(&key) {
                *touched = frame;
            } else if self.pending.len() < PENDING
                && !self.pending.contains(&key)
                && self.jobs.send(key).is_ok()
            {
                self.pending.insert(key);
            }
        }
        for (tiles, alpha) in passes {
            if alpha <= 0. {
                continue;
            }
            for (region, tile) in tiles {
                let side = f64::from(1u32 << tile.z);
                let key = (dataset, layer, tile);
                let Some((_, Some(geometry))) = self.cache.get(&key) else {
                    continue;
                };
                let world = [f64::from(tile.x) / side, f64::from(tile.y) / side];
                let mesh = self.meshes.entry((key, region, color)).or_insert_with(|| {
                    // 経度が日付変更線をまたぐ場合、タイルと視野を同じ経度範囲に置く。
                    let shift = (view.center[0] - world[0] - 0.5 / side).round();
                    let visible = [
                        (bounds[0] - world[0] - shift) * side,
                        (bounds[1] - world[1]) * side,
                        (bounds[2] - world[0] - shift) * side,
                        (bounds[3] - world[1]) * side,
                    ];
                    let screen = |[x, y]: [f32; 2]| {
                        let point = [
                            world[0] + f64::from(x) / side,
                            world[1] + f64::from(y) / side,
                        ];
                        match projection {
                            Some(projection) => projection.screen(rect, point, 0.),
                            None => Some(view.screen(rect, point)),
                        }
                    };
                    Arc::new(if tile == region {
                        project_mesh(geometry, visible, color, screen)
                    } else {
                        let (_, uv) = lod_fade::sample(region, tile.z, lod_fade::FULL_UV);
                        project_clipped_mesh(geometry, visible, uv, color, screen)
                    })
                });
                if !mesh.indices.is_empty() {
                    if alpha >= 1. {
                        painter.add(egui::Shape::mesh(mesh.clone()));
                    } else {
                        let mut tinted = (**mesh).clone();
                        let tint = color.gamma_multiply(alpha);
                        for vertex in &mut tinted.vertices {
                            vertex.color = tint;
                        }
                        painter.add(egui::Shape::mesh(tinted));
                    }
                }
            }
        }
        if self.bytes > CACHE_BYTES || self.cache.len() > 1024 {
            let mut evict = self
                .cache
                .iter()
                .filter(|(_, (time, _))| *time != frame)
                .map(|(key, (time, _))| (*time, *key))
                .collect::<Vec<_>>();
            evict.sort_unstable_by_key(|(time, _)| *time);
            for (_, key) in evict {
                if self.bytes <= CACHE_BYTES && self.cache.len() <= 1024 {
                    break;
                }
                if let Some((_, geometry)) = self.cache.remove(&key) {
                    self.bytes -= bytes(&geometry);
                    self.meshes.retain(|(mesh_key, _, _), _| *mesh_key != key);
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    pub(crate) fn fixture() -> Result<Vec<u8>> {
        let mut commands = Vec::new();
        let mut previous = [0i32; 2];
        for ring in [
            [[0, 0], [4096, 0], [4096, 4096], [0, 4096]],
            [[1024, 1024], [1024, 3072], [3072, 3072], [3072, 1024]],
        ] {
            for (i, point) in ring.into_iter().enumerate() {
                if i == 0 {
                    commands.push(9);
                }
                if i == 1 {
                    commands.push(26);
                }
                for axis in 0..2 {
                    let delta = point[axis] - previous[axis];
                    commands.push(((delta << 1) ^ (delta >> 31)) as u32);
                }
                previous = point;
            }
            commands.push(15);
        }
        let tile = VectorTile {
            layers: vec![VectorLayer {
                name: "water".into(),
                version: 2,
                extent: Some(4096),
                features: vec![Feature {
                    kind: Some(3),
                    geometry: commands,
                }],
            }],
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(&tile.encode_to_vec())?;
        Ok(gzip.finish()?)
    }

    #[test]
    fn sqlite_water_keeps_polygon_holes_in_mesh_and_terrain_mask() -> Result<()> {
        let temp = tempfile::NamedTempFile::new()?;
        let conn = Connection::open(temp.path())?;
        db::initialize(&conn)?;
        conn.execute_batch(
            r#"
            INSERT INTO datasets VALUES (1,'gsi-water-vector','surface','水域','test',1,'{}');
            INSERT INTO surface_layers VALUES (1,1,'water-vector','mask',20,'[]',
                '{"color":[114,172,204,255],"vectorEncoding":"mvt-gzip"}');
            INSERT INTO surface_levels VALUES (1,1,5,'z5',256);
            CREATE TABLE surface_vector_tiles(dataset_key,layer_key,z,x,y,payload);
        "#,
        )?;
        conn.execute(
            "INSERT INTO surface_vector_tiles VALUES (1,1,5,0,0,?1)",
            [fixture()?],
        )?;
        crate::surface::Source::open(temp.path().to_owned())?;
        let tile = Tile { z: 5, x: 0, y: 0 };
        let geometry = read(&conn, (1, 1, tile))?.unwrap();
        let filled_area: f32 = geometry
            .indices
            .chunks_exact(3)
            .map(|triangle| {
                let [a, b, c] = [triangle[0], triangle[1], triangle[2]]
                    .map(|index| geometry.vertices[index as usize]);
                ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() / 2.
            })
            .sum();
        assert_eq!(filled_area, 0.75);
        let image = rasterize(&conn, 1, 1, tile)?.unwrap();
        assert_eq!(image.get_pixel(40, 40)[1], 255);
        assert_eq!(image.get_pixel(256, 256)[1], 0);
        Ok(())
    }

    #[test]
    fn projected_mesh_uses_screen_positions_and_skips_hidden_triangles() {
        let geometry = Geometry {
            vertices: vec![[0., 0.], [1., 0.], [0., 1.], [1., 1.]],
            indices: vec![0, 1, 2, 1, 3, 2],
            parts: vec![Part {
                bounds: [0., 0., 1., 1.],
                vertices: 0..4,
                indices: 0..6,
            }],
        };
        let mesh = project_mesh(&geometry, [0., 0., 1., 1.], Color32::BLUE, |[x, y]| {
            (x + y < 2.).then_some(egui::pos2(30. + 100. * x, 50. + 60. * y))
        });
        assert_eq!(mesh.indices, [0, 1, 2]);
        assert_eq!(mesh.vertices[1].pos, egui::pos2(130., 50.));
        assert_eq!(mesh.vertices[2].pos, egui::pos2(30., 110.));
    }

    #[test]
    fn water_opacity_is_stable_where_levels_overlap() {
        for alpha in [0.4, 0.8, 1.] {
            for progress in [0., 0.25, 0.5, 0.75, 1.] {
                let (previous, next) = water_opacities(alpha, progress);
                let combined = alpha * next + alpha * previous * (1. - alpha * next);
                assert!((combined - alpha).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn tile_selection_keeps_stored_tiles_across_the_visible_area() {
        let hokkaido = Tile {
            z: 8,
            x: 229,
            y: 94,
        };
        let honshu = Tile {
            z: 8,
            x: 227,
            y: 100,
        };
        let outside = Tile {
            z: 8,
            x: 205,
            y: 105,
        };
        assert_eq!(
            visible_tiles(
                &[hokkaido, outside, honshu],
                [0.87, 0.36, 0.91, 0.41],
                [0.89, 0.393]
            ),
            vec![honshu, hokkaido],
        );
        assert_eq!(
            visible_tiles(
                &[hokkaido, outside, honshu],
                [0.888, 0.392, 0.890, 0.394],
                [0.889, 0.393]
            ),
            vec![honshu],
        );
    }

    #[test]
    fn missing_detail_uses_the_finest_parent_without_covering_present_children() {
        let coarse = Tile { z: 5, x: 26, y: 13 };
        let parent = Tile {
            z: 7,
            x: 107,
            y: 54,
        };
        let detail = Tile {
            z: 8,
            x: 214,
            y: 108,
        };
        let sibling = Tile {
            z: 8,
            x: 215,
            y: 108,
        };
        let available = HashMap::from([(5, vec![coarse]), (7, vec![parent]), (8, vec![detail])]);
        let resolved = water_regions(&available, 8, [0.815, 0.412, 0.846, 0.436], [0.838, 0.425]);
        assert!(resolved.contains(&(detail, detail)));
        assert!(resolved.contains(&(sibling, parent)));
        assert!(resolved.iter().any(|&(_, source)| source == coarse));
        assert!(!resolved.iter().any(|&(region, source)| {
            source != detail
                && region.z <= detail.z
                && lod_fade::sample(detail, region.z, lod_fade::FULL_UV).0 == region
        }));
        let taiwan_only =
            water_regions(&available, 8, [0.822, 0.411, 0.827, 0.418], [0.825, 0.415]);
        assert!(!taiwan_only.is_empty());
        assert!(taiwan_only.iter().all(|&(_, source)| source == coarse));
    }

    #[test]
    fn parent_triangles_are_clipped_to_the_fallback_region() -> Result<()> {
        let parent = decode(&fixture()?)?;
        let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(0.5, 0.5));
        let mesh = project_clipped_mesh(&parent, [0., 0., 1., 1.], uv, Color32::BLUE, |[x, y]| {
            Some(egui::pos2(x, y))
        });
        assert!(!mesh.indices.is_empty());
        assert!(mesh.vertices.iter().all(|vertex| uv.contains(vertex.pos)));
        let area: f32 = mesh
            .indices
            .chunks_exact(3)
            .map(|t| {
                let a = mesh.vertices[t[0] as usize].pos;
                let b = mesh.vertices[t[1] as usize].pos - a;
                let c = mesh.vertices[t[2] as usize].pos - a;
                (b.x * c.y - b.y * c.x).abs() / 2.
            })
            .sum();
        assert!((area - 0.1875).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn coarse_tiles_can_use_the_finest_coordinate_grid() -> Result<()> {
        let payload = fixture()?;
        let mut raw = Vec::new();
        GzDecoder::new(payload.as_slice()).read_to_end(&mut raw)?;
        let mut tile = VectorTile::decode(raw.as_slice())?;
        tile.layers[0].extent = Some(1 << 21);
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(&tile.encode_to_vec())?;
        let polygon = decode(&gzip.finish()?)?;
        assert!(polygon.vertices.contains(&[1. / 512., 1. / 512.]));
        assert!(!polygon.indices.is_empty());
        Ok(())
    }

    #[test]
    fn water_outside_the_visible_bounds_is_not_projected() {
        let geometry = Geometry {
            vertices: vec![
                [0., 0.],
                [0.2, 0.],
                [0., 0.2],
                [0.8, 0.8],
                [1., 0.8],
                [1., 1.],
            ],
            indices: vec![0, 1, 2, 3, 4, 5],
            parts: vec![
                Part {
                    bounds: [0., 0., 0.2, 0.2],
                    vertices: 0..3,
                    indices: 0..3,
                },
                Part {
                    bounds: [0.8, 0.8, 1., 1.],
                    vertices: 3..6,
                    indices: 3..6,
                },
            ],
        };
        let mesh = project_mesh(&geometry, [0.75, 0.75, 1., 1.], Color32::BLUE, |[x, y]| {
            assert!(x >= 0.8);
            Some(egui::pos2(x, y))
        });
        assert_eq!(mesh.indices, [0, 1, 2]);
        assert_eq!(mesh.vertices.len(), 3);
    }

    #[test]
    fn malformed_ring_is_rejected() {
        assert!(rings(&[9, 0, 0, 26, 0, 0, 0, 0, 0, 0, 14], 4096).is_err());
    }
}
