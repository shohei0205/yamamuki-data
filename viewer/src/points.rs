use anyhow::{Context, Result, ensure};
use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const INDEX_DEPTH: u32 = 20;
const AXIS: f64 = (1u32 << INDEX_DEPTH) as f64;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    #[serde(rename = "type")]
    kind: Option<PointKind>,
    #[serde(skip)]
    pub label_samples: Option<Box<crate::label_geometry::Samples>>,
    #[serde(skip)]
    pub area: Option<Box<crate::mountain_areas::Area>>,
    #[serde(skip)]
    pub lake_label: Option<Box<str>>,
    height_m: Option<f64>,
    base_diameter_m: Option<f64>,
    top_diameter_m: Option<f64>,
    pub id: String,
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub elevation_m: Option<f64>,
    pub name_reading: Option<NameReading>,
    pub aliases: Option<Vec<Alias>>,
    pub tags: Option<Vec<String>>,
    pub related_ids: Option<Vec<String>>,
    pub provenance: Option<serde_json::Value>,
    pub graphic: Option<Graphic>,
    pub osm_id: Option<serde_json::Number>,
    #[serde(skip)]
    pub original: Option<Box<RawValue>>,
}

pub const PROVENANCE_FIELDS: [(&str, &str); 3] = [
    ("dataSource", "出典"),
    ("classification", "取得元での分類"),
    ("elevationSource", "標高の出典"),
];

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PointKind {
    Peak,
    Area,
    Dam,
    Lake,
    Landmark,
    #[serde(other)]
    Other,
}

impl Point {
    pub fn kind(&self) -> PointKind {
        self.kind.unwrap_or(PointKind::Peak)
    }

    pub fn landmark(&self) -> Option<yamamuki_terrain_view::Landmark> {
        if !matches!(self.kind, Some(PointKind::Landmark)) {
            return None;
        }
        Some(yamamuki_terrain_view::Landmark {
            world: project(self.latitude, self.longitude),
            ground: self.elevation_m?,
            height: self.height_m.filter(|v| *v > 0.)?,
            base_diameter: self.base_diameter_m.filter(|v| *v > 0.)?,
            top_diameter: self.top_diameter_m.filter(|v| *v >= 0.)?,
        })
    }

    pub fn elevation_label(&self) -> String {
        if let Some(area) = &self.area {
            return format!("山域　表示優先度 {}", area.priority);
        }
        if let Some(b) = self.landmark() {
            format!("地盤標高 {} m　高さ {} m　頂部標高 {:.1} m", b.ground, b.height, b.summit())
        } else {
            self.elevation_m.map_or("標高不明".into(), |v| format!("標高 {v} m"))
        }
    }

    pub fn provenance_codes(&self, field: &str) -> impl Iterator<Item = &str> {
        self.provenance
            .as_ref()
            .and_then(|value| value.get(field))
            .and_then(|value| value.as_str())
            .unwrap_or("unknown")
            .split(';')
            .map(str::trim)
    }
}

#[derive(Deserialize)]
pub struct Graphic {
    pub svg: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Alias {
    Name(String),
    Detail {
        name: String,
        #[serde(rename = "nameReading")]
        name_reading: Option<NameReading>,
    },
}

impl Alias {
    pub fn name(&self) -> &str {
        match self {
            Self::Name(name) | Self::Detail { name, .. } => name,
        }
    }

    pub fn reading(&self) -> Option<&NameReading> {
        match self {
            Self::Detail { name_reading, .. } => name_reading.as_ref(),
            Self::Name(_) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum NameReading {
    Single(String),
    Multiple(Vec<String>),
}

impl NameReading {
    pub fn readings(&self) -> &[String] {
        match self {
            Self::Single(reading) => std::slice::from_ref(reading),
            Self::Multiple(readings) => readings,
        }
    }

    pub fn display(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Single(reading) => std::borrow::Cow::Borrowed(reading),
            Self::Multiple(readings) => std::borrow::Cow::Owned(readings.join(" / ")),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    schema_format: String,
    schema_version: f64,
    metadata: Option<serde_json::Value>,
    points: Vec<Box<RawValue>>,
}

pub fn project(latitude: f64, longitude: f64) -> [f64; 2] {
    let lat = latitude.clamp(-85.051_128_78, 85.051_128_78).to_radians();
    [
        (longitude / 360. + 0.5).clamp(0., 1.),
        (0.5 - lat.tan().asinh() / std::f64::consts::TAU).clamp(0., 1.),
    ]
}

pub fn unproject([x, y]: [f64; 2]) -> [f64; 2] {
    let latitude = ((0.5 - y) * std::f64::consts::TAU)
        .sinh()
        .atan()
        .to_degrees();
    [latitude, (x - 0.5) * 360.]
}

fn morton([x, y]: [f64; 2]) -> u64 {
    let x = (x * AXIS).min(AXIS - 1.) as u32;
    let y = (y * AXIS).min(AXIS - 1.) as u32;
    (0..INDEX_DEPTH).rev().fold(0, |key, bit| {
        (key << 2) | u64::from((x >> bit & 1) | (y >> bit & 1) << 1)
    })
}

struct Entry {
    file: usize,
    source_index: usize,
    key: u64,
    world: [f64; 2],
    point: Point,
}

#[derive(Clone, Copy)]
pub struct Mark {
    pub index: usize,
    pub world: [f64; 2],
    pub matched: bool,
}

pub fn is_sqlite(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["sqlite3", "sqlite", "db"]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

pub struct FileInfo {
    pub format: &'static str,
    pub size_bytes: Option<u64>,
    pub dataset: Option<yamamuki_data_sqlite::Dataset>,
    pub metadata_json: Option<String>,
    pub coverage: crate::coverage::Coverage,
}

pub struct PointFile {
    pub path: PathBuf,
    pub enabled: bool,
    pub count: usize,
    pub info: FileInfo,
}

pub struct Points {
    pub files: Vec<PointFile>,
    entries: Vec<Entry>,
    pub area_indices: Vec<usize>,
    pub landmark_indices: Vec<usize>,
    pub bounds: [[f64; 2]; 2],
}

impl Points {
    pub fn open(path: &Path) -> Result<Self> {
        if is_sqlite(path) {
            return Self::try_open_sqlite(path)?.context("地点データセットがありません");
        }
        let file = File::open(path)?;
        let size_bytes = file.metadata().ok().map(|metadata| metadata.len());
        let mut points =
            Self::read(file).with_context(|| format!("地点ファイル {}", path.display()))?;
        points.files[0].path = path.to_owned();
        points.files[0].info.size_bytes = size_bytes;
        Ok(points)
    }

    pub fn try_open_sqlite(path: &Path) -> Result<Option<Self>> {
        use yamamuki_data_sqlite as sqlite;
        let db = sqlite::open(path)?;
        let mut datasets = sqlite::datasets(&db)?;
        datasets.retain(|dataset| dataset.kind == "points");
        if datasets.is_empty() {
            return Ok(None);
        }
        let dataset = datasets
            .into_iter()
            .find(|dataset| dataset.format_version == 6)
            .context("地点SQLiteの格納形式の版に対応していません")?;
        let mut statement = db.prepare(
            "SELECT point_id, payload_json FROM point_records WHERE dataset_key = ?1 ORDER BY ordinal",
        )?;
        let mut rows = statement.query([dataset.key])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let original = RawValue::from_string(row.get(1)?)?;
            let point = Self::decode_point(original)?;
            ensure!(point.id == id, "地点SQLiteの地点IDが一致しません");
            entries.push(point);
        }
        let metadata_json = Some(serde_json::to_string_pretty(&dataset.metadata)?);
        let mut points = Self::from_points(
            entries,
            FileInfo {
                format: "SQLite コンテナ版1",
                size_bytes: std::fs::metadata(path).ok().map(|metadata| metadata.len()),
                coverage: crate::coverage::Coverage::from_metadata(&dataset.metadata, false)?,
                dataset: Some(dataset),
                metadata_json,
            },
        )?;
        points.files[0].path = path.to_owned();
        Ok(Some(points))
    }

    pub(crate) fn read(input: impl Read) -> Result<Self> {
        let mut file = BufReader::new(input);
        let compressed = file.fill_buf()?.starts_with(&[0x1f, 0x8b]);
        let input: Box<dyn Read> = if compressed {
            Box::new(MultiGzDecoder::new(file))
        } else {
            Box::new(file)
        };
        let mut input = BufReader::new(input);
        if input.fill_buf()?.starts_with(&[0xef, 0xbb, 0xbf]) {
            input.consume(3);
        }
        let first = loop {
            let buf = input.fill_buf()?;
            let i = buf.iter().position(|b| !b.is_ascii_whitespace());
            if let Some(i) = i {
                let first = buf[i];
                input.consume(i);
                break first;
            }
            ensure!(!buf.is_empty(), "地点JSONが空です");
            let len = buf.len();
            input.consume(len);
        };
        let (points, metadata) = match first {
            b'[' => (
                serde_json::from_reader::<_, Vec<Box<RawValue>>>(input)?,
                None,
            ),
            b'{' => {
                let doc: Document = serde_json::from_reader(input)?;
                ensure!(
                    doc.schema_format == "yamamuki-points" && doc.schema_version == 6.,
                    "地点JSONの形式または版に対応していません"
                );
                (doc.points, doc.metadata)
            }
            _ => anyhow::bail!("地点JSONの配列または版6のオブジェクトが必要です"),
        };
        let coverage = metadata
            .as_ref()
            .map(|info| crate::coverage::Coverage::from_metadata(info, false))
            .transpose()?
            .unwrap_or_default();
        let metadata_json = metadata
            .as_ref()
            .map(serde_json::to_string_pretty)
            .transpose()?;
        let entries = points
            .into_iter()
            .map(Self::decode_point)
            .collect::<Result<_>>()?;
        Self::from_points(
            entries,
            FileInfo {
                format: match (first == b'[', compressed) {
                    (true, true) => "地点JSON 配列形式 (gzip)",
                    (true, false) => "地点JSON 配列形式",
                    (false, true) => "地点JSON 版6 (gzip)",
                    (false, false) => "地点JSON 版6",
                },
                size_bytes: None,
                dataset: None,
                coverage,
                metadata_json,
            },
        )
    }

    fn decode_point(original: Box<RawValue>) -> Result<Point> {
        let mut point: Point = serde_json::from_str(original.get())?;
        point.original = Some(original);
        ensure!(
            !point.id.trim().is_empty()
                && !point.name.trim().is_empty()
                && (-90.0..=90.0).contains(&point.latitude)
                && (-180.0..=180.0).contains(&point.longitude),
            "地点ID、名称、緯度、経度を確認してください"
        );
        ensure!(
            !matches!(point.kind, Some(PointKind::Landmark)) || point.landmark().is_some(),
            "ランドマーク {} の地盤標高、高さ、上下の直径を確認してください",
            point.id
        );
        if matches!(point.kind, Some(PointKind::Area)) {
            point.area = Some(Box::new(crate::mountain_areas::Area::read(
                point.original.as_ref().unwrap().get(),
            ).with_context(|| format!("山域 {} の読み込みに失敗しました", point.id))?));
        }
        if matches!(point.kind, Some(PointKind::Dam | PointKind::Lake)) {
            #[derive(Deserialize)]
            struct Range {
                #[serde(rename = "labelGeometry")]
                geometry: Option<crate::label_geometry::Geometry>,
                #[serde(rename = "areaM2")]
                area: Option<u64>,
                #[serde(rename = "boundingBoxWidthM")]
                width: Option<f64>,
                #[serde(rename = "boundingBoxDepthM")]
                depth: Option<f64>,
            }
            let range: Range = serde_json::from_str(point.original.as_ref().unwrap().get())?;
            if matches!(point.kind, Some(PointKind::Lake)) {
                let mut labels = Vec::new();
                if let Some(area) = range.area {
                    let mut digits = area.to_string();
                    for offset in (1..=digits.len().saturating_sub(3)).rev().step_by(3) {
                        digits.insert(offset, ',');
                    }
                    labels.push(format!("湖面積 {digits} m²"));
                }
                if let Some(width) = range.width {
                    labels.push(format!("幅 {width:.1} m"));
                }
                if let Some(depth) = range.depth {
                    labels.push(format!("奥行き {depth:.1} m"));
                }
                if !labels.is_empty() {
                    point.lake_label = Some(labels.join("　").into_boxed_str());
                }
            }
            if let Some(geometry) = range.geometry {
                ensure!(matches!((&point.kind, &geometry),
                    (Some(PointKind::Dam), crate::label_geometry::Geometry::LineString(_))
                    | (Some(PointKind::Lake), crate::label_geometry::Geometry::Polygon(_))),
                    "地点の種類と表示範囲が一致しません");
                point.label_samples = Some(Box::new(geometry.samples()?));
            }
        }
        Ok(point)
    }

    fn from_points(points: Vec<Point>, info: FileInfo) -> Result<Self> {
        ensure!(!points.is_empty(), "地点がありません");
        let mut entries = Vec::with_capacity(points.len());
        for (source_index, point) in points.into_iter().enumerate() {
            let world = project(point.latitude, point.longitude);
            entries.push(Entry {
                file: 0,
                source_index,
                key: morton(world),
                world,
                point,
            });
        }
        let mut result = Self {
            files: vec![PointFile {
                path: PathBuf::new(),
                enabled: true,
                count: entries.len(),
                info,
            }],
            landmark_indices: Vec::new(),
            area_indices: Vec::new(),
            entries,
            bounds: Default::default(),
        };
        result.reindex();
        Ok(result)
    }

    pub fn file_index(&self, index: usize) -> usize {
        self.entries[index].file
    }

    pub fn file(&self, index: usize) -> &PointFile {
        &self.files[self.entries[index].file]
    }

    pub fn contains_path(&self, path: &Path) -> bool {
        let canonical = path.canonicalize().ok();
        self.files.iter().any(|file| file.path == path
            || canonical.as_ref().is_some_and(|p| file.path.canonicalize().ok().as_ref() == Some(p)))
    }

    // 地図の検索順とファイル内の順番を分け、ID が重なる地点も別々に扱う。
    pub fn append(&mut self, mut other: Self) {
        for entry in &mut other.entries {
            entry.file += self.files.len();
            entry.source_index += self.entries.len();
        }
        self.files.append(&mut other.files);
        self.entries.append(&mut other.entries);
        self.reindex();
    }

    pub fn remove_file(&mut self, file: usize) {
        let count = self.files.remove(file).count;
        self.entries.retain_mut(|entry| {
            if entry.file == file {
                return false;
            }
            if entry.file > file {
                entry.file -= 1;
                entry.source_index -= count;
            }
            true
        });
        self.reindex();
    }

    fn reindex(&mut self) {
        if self.files.len() == 1 {
            // 旧スナップショットの選択番号はこの並びを使う。
            self.entries.sort_unstable_by_key(|entry| entry.key);
        } else {
            self.entries.sort_unstable_by_key(|entry| (entry.key, entry.source_index));
        }
        self.bounds = [[1., 1.], [0., 0.]];
        self.landmark_indices.clear();
        self.area_indices.clear();
        for (index, entry) in self.entries.iter().enumerate() {
            for (axis, value) in entry.world.into_iter().enumerate() {
                self.bounds[0][axis] = self.bounds[0][axis].min(value);
                self.bounds[1][axis] = self.bounds[1][axis].max(value);
            }
            if let Some(area) = &entry.point.area {
                self.area_indices.push(index);
                for axis in 0..2 {
                    self.bounds[0][axis] = self.bounds[0][axis].min(area.bounds[0][axis]);
                    self.bounds[1][axis] = self.bounds[1][axis].max(area.bounds[1][axis]);
                }
            }
            if entry.point.area.is_some() || entry.point.landmark().is_some() || entry.point.label_samples.is_some() {
                self.landmark_indices.push(index);
            }
        }
    }

    pub fn index_of_source(&self, source: usize) -> Option<usize> {
        self.entries.iter().position(|entry| entry.source_index == source)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn source_index(&self, index: usize) -> usize {
        self.entries[index].source_index
    }

    pub fn point(&self, index: usize) -> &Point {
        &self.entries[index].point
    }

    #[cfg(test)]
    pub fn marks(&self, area: [[f64; 2]; 2], scale: f64) -> Vec<Mark> {
        self.filtered_marks(area, scale, &[])
    }

    pub fn filtered_marks(&self, area: [[f64; 2]; 2], scale: f64, prefix: &[usize]) -> Vec<Mark> {
        let mut marks = Vec::new();
        self.visit(
            0..self.entries.len(),
            [0., 0.],
            1.,
            0,
            area,
            scale,
            prefix,
            &mut marks,
        );
        marks
    }

    fn visit(
        &self,
        range: std::ops::Range<usize>,
        origin: [f64; 2],
        side: f64,
        depth: u32,
        area: [[f64; 2]; 2],
        scale: f64,
        prefix: &[usize],
        marks: &mut Vec<Mark>,
    ) {
        if range.is_empty()
            || (0..2)
                .any(|axis| origin[axis] > area[1][axis] || origin[axis] + side < area[0][axis])
        {
            return;
        }
        if range.len() == 1 || side * scale <= 26. || depth == INDEX_DEPTH {
            for index in range {
                if !self.file(index).enabled {
                    continue;
                }
                let world = self.entries[index].world;
                if (0..2).all(|axis| (area[0][axis]..=area[1][axis]).contains(&world[axis])) {
                    marks.push(Mark {
                        index,
                        world,
                        matched: prefix.is_empty() || prefix[index + 1] > prefix[index],
                    });
                }
            }
            return;
        }
        let shift = (INDEX_DEPTH - depth - 1) * 2;
        let side = side * 0.5;
        let mut start = range.start;
        for q in 0..4 {
            let end = start
                + self.entries[start..range.end].partition_point(|e| (e.key >> shift) & 3 <= q);
            let corner = [
                origin[0] + (q & 1) as f64 * side,
                origin[1] + (q >> 1) as f64 * side,
            ];
            self.visit(
                start..end,
                corner,
                side,
                depth + 1,
                area,
                scale,
                prefix,
                marks,
            );
            start = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const V5: &str =
        r#"[{"id":"fuji","name":"富士山","latitude":35.36,"longitude":138.73,"elevationM":3776}]"#;

    #[test]
    fn lake_label_skips_missing_values_and_dams() {
        let data = Points::read(br#"[
            {"id":"old","type":"lake","name":"A","latitude":36,"longitude":138},
            {"id":"dam","type":"dam","name":"B","latitude":36,"longitude":138,"areaM2":100},
            {"id":"lake","type":"lake","name":"C","latitude":36,"longitude":138,"areaM2":1234567}
        ]"#.as_slice()).unwrap();
        assert!(data.point(0).lake_label.is_none());
        assert!(data.point(1).lake_label.is_none());
        assert_eq!(data.point(2).lake_label.as_deref(), Some("湖面積 1,234,567 m²"));
    }

    #[test]
    fn landmark_dimensions_and_marker_height() {
        let input = include_bytes!("../../points/landmarks/landmarks.json");
        let data = Points::read(&input[..]).unwrap();
        assert_eq!(data.landmark_indices.len(), 3);
        let tower = data.landmark_indices.iter().map(|&i| data.point(i))
            .find(|p| p.id == "landmarks:tokyo-skytree").unwrap();
        let b = tower.landmark().unwrap();
        assert_eq!(b.summit(), 635.9);
        assert_eq!((b.base_diameter, b.top_diameter), (65., 6.));
        assert!(tower.elevation_label().contains("頂部標高 635.9 m"));
        let plain = Points::read(V5.as_bytes()).unwrap();
        assert!(plain.landmark_indices.is_empty());
        let source = std::str::from_utf8(input).unwrap();
        for diameter in [0, 65, -1] {
            let edited = source.replace(r#""topDiameterM":6"#, &format!(r#""topDiameterM":{diameter}"#));
            assert_eq!(Points::read(edited.as_bytes()).is_ok(), diameter >= 0);
        }
    }

    #[test]
    fn opens_legacy_and_gzipped_v6_with_bom() {
        let plain = Points::read(V5.as_bytes()).unwrap();
        let doc = format!(
            "\u{feff}{{\"schemaFormat\":\"yamamuki-points\",\"schemaVersion\":6,\"points\":{V5}}}"
        );
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(doc.as_bytes()).unwrap();
        let zipped = Points::read(gz.finish().unwrap().as_slice()).unwrap();
        assert_eq!(plain.bounds, zipped.bounds);
        assert_eq!(zipped.point(0).elevation_m, Some(3776.));
        assert!(
            Points::read(
                doc.replace("\"schemaVersion\":6", "\"schemaVersion\":6.0")
                    .as_bytes()
            )
            .is_ok()
        );
        assert!(
            Points::read(
                doc.replace("\"schemaVersion\":6", "\"schemaVersion\":7")
                    .as_bytes()
            )
            .is_err()
        );
        assert!(Points::read(V5.replace("35.36", "90.01").as_bytes()).is_err());
    }

    #[test]
    fn reads_a_single_reading_or_multiple_readings() {
        for (reading, expected) in [
            (r#""はくばだけ""#, Some("はくばだけ")),
            (
                r#"["しろうまだけ","はくばだけ"]"#,
                Some("しろうまだけ / はくばだけ"),
            ),
            ("null", None),
        ] {
            let point = V5.replace(
                r#""elevationM":3776"#,
                &format!(r#""elevationM":3776,"nameReading":{reading}"#),
            );
            let json = format!(
                r#"{{"schemaFormat":"yamamuki-points","schemaVersion":6,"points":{point}}}"#
            );
            let points = Points::read(json.as_bytes()).unwrap();
            let text = points
                .point(0)
                .name_reading
                .as_ref()
                .map(NameReading::display);
            assert_eq!(text.as_deref(), expected);
        }
    }

    #[test]
    fn nearby_points_keep_their_own_markers_at_all_zooms() {
        let json = V5.replace(
            "}]",
            r#"},{"id":"neighbor","name":"近傍","latitude":35.361,"longitude":138.731}]"#,
        );
        let points = Points::read(json.as_bytes()).unwrap();
        let all = [[0.; 2], [1.; 2]];
        let overview = points.marks(all, 256.);
        assert_eq!(overview.len(), 2);
        let marks = points.marks(points.bounds, 256. * (1u32 << 18) as f64);
        assert_eq!(marks.len(), 2);
        for mark in overview.into_iter().chain(marks) {
            let point = points.point(mark.index);
            assert_eq!(mark.world, project(point.latitude, point.longitude));
        }
    }
}

#[cfg(test)]
#[path = "point_schema_tests.rs"]
mod point_schema_tests;
