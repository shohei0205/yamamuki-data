//! 仕様書と共通の順序表を使い、配布 JSON を読みやすく整形する。
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq},
};
use serde_json::Value;
use std::sync::OnceLock;

fn rules() -> &'static Value {
    static RULES: OnceLock<Value> = OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str(include_str!("../../../formats/json-field-order.json"))
            .expect("JSON 項目順の定義")
    })
}
fn context_of(value: &Value) -> &str {
    match value.get("schemaFormat").and_then(Value::as_str) {
        Some("yamamuki-manifest") => return "manifest",
        Some("yamamuki-points") => return "document",
        Some("yamamuki-point-supplements") => return "supplements",
        _ => {}
    }
    if value.get("schemaVersion").is_some() {
        if value.get("manifests").is_some() {
            return "siteCatalog";
        }
        if value.get("entries").is_some() {
            return "history";
        }
        if value.get("datasets").is_some() {
            return "pointCatalog";
        }
    }
    if value.get("coordinates").is_some()
        && matches!(
            value.get("type").and_then(Value::as_str),
            Some(
                "Polygon"
                    | "MultiPolygon"
                    | "Point"
                    | "MultiPoint"
                    | "LineString"
                    | "MultiLineString"
            )
        )
    {
        return "geometry";
    }
    if ["sources", "coverage", "pointCount", "authors"]
        .iter()
        .any(|key| value.get(key).is_some())
    {
        return "metadata";
    }
    ""
}
struct Ordered<'a> {
    value: &'a Value,
    context: &'a str,
}
impl Serialize for Ordered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            Value::Object(object) => {
                let known: Vec<&str> = rules()["orders"][self.context]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let mut keys: Vec<&str> = known
                    .iter()
                    .copied()
                    .filter(|key| object.contains_key(*key))
                    .collect();
                let mut extra: Vec<&str> = object
                    .keys()
                    .map(String::as_str)
                    .filter(|key| !known.contains(key))
                    .collect();
                extra.sort_unstable();
                keys.extend(extra);
                let mut map = serializer.serialize_map(Some(object.len()))?;
                for key in keys {
                    let path = format!("{}.{}", self.context, key);
                    let context = rules()["children"][&path]
                        .as_str()
                        .or_else(|| rules()["children"][format!("{}.*", self.context)].as_str())
                        .unwrap_or("");
                    map.serialize_entry(
                        key,
                        &Ordered {
                            value: &object[key],
                            context,
                        },
                    )?;
                }
                map.end()
            }
            Value::Array(array) => {
                let mut sequence = serializer.serialize_seq(Some(array.len()))?;
                for value in array {
                    sequence.serialize_element(&Ordered {
                        value,
                        context: self.context,
                    })?;
                }
                sequence.end()
            }
            value => value.serialize(serializer),
        }
    }
}
/// 定義済みの項目を仕様書の順に、未知の項目を末尾の辞書順にする。
pub fn pretty_json(value: &Value) -> Result<String, serde_json::Error> {
    let text = serde_json::to_string_pretty(&Ordered {
        value,
        context: context_of(value),
    })?;
    Ok(compact_json_pairs(&text))
}

/// 整形済み JSON の数値2要素の配列を1行にし、数値の表記は保つ。
pub fn compact_json_pairs(json: &str) -> String {
    let lines: Vec<_> = json.lines().collect();
    let mut output = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if i + 3 < lines.len() && lines[i].trim_end().ends_with('[') {
            let first = lines[i + 1].trim().strip_suffix(',');
            let second = lines[i + 2].trim();
            let closing = lines[i + 3].trim();
            if let Some(first) = first {
                if matches!(closing, "]" | "],")
                    && serde_json::from_str::<serde_json::Number>(first).is_ok()
                    && serde_json::from_str::<serde_json::Number>(second).is_ok()
                {
                    output.push(format!("{}{first}, {second}{closing}", lines[i].trim_end()));
                    i += 4;
                    continue;
                }
            }
        }
        output.push(lines[i].to_owned());
        i += 1;
    }
    let mut result = output.join("\n");
    if json.ends_with('\n') {
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_fixture_orders_fields_without_changing_values() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../schemas/testdata/json-field-order.json"
        ))
        .unwrap();
        let actual = pretty_json(&fixture["input"]).unwrap();
        assert_eq!(actual, fixture["expected"].as_str().unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&actual).unwrap(),
            fixture["input"]
        );
    }
    #[test]
    fn numeric_precision_and_quoted_text_are_preserved() {
        let value = serde_json::json!({"values":[[122.34375,23.885837699861998],[-1e-20,2e20],[1,2,3]],"text":"[\n123,\n456\n]"});
        let actual = pretty_json(&value).unwrap();
        assert!(actual.contains("[122.34375, 23.885837699861998]"));
        assert_eq!(serde_json::from_str::<Value>(&actual).unwrap(), value);
    }
}
