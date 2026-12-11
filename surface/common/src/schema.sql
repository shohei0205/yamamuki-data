PRAGMA application_id = 1498235970;
PRAGMA user_version = 1;

CREATE TABLE datasets (
    dataset_key INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE CHECK(typeof(id) = 'text' AND length(id) > 0),
    kind TEXT NOT NULL CHECK(typeof(kind) = 'text' AND kind IN ('surface', 'terrain', 'points')),
    title TEXT NOT NULL CHECK(typeof(title) = 'text' AND length(title) > 0),
    data_version TEXT NOT NULL CHECK(typeof(data_version) = 'text' AND length(data_version) > 0),
    format_version INTEGER NOT NULL CHECK(typeof(format_version) = 'integer' AND format_version > 0),
    metadata_json TEXT NOT NULL CHECK(typeof(metadata_json) = 'text')
);

CREATE TABLE surface_layers (
    dataset_key INTEGER NOT NULL REFERENCES datasets CHECK(typeof(dataset_key) = 'integer'),
    layer_key INTEGER NOT NULL CHECK(typeof(layer_key) = 'integer'),
    id TEXT NOT NULL CHECK(typeof(id) = 'text'),
    role TEXT NOT NULL CHECK(typeof(role) = 'text' AND role IN ('rgb', 'mask', 'hillshade', 'coverage', 'elevation')),
    draw_order INTEGER NOT NULL CHECK(typeof(draw_order) = 'integer'),
    source_names_json TEXT NOT NULL CHECK(typeof(source_names_json) = 'text'),
    settings_json TEXT NOT NULL CHECK(typeof(settings_json) = 'text'),
    PRIMARY KEY(dataset_key, layer_key),
    UNIQUE(dataset_key, id)
) WITHOUT ROWID;

CREATE TABLE surface_levels (
    dataset_key INTEGER NOT NULL CHECK(typeof(dataset_key) = 'integer'),
    layer_key INTEGER NOT NULL CHECK(typeof(layer_key) = 'integer'),
    z INTEGER NOT NULL CHECK(typeof(z) = 'integer' AND z BETWEEN 0 AND 30),
    lod TEXT NOT NULL CHECK(typeof(lod) = 'text'),
    tile_pixels INTEGER NOT NULL CHECK(typeof(tile_pixels) = 'integer' AND tile_pixels BETWEEN 1 AND 4096),
    PRIMARY KEY(dataset_key, layer_key, z),
    UNIQUE(dataset_key, layer_key, lod),
    FOREIGN KEY(dataset_key, layer_key) REFERENCES surface_layers
) WITHOUT ROWID;

CREATE TABLE surface_tiles (
    dataset_key INTEGER NOT NULL CHECK(typeof(dataset_key) = 'integer'),
    layer_key INTEGER NOT NULL CHECK(typeof(layer_key) = 'integer'),
    z INTEGER NOT NULL CHECK(typeof(z) = 'integer'),
    x INTEGER NOT NULL CHECK(typeof(x) = 'integer' AND x >= 0 AND x < (1 << z)),
    y INTEGER NOT NULL CHECK(typeof(y) = 'integer' AND y >= 0 AND y < (1 << z)),
    encoding INTEGER NOT NULL CHECK(typeof(encoding) = 'integer' AND encoding IN (1, 2, 3)),
    payload BLOB NOT NULL CHECK(typeof(payload) = 'blob' AND length(payload) > 0),
    PRIMARY KEY(dataset_key, layer_key, z, x, y),
    FOREIGN KEY(dataset_key, layer_key, z) REFERENCES surface_levels
) WITHOUT ROWID;

CREATE TABLE terrain_levels (
    dataset_key INTEGER NOT NULL REFERENCES datasets CHECK(typeof(dataset_key) = 'integer'),
    level_key INTEGER NOT NULL CHECK(typeof(level_key) = 'integer'),
    z INTEGER NOT NULL CHECK(typeof(z) = 'integer' AND z BETWEEN 0 AND 30),
    settings_json TEXT NOT NULL CHECK(typeof(settings_json) = 'text'),
    PRIMARY KEY(dataset_key, level_key),
    UNIQUE(dataset_key, z)
) WITHOUT ROWID;

CREATE TABLE terrain_tiles (
    dataset_key INTEGER NOT NULL CHECK(typeof(dataset_key) = 'integer'),
    level_key INTEGER NOT NULL CHECK(typeof(level_key) = 'integer'),
    x INTEGER NOT NULL CHECK(typeof(x) = 'integer' AND x >= 0),
    y INTEGER NOT NULL CHECK(typeof(y) = 'integer' AND y >= 0),
    encoding TEXT NOT NULL CHECK(typeof(encoding) = 'text' AND length(encoding) > 0),
    payload BLOB NOT NULL CHECK(typeof(payload) = 'blob' AND length(payload) > 0),
    PRIMARY KEY(dataset_key, level_key, x, y),
    FOREIGN KEY(dataset_key, level_key) REFERENCES terrain_levels
) WITHOUT ROWID;

CREATE TABLE point_records (
    dataset_key INTEGER NOT NULL REFERENCES datasets CHECK(typeof(dataset_key) = 'integer'),
    ordinal INTEGER NOT NULL CHECK(typeof(ordinal) = 'integer' AND ordinal >= 0),
    point_id TEXT NOT NULL CHECK(typeof(point_id) = 'text' AND length(point_id) > 0),
    payload_json TEXT NOT NULL CHECK(typeof(payload_json) = 'text'),
    PRIMARY KEY(dataset_key, ordinal),
    UNIQUE(dataset_key, point_id)
) WITHOUT ROWID;
