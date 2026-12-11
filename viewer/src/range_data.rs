use crate::range_progress::{Event, Transfer, Zone};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::read::GzDecoder;
use reqwest::{StatusCode, Url, blocking::Client, header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
use yamamuki_data_sqlite::{
    self as db,
    rusqlite::{Connection, params_from_iter, types::Value},
};

const FOOTER: &[u8; 8] = b"YMRANGE1";
const INDEX_LIMIT: u64 = 4 * 1024 * 1024;
const DECODED_INDEX_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    schema_format: String,
    schema_version: u32,
    data_schema_format: Option<String>,
    data_schema_version: Option<u32>,
    dataset_id: String,
    #[serde(alias = "name")]
    title: Option<String>,
    #[serde(rename = "surface_layers", alias = "layers")]
    layers: Option<Vec<Layer>>,
    version: String,
    download_url: String,
    size_bytes: Option<u64>,
    #[serde(default)]
    sections: Vec<Section>,
    #[serde(rename = "rangeSectionGroups", alias = "sectionGroups")]
    section_groups: Option<Vec<SectionGroup>>,
    range_index: Option<IndexLocator>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexLocator {
    offset: u64,
    size_bytes: u64,
    sha256: String,
    encoding: String,
}

#[derive(Clone, Deserialize)]
struct Layer {
    id: String,
    role: String,
}

#[derive(Clone, Copy)]
pub enum Selection {
    Viewport([[f64; 2]; 2]),
    NationwideCoarse,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Section {
    #[serde(default)]
    z: u32,
    x: u32,
    y: u32,
    offset: u64,
    size_bytes: u64,
    sha256: String,
    #[serde(alias = "sqliteSizeBytes")]
    uncompressed_size_bytes: Option<u64>,
    #[serde(alias = "sqliteSha256")]
    uncompressed_sha256: Option<String>,
}

#[derive(Clone, Deserialize)]
struct SectionGroup {
    z: u32,
    levels: Vec<u32>,
    encoding: Option<String>,
    sections: Vec<Section>,
}

fn decode_section_hash(encoded: &str) -> Result<String> {
    if encoded.len() == 64 && encoded.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Ok(encoded.to_owned());
    }
    ensure!(encoded.len() == 43, "区画の SHA-256 の長さが不正です");
    let bytes = URL_SAFE_NO_PAD.decode(encoded)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl Index {
    fn expand_section_groups(&mut self) -> Result<()> {
        let version = self.data_schema_version.unwrap_or(self.schema_version);
        let Some(groups) = self.section_groups.take() else {
            ensure!(
                version < 3
                    && self
                        .sections
                        .iter()
                        .all(|section| section.uncompressed_sha256.is_none()
                            && section.uncompressed_size_bytes.is_none()),
                "圧縮した区画にはグループと圧縮方式が必要です"
            );
            return Ok(());
        };
        ensure!(self.sections.is_empty(), "範囲索引の区画表が重複しています");
        for group in groups {
            let gzip = match group.encoding.as_deref() {
                Some("gzip") => true,
                None | Some("raw" | "sqlite") => false,
                _ => anyhow::bail!("区画グループの圧縮方式が不正です"),
            };
            ensure!(
                matches!(group.z, 5 | 9)
                    && !group.levels.is_empty()
                    && group.levels.windows(2).all(|pair| pair[0] < pair[1])
                    && group.levels.iter().all(|&z| if group.z == 5 {
                        (5..=8).contains(&z)
                    } else {
                        (9..=13).contains(&z)
                    })
                    && !group.sections.is_empty(),
                "範囲索引の区画グループが不正です"
            );
            for mut section in group.sections {
                ensure!(
                    section.z == 0,
                    "区画にグループとは別の z が指定されています"
                );
                section.z = group.z;
                section.sha256 = decode_section_hash(&section.sha256)?;
                match (&mut section.uncompressed_sha256, section.uncompressed_size_bytes) {
                    (Some(hash), Some(size)) if gzip && size > 0 && size < u64::MAX => {
                        *hash = decode_section_hash(hash)?;
                    }
                    (None, None) if !gzip => {}
                    _ => anyhow::bail!("区画の展開後のサイズまたは SHA-256 が不正です"),
                }
                self.sections.push(section);
            }
        }
        // 取得済み区画の識別と隣接バイト範囲の結合にはアーカイブ内の順序を使う。
        self.sections.sort_unstable_by_key(|section| section.offset);
        Ok(())
    }
}

#[derive(Clone)]
enum Location {
    File(PathBuf),
    Url(Url),
}

#[derive(Clone)]
pub struct Source {
    index: Index,
    location: Location,
    pub key: String,
    pub label: String,
    pub kind: &'static str,
    size: u64,
}

pub fn clear_cache(root: &Path) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match fs::remove_dir_all(root) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            // 閉じたレイヤーのワーカーが SQLite を手放すのを待つ。
            Err(error)
                if std::time::Instant::now() < deadline
                    && (error.kind() == std::io::ErrorKind::PermissionDenied
                        || error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                        || cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("キャッシュを削除できません: {}", root.display()));
            }
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn recognizes(path: &Path) -> bool {
    let name = path.to_string_lossy();
    name.ends_with(".range.bin")
        || name.ends_with(".range.manifest.json")
        || (path.extension().is_some_and(|extension| extension == "bin")
            && File::open(path)
                .ok()
                .and_then(|mut file| footer(&mut file).ok().flatten())
                .is_some())
}

fn footer(file: &mut File) -> Result<Option<(u64, u32)>> {
    if file.metadata()?.len() < 16 {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-16))?;
    let mut bytes = [0; 16];
    file.read_exact(&mut bytes)?;
    let version = match &bytes[8..] {
        magic if magic == FOOTER => 1,
        b"YMRANGE2" => 2,
        b"YMRANGE3" => 3,
        _ => return Ok(None),
    };
    Ok(Some((
        u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        version,
    )))
}

fn parse_gzip_index(bytes: &[u8]) -> Result<Index> {
    let mut json = Vec::new();
    GzDecoder::new(bytes)
        .take(DECODED_INDEX_LIMIT + 1)
        .read_to_end(&mut json)?;
    ensure!(
        json.len() as u64 <= DECODED_INDEX_LIMIT,
        "展開した範囲索引が大きすぎます"
    );
    serde_json::from_slice(&json).context("内蔵索引を読めません")
}

fn fetch_range(
    client: &Client,
    url: &Url,
    start: u64,
    end: u64,
    size: u64,
) -> Result<reqwest::blocking::Response> {
    let response = client
        .get(url.clone())
        .timeout(Duration::from_secs(300))
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::RANGE, format!("bytes={start}-{end}"))
        .send()?;
    let expected = format!("bytes {start}-{end}/{size}");
    ensure!(
        response.status() == StatusCode::PARTIAL_CONTENT
            && response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                == Some(expected.as_str()),
        "配布先が指定した範囲を返しませんでした"
    );
    Ok(response)
}

impl IndexLocator {
    fn load(&self, url: &Url, size: u64, cache: Option<&Path>) -> Result<Index> {
        ensure!(
            self.encoding == "gzip"
                && (1..=INDEX_LIMIT).contains(&self.size_bytes)
                && self
                    .offset
                    .checked_add(self.size_bytes)
                    .and_then(|end| end.checked_add(16))
                    == Some(size)
                && self.sha256.len() == 64
                && self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "manifest の範囲索引の位置または形式が不正です"
        );
        let path = cache.map(|root| {
            root.join("indexes")
                .join(format!("{}.json.gz", self.sha256.to_ascii_lowercase()))
        });
        let decode = |bytes: &[u8]| {
            ensure!(
                bytes.len() as u64 == self.size_bytes
                    && sha256(bytes).eq_ignore_ascii_case(&self.sha256),
                "範囲索引の SHA-256 またはサイズが一致しません"
            );
            parse_gzip_index(bytes)
        };
        if let Some(path) = &path
            && let Ok(file) = File::open(path)
        {
            let mut bytes = Vec::new();
            if file
                .take(self.size_bytes + 1)
                .read_to_end(&mut bytes)
                .is_ok()
                && let Ok(index) = decode(&bytes)
            {
                return Ok(index);
            }
        }

        let client = crate::map::client()?;
        let mut bytes = Vec::with_capacity(self.size_bytes as usize);
        fetch_range(
            &client,
            url,
            self.offset,
            self.offset + self.size_bytes - 1,
            size,
        )?
        .take(self.size_bytes + 1)
        .read_to_end(&mut bytes)?;
        let index = decode(&bytes)?;
        if let Some(path) = path {
            let dir = path.parent().context("範囲索引の保存先が不正です")?;
            fs::create_dir_all(dir)?;
            let mut temp = NamedTempFile::new_in(dir)?;
            temp.write_all(&bytes)?;
            temp.persist(path)?;
        }
        Ok(index)
    }
}

impl Section {
    fn zone(&self) -> Zone {
        Zone {
            z: self.z,
            x: self.x,
            y: self.y,
            bytes: self.uncompressed_size_bytes.unwrap_or(self.size_bytes),
        }
    }

    fn cache_hash(&self) -> &str {
        self.uncompressed_sha256.as_deref().unwrap_or(&self.sha256)
    }

    fn unpack(&self, stored: NamedTempFile, cache: &Path) -> Result<NamedTempFile> {
        let (Some(size), Some(expected)) = (self.uncompressed_size_bytes, &self.uncompressed_sha256) else {
            return Ok(stored);
        };
        let mut decoder = GzDecoder::new(stored.reopen()?).take(size + 1);
        let mut sqlite = NamedTempFile::new_in(cache)?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 65536];
        let mut written = 0;
        loop {
            let count = decoder.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
            sqlite.write_all(&buffer[..count])?;
            written += count as u64;
        }
        ensure!(
            written == size && format!("{:x}", digest.finalize()) == *expected,
            "展開した区画 SQLite のサイズまたは SHA-256 が違います"
        );
        Ok(sqlite)
    }

    fn cache_path(&self, cache: &Path) -> PathBuf {
        cache.join(format!(
            "{}.sqlite3",
            self.cache_hash().to_ascii_lowercase()
        ))
    }
    fn matches(&self, selection: Selection) -> bool {
        match selection {
            Selection::Viewport(bounds) => self.intersects(bounds),
            Selection::NationwideCoarse => self.z == 5,
        }
    }

    fn intersects(&self, [[west, north], [east, south]]: [[f64; 2]; 2]) -> bool {
        let scale = 2f64.powi(self.z as i32);
        let x = f64::from(self.x);
        let y = f64::from(self.y);
        x < east * scale && x + 1. > west * scale && y < south * scale && y + 1. > north * scale
    }
}

impl Source {
    pub fn open(path: PathBuf) -> Result<Self> {
        let cache = eframe::storage_dir(crate::APP_ID).map(|root| root.join("range-data"));
        Self::open_cached(path, cache.as_deref())
    }

    fn open_cached(path: PathBuf, cache: Option<&Path>) -> Result<Self> {
        let label = path
            .file_name()
            .context("ファイル名がありません")?
            .to_string_lossy()
            .into_owned();
        let mut file = File::open(&path)?;
        let length = file.metadata()?.len();
        let embedded = footer(&mut file)?;
        let local = embedded.is_some();
        ensure!(
            local || !label.ends_with(".range.bin"),
            "アーカイブに内蔵索引がありません"
        );
        let (mut index, mut index_start) = if let Some((size, version)) = embedded {
            ensure!(
                size <= INDEX_LIMIT && size <= length - 16,
                "内蔵索引のサイズが不正です"
            );
            let start = length - 16 - size;
            file.seek(SeekFrom::Start(start))?;
            let mut bytes = vec![0; size as usize];
            file.read_exact(&mut bytes)?;
            // 旧試作版にも YMRANGE1 がある。gzip の識別子で内蔵索引を見分ける。
            let index = if bytes.starts_with(&[0x1f, 0x8b]) {
                parse_gzip_index(&bytes)?
            } else {
                serde_json::from_slice(&bytes)?
            };
            ensure!(
                index.schema_version == version,
                "アーカイブと内蔵索引の版が一致しません"
            );
            (index, Some(start))
        } else {
            ensure!(length <= INDEX_LIMIT, "範囲索引が大きすぎます");
            file.rewind()?;
            let mut bytes = Vec::new();
            file.take(INDEX_LIMIT + 1).read_to_end(&mut bytes)?;
            (
                serde_json::from_slice::<Index>(&bytes).context("範囲配布の索引を読めません")?,
                None,
            )
        };
        let data_format = match (index.schema_format.as_str(), index.schema_version) {
            ("yamamuki-manifest", 6)
                if !local && matches!(index.data_schema_version, Some(1..=3)) =>
            {
                index.data_schema_format.as_deref()
            }
            ("yamamuki-terrain-range" | "yamamuki-surface-range", 1..=3)
                if local || index.schema_version == 1 =>
            {
                Some(index.schema_format.as_str())
            }
            _ => None,
        };
        let kind = match data_format {
            Some("yamamuki-terrain-range") => "terrain",
            Some("yamamuki-surface-range") => "surface",
            _ => anyhow::bail!("未対応の範囲配布形式です"),
        };
        let (location, size) = if local {
            (Location::File(path), length)
        } else {
            let url = Url::parse(&index.download_url)?;
            ensure!(
                matches!(url.scheme(), "https" | "http") && url.host().is_some(),
                "配布 URL が不正です"
            );
            (
                Location::Url(url),
                index
                    .size_bytes
                    .context("アーカイブのサイズが索引にありません")?,
            )
        };
        if let Location::Url(url) = &location {
            if let Some(locator) = index.range_index.take() {
                ensure!(
                    index.schema_format == "yamamuki-manifest"
                        && index.sections.is_empty()
                        && index.section_groups.is_none(),
                    "manifest に区画表が重複しています"
                );
                let archive_index = locator.load(url, size, cache)?;
                ensure!(
                    Some(archive_index.schema_format.as_str())
                        == index.data_schema_format.as_deref()
                        && Some(archive_index.schema_version) == index.data_schema_version
                        && archive_index.dataset_id == index.dataset_id
                        && archive_index.version == index.version,
                    "manifest と内蔵索引のデータセットまたは版が一致しません"
                );
                index.layers = archive_index.layers.or(index.layers);
                index.section_groups = archive_index.section_groups;
                index_start = Some(locator.offset);
            } else {
                ensure!(
                    !matches!(index.data_schema_version, Some(2 | 3)),
                    "manifest に範囲索引の位置がありません"
                );
            }
        }
        index.expand_section_groups()?;
        ensure!(!index.sections.is_empty(), "範囲索引に区画がありません");
        let mut end = 0;
        let mut coordinates = BTreeSet::new();
        let mut hash = Sha256::new();
        hash.update(kind);
        hash.update(index.dataset_id.as_bytes());
        hash.update(index.version.as_bytes());
        for s in &index.sections {
            ensure!(
                matches!(s.z, 5 | 9)
                    && s.x < 1 << s.z
                    && s.y < 1 << s.z
                    && coordinates.insert((s.z, s.x, s.y))
                    && s.offset == end
                    && s.size_bytes > 0
                    && s.sha256.len() == 64
                    && s.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "範囲索引の区画が不正です"
            );
            end = s
                .offset
                .checked_add(s.size_bytes)
                .context("区画のサイズが不正です")?;
            ensure!(end <= size, "区画がアーカイブの外にあります");
            hash.update(s.z.to_le_bytes());
            hash.update(s.x.to_le_bytes());
            hash.update(s.y.to_le_bytes());
            hash.update(s.cache_hash().as_bytes());
        }
        ensure!(
            index_start.is_none_or(|value| value == end),
            "区画と内蔵索引の位置が一致しません"
        );
        Ok(Self {
            index,
            location,
            key: format!("{:x}", hash.finalize()),
            label,
            kind,
            size,
        })
    }

    pub fn title(&self) -> &str {
        self.index
            .title
            .as_deref()
            .unwrap_or(&self.index.dataset_id)
    }

    pub fn info_button(&self, ui: &mut eframe::egui::Ui, layer: Option<&str>) {
        ui.menu_button("i", |ui| {
            ui.strong(layer.unwrap_or_else(|| self.title()));
            ui.label(format!("データ版 {}", self.index.version));
            ui.add(
                eframe::egui::Label::new(&self.label)
                    .wrap()
                    .selectable(true),
            );
            if layer.is_none() {
                let coarse = self
                    .index
                    .sections
                    .iter()
                    .filter(|section| section.z == 5)
                    .count();
                ui.label(format!(
                    "粗い区画 {} 件 · 詳細区画 {} 件",
                    coarse,
                    self.index.sections.len() - coarse
                ));
                ui.label(format!(
                    "配布サイズ {:.2} MiB",
                    self.size as f64 / 1_048_576.
                ));
                if let Some(layers) = self.layer_names() {
                    ui.label(layers.join("、"));
                }
            } else {
                ui.label("レベル別の収録情報は区画を取得すると確認できます。");
            }
        })
        .response
        .on_hover_text("範囲配布の情報");
    }

    pub fn layer_names(&self) -> Option<Vec<&str>> {
        if self.kind == "terrain" {
            return Some(vec!["地形"]);
        }
        if let Some(layers) = &self.index.layers {
            return Some(
                layers
                    .iter()
                    .filter_map(|layer| crate::surface::layer_name(&layer.id, &layer.role))
                    .collect(),
            );
        }
        // 索引にレイヤーの項目がなかった全国 ESA WorldCover 試作版。
        if self.index.dataset_id == "esa-worldcover-japan"
            && self.index.version == "20261206T015225Z"
        {
            return Some(vec!["森林", "陰影", "水域"]);
        }
        None
    }

    pub fn needs_download(
        &self,
        selection: Selection,
        activity: &crate::range_progress::Activity,
    ) -> bool {
        self.index.sections.iter().any(|section| {
            section.matches(selection) && !activity.has_zone(&self.key, section.zone())
        })
    }

    pub fn has_coarse_sections(&self) -> bool {
        self.index.sections.iter().any(|section| section.z == 5)
    }

    fn cached_sections(&self, cache: &Path) -> Vec<&Section> {
        self.index
            .sections
            .iter()
            .filter(|section| section.cache_path(cache).is_file())
            .collect()
    }

    fn view_path(cache: &Path, sections: &[&Section]) -> Option<PathBuf> {
        match sections {
            [] => return None,
            [section] => return Some(section.cache_path(cache)),
            _ => {}
        }
        let key = sha256(
            sections
                .iter()
                .flat_map(|s| s.cache_hash().bytes())
                .collect::<Vec<_>>()
                .as_slice(),
        );
        Some(cache.join(format!("view-partial-{key}.sqlite3")))
    }

    fn surface_view(&self, cache: &Path, sections: &[&Section]) -> Result<Option<PathBuf>> {
        if sections.is_empty() {
            return Ok(None);
        }
        let key = sha256(
            &sections
                .iter()
                .flat_map(|s| s.cache_hash().bytes())
                .collect::<Vec<_>>(),
        );
        let path = cache.join(format!("view-{key}.range-surface.json"));
        if !path.is_file() {
            let index = crate::surface::ShardIndex {
                dataset_id: self.index.dataset_id.clone(),
                version: self.index.version.clone(),
                sections: sections
                    .iter()
                    .map(|s| crate::surface::ShardSection {
                        z: s.z,
                        x: s.x,
                        y: s.y,
                        sha256: s.sha256.to_ascii_lowercase(),
                    })
                    .collect(),
            };
            let mut temp = NamedTempFile::new_in(cache)?;
            serde_json::to_writer(&mut temp, &index)?;
            if let Err(error) = temp.persist_noclobber(&path)
                && error.error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        Ok(Some(path))
    }

    pub fn cached_view(&self, root: &Path) -> Result<Option<PathBuf>> {
        let cache = root.join(&self.key);
        let sections = self.cached_sections(&cache);
        if self.kind == "surface" {
            return self.surface_view(&cache, &sections);
        }
        Ok(Self::view_path(&cache, &sections).filter(|path| path.is_file()))
    }

    pub fn inventory(&self, root: &Path) -> Event {
        let cache = root.join(&self.key);
        let zones = self
            .index
            .sections
            .iter()
            .filter(|section| section.cache_path(&cache).is_file())
            .map(Section::zone)
            .collect();
        Event::Inventory {
            key: self.key.clone(),
            label: self.label.clone(),
            zones,
        }
    }

    #[cfg(test)]
    pub fn acquire(
        &self,
        client: &Client,
        root: &Path,
        selection: Selection,
    ) -> Result<Option<PathBuf>> {
        self.acquire_reporting(client, root, selection, |_| {})
    }

    pub fn acquire_reporting(
        &self,
        client: &Client,
        root: &Path,
        selection: Selection,
        mut report: impl FnMut(Event),
    ) -> Result<Option<PathBuf>> {
        let selected: Vec<_> = self
            .index
            .sections
            .iter()
            .filter(|s| s.matches(selection))
            .collect();
        if selected.is_empty() {
            return Ok(None);
        }
        let cache = root.join(&self.key);
        fs::create_dir_all(&cache)?;
        let shard_path = |s: &Section| s.cache_path(&cache);
        let mut groups: Vec<Vec<&Section>> = Vec::new();
        let mut reused = 0;
        for s in &selected {
            if shard_path(s).is_file() {
                reused += 1;
                continue;
            }
            if let Some(group) = groups.last_mut()
                && group
                    .last()
                    .is_some_and(|previous| previous.offset + previous.size_bytes == s.offset)
            {
                group.push(s);
            } else {
                groups.push(vec![s]);
            }
        }
        if reused > 0 {
            report(Event::Message(format!(
                "{} · キャッシュを再利用 · {reused} 区画",
                self.label
            )));
        }
        let (location, file, remote) = match &self.location {
            Location::File(path) => (
                path.display().to_string(),
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                false,
            ),
            Location::Url(url) => (
                url.to_string(),
                url.path_segments()
                    .and_then(|segments| segments.last())
                    .unwrap_or(&self.label)
                    .to_owned(),
                true,
            ),
        };
        for group in groups {
            let start = group[0].offset;
            let last = group.last().unwrap();
            let end = last.offset + last.size_bytes - 1;
            report(Event::Started(Transfer {
                file: file.clone(),
                location: location.clone(),
                start,
                end,
                sections: group.iter().map(|s| (s.z, s.x, s.y)).collect(),
                remote,
            }));
            let mut received = 0;
            let mut last_progress = std::time::Instant::now();
            let mut reader: Box<dyn Read> = match &self.location {
                Location::File(path) => {
                    let mut file = File::open(path)?;
                    file.seek(SeekFrom::Start(start))?;
                    Box::new(file.take(end - start + 1))
                }
                Location::Url(url) => {
                    let response = fetch_range(client, url, start, end, self.size)?;
                    Box::new(response)
                }
            };
            for section in group {
                let mut temp = NamedTempFile::new_in(&cache)?;
                let mut remaining = section.size_bytes;
                let mut hash = Sha256::new();
                let mut buffer = [0u8; 65536];
                while remaining > 0 {
                    let n = remaining.min(buffer.len() as u64) as usize;
                    reader.read_exact(&mut buffer[..n])?;
                    hash.update(&buffer[..n]);
                    temp.write_all(&buffer[..n])?;
                    remaining -= n as u64;
                    received += n as u64;
                    if last_progress.elapsed() >= Duration::from_millis(100) {
                        report(Event::Received(received));
                        last_progress = std::time::Instant::now();
                    }
                }
                ensure!(
                    format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&section.sha256),
                    "取得した区画の SHA-256 が違います"
                );
                let file = shard_path(section);
                if !file.exists() {
                    section.unpack(temp, &cache)?.persist_noclobber(file)?;
                    report(Event::Stored {
                        key: self.key.clone(),
                        label: self.label.clone(),
                        zone: section.zone(),
                        remote,
                    });
                }
                report(Event::Received(received));
            }
            report(Event::Finished);
        }
        // 今回の範囲だけを取得し、表示にはこれまで保存した全区画を使う。
        let cached = self.cached_sections(&cache);
        if self.kind == "surface" {
            return self.surface_view(&cache, &cached);
        }
        let Some(path) = Self::view_path(&cache, &cached) else {
            return Ok(None);
        };
        if !path.is_file() {
            let temp = NamedTempFile::new_in(&cache)?;
            let mut target = Connection::open(temp.path())?;
            db::initialize(&target)?;
            let tx = target.transaction()?;
            let tables = ["datasets", "terrain_levels", "terrain_tiles"];
            let mut dataset_key = None;
            for s in cached {
                let shard = db::open(&shard_path(s))?;
                let datasets = db::datasets(&shard)?;
                ensure!(
                    datasets.len() == 1
                        && datasets[0].id == self.index.dataset_id
                        && datasets[0].kind == self.kind
                        && datasets[0].data_version == self.index.version
                        && dataset_key.is_none_or(|key| key == datasets[0].key),
                    "区画 SQLite のデータセットが範囲索引と一致しません"
                );
                dataset_key = Some(datasets[0].key);
                for table in tables {
                    let mut read = shard.prepare(&format!("SELECT * FROM {table}"))?;
                    let count = read.column_count();
                    let binds = vec!["?"; count].join(",");
                    let mut write =
                        tx.prepare(&format!("INSERT OR IGNORE INTO {table} VALUES({binds})"))?;
                    let mut rows = read.query([])?;
                    while let Some(row) = rows.next()? {
                        let values = (0..count)
                            .map(|i| row.get::<_, Value>(i))
                            .collect::<Result<Vec<_>, _>>()?;
                        write.execute(params_from_iter(values))?;
                    }
                }
            }
            let key = dataset_key.context("表示できる区画がありません")?;
            db::recompute_terrain_coverage(&tx, key)?;
            tx.commit()?;
            target.close().map_err(|(_, error)| error)?;
            temp.persist_noclobber(&path)?;
        }
        Ok(Some(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };

    #[test]
    fn local_surface_keeps_disjoint_downloads_displayable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut archive = Vec::new();
        let mut sections = Vec::new();
        for (z, x, y, red) in [
            (8u32, 225u32, 100u32, 40u8),
            (9, 450, 200, 200),
            (9, 454, 200, 220),
        ] {
            let path = dir.path().join(format!("{z}-{x}.sqlite3"));
            let conn = Connection::open(&path)?;
            db::initialize(&conn)?;
            conn.execute_batch(
                "INSERT INTO datasets VALUES(1,'surface-fixture','surface','地表','1',1,'{}');
                 INSERT INTO surface_layers VALUES(1,1,'rgb','rgb',0,'[]','{}');",
            )?;
            conn.execute("INSERT INTO surface_levels VALUES(1,1,?1,'level',1)", [z])?;
            let mut png = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                1,
                1,
                image::Rgb([red, 0, 0]),
            ))
            .write_to(&mut png, image::ImageFormat::Png)?;
            conn.execute(
                "INSERT INTO surface_tiles VALUES(1,1,?1,?2,?3,1,?4)",
                yamamuki_data_sqlite::rusqlite::params![z, x, y, png.get_ref()],
            )?;
            let band = if z < 9 { 5 } else { 9 };
            drop(conn);
            let data = fs::read(path)?;
            sections.push(serde_json::json!({
                "z":band, "x":x>>(z-band), "y":y>>(z-band), "offset":archive.len(),
                "sizeBytes":data.len(), "sha256":sha256(&data)
            }));
            archive.extend(data);
        }
        let mut manifest = serde_json::json!({
            "schemaFormat":"yamamuki-surface-range", "schemaVersion":1,
            "datasetId":"surface-fixture", "version":"1", "title":"テスト地表",
            "layers":[{"id":"rgb","role":"rgb"}],
            "downloadUrl":"https://example.invalid/archive.range.bin", "sections":sections
        });
        let index = serde_json::to_vec(&manifest)?;
        archive.extend(&index);
        archive.extend((index.len() as u64).to_le_bytes());
        archive.extend(FOOTER);
        let path = dir.path().join("surface.range.bin");
        manifest["sizeBytes"] = archive.len().into();
        manifest["schemaFormat"] = "yamamuki-manifest".into();
        manifest["schemaVersion"] = 6.into();
        manifest["dataSchemaFormat"] = "yamamuki-surface-range".into();
        manifest["dataSchemaVersion"] = 1.into();
        manifest["name"] = manifest.as_object_mut().unwrap().remove("title").unwrap();
        let manifest_path = dir.path().join("surface.range.manifest.json");
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
        let remote = Source::open(manifest_path)?;
        assert_eq!(remote.title(), "テスト地表");
        assert_eq!(remote.layer_names(), Some(vec!["rgb"]));
        let mut compact = manifest.clone();
        compact["surface_layers"] = compact.as_object_mut().unwrap().remove("layers").unwrap();
        let sections = compact.as_object_mut().unwrap().remove("sections").unwrap();
        let groups: Vec<_> = sections.as_array().unwrap().iter().rev().map(|section| {
            let start = section["offset"].as_u64().unwrap() as usize;
            let size = section["sizeBytes"].as_u64().unwrap() as usize;
            serde_json::json!({
                "z": section["z"],
                "levels": [if section["z"] == 5 { 8 } else { 9 }],
                "sections": [{
                    "x": section["x"], "y": section["y"], "offset": start,
                    "sizeBytes": size, "sha256": sha256(&archive[start..start + size]),
                }],
            })
        }).collect();
        compact["rangeSectionGroups"] = groups.into();
        let compact_path = dir.path().join("surface-compact.range.manifest.json");
        fs::write(&compact_path, serde_json::to_vec(&compact)?)?;
        let compact_source = Source::open(compact_path.clone())?;
        assert_eq!(compact_source.key, remote.key);
        assert_eq!(compact_source.layer_names(), remote.layer_names());
        let mut previous = compact.clone();
        previous["sectionGroups"] = previous
            .as_object_mut()
            .unwrap()
            .remove("rangeSectionGroups")
            .unwrap();
        fs::write(&compact_path, serde_json::to_vec(&previous)?)?;
        assert_eq!(Source::open(compact_path.clone())?.key, remote.key);
        compact["rangeSectionGroups"][0]["sections"][0]["sha256"] = "too-short".into();
        fs::write(&compact_path, serde_json::to_vec(&compact)?)?;
        assert!(Source::open(compact_path).is_err());
        fs::write(&path, archive)?;
        let source = Source::open(path)?;
        assert_eq!(source.title(), remote.title());
        assert_eq!(source.layer_names(), remote.layer_names());
        let cache = dir.path().join("cache");
        let client = Client::new();
        assert!(source.cached_view(&cache)?.is_none());
        let render = |path: &Path, x| {
            crate::surface::render_test_range_tile(path, crate::map::Tile { z: 9, x, y: 200 })
                .map(|pixel| pixel.map(|color| color.r()))
        };
        let bounds = |x| {
            [
                [f64::from(x) / 512., 200. / 512.],
                [f64::from(x + 1) / 512., 201. / 512.],
            ]
        };
        let mut activity = crate::range_progress::Activity::default();
        assert!(source.needs_download(Selection::Viewport(bounds(450)), &activity));
        assert!(!source.needs_download(Selection::Viewport(bounds(0)), &activity));
        assert!(source.needs_download(Selection::NationwideCoarse, &activity));
        let coarse = source
            .acquire(&client, &cache, Selection::NationwideCoarse)?
            .unwrap();
        assert_eq!(render(&coarse, 450)?, Some(40));
        activity.update(source.inventory(&cache));
        assert!(!source.needs_download(Selection::NationwideCoarse, &activity));
        let first = source
            .acquire(&client, &cache, Selection::Viewport(bounds(450)))?
            .unwrap();
        assert_eq!(render(&first, 450)?, Some(200));
        assert_eq!(render(&first, 451)?, Some(40));
        activity.update(source.inventory(&cache));
        assert!(!source.needs_download(Selection::Viewport(bounds(450)), &activity));
        assert!(source.needs_download(Selection::Viewport(bounds(454)), &activity));
        assert_eq!(remote.cached_view(&cache)?.as_ref(), Some(&first));
        let combined = source
            .acquire(&client, &cache, Selection::Viewport(bounds(454)))?
            .unwrap();
        assert_eq!(render(&combined, 450)?, Some(200));
        assert_eq!(render(&combined, 451)?, Some(40));
        assert_eq!(render(&combined, 454)?, Some(220));
        assert_eq!(
            fs::read_dir(cache.join(&source.key))?
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "sqlite3"))
                .count(),
            3
        );
        assert_eq!(remote.cached_view(&cache)?.as_ref(), Some(&combined));
        assert_eq!(
            compact_source.cached_view(&cache)?.as_ref(),
            Some(&combined)
        );
        assert_eq!(
            source.acquire(&client, &cache, Selection::Viewport(bounds(450)))?,
            Some(combined)
        );
        Ok(())
    }

    #[test]
    fn fetches_gzip_index_once_and_reopens_it_from_cache() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sqlite = b"sample section";
        let mut payload = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
        payload.write_all(sqlite)?;
        let payload = payload.finish()?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let index = serde_json::json!({
            "schemaFormat": "yamamuki-terrain-range",
            "schemaVersion": 1,
            "datasetId": "gzip-fixture",
            "version": "1",
            "downloadUrl": format!("http://{}/archive", listener.local_addr()?),
            "rangeSectionGroups": [{
                "z": 5, "levels": [8], "encoding": "gzip", "sections": [{
                    "x": 28, "y": 12, "offset": 0, "sizeBytes": payload.len(),
                    "sha256": sha256(&payload),
                    "uncompressedSizeBytes": sqlite.len(),
                    "uncompressedSha256": sha256(sqlite)
                }]
            }]
        });
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        serde_json::to_writer(&mut encoder, &index)?;
        let compressed = encoder.finish()?;
        let index_start = payload.len();
        let index_end = index_start + compressed.len() - 1;
        let archive_size = index_end + 17;
        let manifest = serde_json::json!({
            "schemaFormat": "yamamuki-manifest", "schemaVersion": 6,
            "dataSchemaFormat": "yamamuki-terrain-range", "dataSchemaVersion": 1,
            "name": "テスト地表", "datasetId": "gzip-fixture", "version": "1",
            "downloadUrl": index["downloadUrl"], "sizeBytes": archive_size,
            "rangeIndex": {"encoding": "gzip", "offset": index_start,
                "sizeBytes": compressed.len(), "sha256": sha256(&compressed)}
        });
        let local = dir.path().join("sample.range.bin");
        let mut archive = payload;
        archive.extend_from_slice(&compressed);
        archive.extend((compressed.len() as u64).to_le_bytes());
        archive.extend(FOOTER);
        fs::write(&local, archive)?;
        let local = Source::open_cached(local, None)?;
        let path = dir.path().join("sample.range.manifest.json");
        fs::write(&path, serde_json::to_vec(&manifest)?)?;

        let server = std::thread::spawn(move || -> Result<()> {
            let (mut socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains(&format!("range: bytes={index_start}-{index_end}"))
            );
            write!(
                socket,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {index_start}-{index_end}/{archive_size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                compressed.len()
            )?;
            socket.write_all(&compressed)?;
            Ok(())
        });
        let remote = Source::open_cached(path.clone(), Some(dir.path()))?;
        server.join().unwrap()?;
        assert_eq!(remote.key, local.key);
        assert!(remote.has_coarse_sections());
        let view = local
            .acquire(&Client::new(), dir.path(), Selection::NationwideCoarse)?
            .unwrap();
        assert_eq!(fs::read(&view)?, sqlite);
        assert_eq!(remote.cached_view(dir.path())?, Some(view));
        // サーバーが終了したあともキャッシュだけで同じ索引を開ける。
        assert_eq!(Source::open_cached(path, Some(dir.path()))?.key, remote.key);
        Ok(())
    }

    #[test]
    fn standalone_archive_and_manifest_load_same_sections() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut archive = Vec::new();
        let mut sections = Vec::new();
        for (band, z_min, z_max) in [(5, 6, 8), (9, 9, 13)] {
            let path = dir.path().join(format!("z{band}.sqlite3"));
            let mut conn = Connection::open(&path)?;
            db::initialize(&conn)?;
            yamamuki_terrain::fixture::create(&mut conn)?;
            conn.execute(
                "DELETE FROM terrain_tiles WHERE level_key NOT BETWEEN ?1 AND ?2",
                [z_min, z_max],
            )?;
            conn.execute(
                "DELETE FROM terrain_levels WHERE z NOT BETWEEN ?1 AND ?2",
                [z_min, z_max],
            )?;
            let (z, x, y): (u32, u32, u32) = conn.query_row(
                "SELECT level_key,x,y FROM terrain_tiles ORDER BY level_key LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            drop(conn);
            let data = fs::read(path)?;
            sections.push(serde_json::json!({
                "z":band,"x":x>>(z-band),"y":y>>(z-band),
                "offset":archive.len(),"sizeBytes":data.len(),"sha256":sha256(&data)
            }));
            archive.extend(data);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let mut index = serde_json::json!({
            "schemaFormat":"yamamuki-terrain-range","schemaVersion":1,
            "datasetId":"terrain-fixture","version":"20000101T000000Z",
            "downloadUrl":format!("http://{}/archive",listener.local_addr()?),
            "sections":sections,
        });
        let embedded = serde_json::to_vec(&index)?;
        let data_bytes = archive.len();
        archive.extend(&embedded);
        archive.extend((embedded.len() as u64).to_le_bytes());
        archive.extend(FOOTER);

        let local = dir.path().join("alone.bin");
        fs::write(&local, &archive)?;
        let crate::OpenedFile::Range(local) = crate::read_file(local)? else {
            panic!("範囲アーカイブとして開けません")
        };
        let bounds = [[0., 0.], [1., 1.]];
        let client = Client::builder().no_proxy().build()?;
        let ctx = eframe::egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, client.clone(), None);
        let center = viewer.view.center;
        let zoom = viewer.view.zoom;
        let (send, receive) = std::sync::mpsc::channel();
        assert!(
            send.send(Ok(crate::OpenedFile::Range(local.clone())))
                .is_ok()
        );
        viewer.loading = Some((dir.path().join("alone.bin"), receive));
        viewer.loading_from_drop = true;
        viewer.poll_file(&ctx, None);
        assert_eq!(viewer.range_sources.len(), 1);
        assert_eq!(
            viewer.coarse_download_prompt.as_deref(),
            Some(local.key.as_str())
        );
        assert!(!viewer.loading_from_drop);
        assert!(viewer.range_job.is_none());
        assert!(viewer.range_queue.is_empty());
        assert!(viewer.range_displayed.is_empty());
        assert_eq!(viewer.view.center, center);
        assert_eq!(viewer.view.zoom, zoom);
        assert!(viewer.range_source_enabled(&local));
        viewer.range_enabled.insert(local.key.clone(), false);
        assert!(!viewer.range_source_enabled(&local));
        viewer.start_range_download(&ctx, vec![local.clone()], Selection::NationwideCoarse);
        assert!(viewer.range_job.is_none());
        let cache = dir.path().join("local");
        let coarse = local
            .acquire(&client, &cache, Selection::NationwideCoarse)?
            .context("全国の粗い区画がありません")?;

        assert_eq!(
            yamamuki_terrain::sqlite::Database::open(&coarse)?.validate_all()?,
            3
        );
        assert!(
            !cache
                .join(&local.key)
                .join(format!("{}.sqlite3", local.index.sections[1].sha256))
                .exists()
        );
        let merged = local
            .acquire(&client, &cache, Selection::Viewport(bounds))?
            .context("表示用ファイルがありません")?;
        assert_eq!(
            yamamuki_terrain::sqlite::Database::open(&merged)?.validate_all()?,
            8
        );

        viewer
            .range_displayed
            .insert(local.key.clone(), merged.clone());
        viewer.clear_range_cache(&ctx, cache.clone());
        let clear = viewer
            .range_clear_job
            .take()
            .context("消去が開始されていません")?;
        clear.recv_timeout(Duration::from_secs(5))??;
        assert!(!cache.exists());
        assert!(dir.path().join("alone.bin").exists());
        assert_eq!(viewer.range_sources.len(), 1);
        assert!(viewer.range_displayed.is_empty());
        clear_cache(&cache)?;

        index["sizeBytes"] = archive.len().into();
        let remote = dir.path().join("remote.range.manifest.json");
        fs::write(&remote, serde_json::to_vec(&index)?)?;
        let crate::OpenedFile::Range(remote) = crate::read_file(remote)? else {
            panic!("範囲索引として開けません")
        };
        assert_eq!(local.key, remote.key);
        viewer.coarse_download_prompt = None;
        let (send, receive) = std::sync::mpsc::channel();
        assert!(
            send.send(Ok(crate::OpenedFile::Range(remote.clone())))
                .is_ok()
        );
        viewer.loading = Some((dir.path().join("remote.range.manifest.json"), receive));
        viewer.loading_from_drop = true;
        viewer.poll_file(&ctx, None);
        assert_eq!(
            viewer.coarse_download_prompt.as_deref(),
            Some(remote.key.as_str())
        );
        assert!(viewer.range_job.is_none());
        let server = std::thread::spawn(move || -> Result<()> {
            let (mut socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&socket);
            let mut header = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                    break;
                }
                header.push_str(&line);
            }
            let end = data_bytes - 1;
            ensure!(
                header
                    .to_ascii_lowercase()
                    .contains(&format!("range: bytes=0-{end}"))
            );
            write!(
                socket,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/{}\r\nContent-Length: {data_bytes}\r\nConnection: close\r\n\r\n",
                archive.len()
            )?;
            socket.write_all(&archive[..data_bytes])?;
            Ok(())
        });
        let cache = dir.path().join("remote");
        let mut events = Vec::new();
        let merged = remote
            .acquire_reporting(&client, &cache, Selection::Viewport(bounds), |event| {
                events.push(event)
            })?
            .context("表示用ファイルがありません")?;
        assert!(matches!(events.first(), Some(Event::Started(transfer))
            if transfer.remote && transfer.start == 0 && transfer.end + 1 == data_bytes as u64 && transfer.sections.len() == 2));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::Stored { .. }))
                .count(),
            2
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Received(n) if *n == data_bytes as u64))
        );
        assert!(matches!(events.last(), Some(Event::Finished)));
        server.join().unwrap()?;
        assert_eq!(
            yamamuki_terrain::sqlite::Database::open(&merged)?.validate_all()?,
            8
        );
        assert_eq!(
            remote.acquire(&client, &cache, Selection::Viewport(bounds))?,
            Some(merged.clone())
        );
        let (send, receive) = std::sync::mpsc::channel();
        viewer.range_job = Some(receive);
        viewer.close_range_source(&remote.key);
        assert!(viewer.range_sources.is_empty());
        assert!(viewer.coarse_download_prompt.is_none());
        assert!(viewer.range_enabled.is_empty());
        assert!(merged.is_file());
        send.send(Ok(vec![(remote.key.clone(), merged.clone())]))
            .unwrap();
        viewer.poll_range_download(&ctx);
        assert!(viewer.range_queue.is_empty());
        assert!(viewer.loading.is_none());
        Ok(())
    }
}
