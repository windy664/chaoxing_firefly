use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamModel {
    pub id: String,
    pub name: String,
}

impl UpstreamModel {
    /// Stable, URL-safe OpenAI model id derived from the display name.
    pub fn slug(&self) -> String {
        slugify(&self.name)
    }
}

pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "model".to_string()
    } else {
        out
    }
}

/// Pick the upstream model addressed by an OpenAI-style model id.
///
/// Accepted spellings: slug (`deepseek-v4-1-flash`), display name
/// (`DeepSeek V4.1-Flash`), or the raw upstream id.
pub fn resolve<'a>(
    models: &'a [UpstreamModel],
    requested: Option<&str>,
) -> Option<&'a UpstreamModel> {
    let requested = requested.map(str::trim).filter(|s| !s.is_empty());
    let Some(requested) = requested else {
        return models.first();
    };
    let needle = requested.to_ascii_lowercase();
    models
        .iter()
        .find(|m| m.id == requested || m.name.eq_ignore_ascii_case(requested))
        .or_else(|| models.iter().find(|m| m.slug() == needle))
}

pub fn parse_model_list(value: &Value) -> Vec<UpstreamModel> {
    let rows = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get("id").and_then(Value::as_str)?.to_string();
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            Some(UpstreamModel { id, name })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn models() -> Vec<UpstreamModel> {
        vec![
            UpstreamModel {
                id: "id-a".into(),
                name: "Vendor Model 4.1-Flash".into(),
            },
            UpstreamModel {
                id: "id-b".into(),
                name: "Vendor Model 3.8-Flash".into(),
            },
        ]
    }

    #[test]
    fn slug_is_stable_and_safe() {
        assert_eq!(slugify("Vendor Model 4.1-Flash"), "vendor-model-4-1-flash");
        assert_eq!(slugify("  A / B  "), "a-b");
        assert_eq!(slugify("中文名"), "model");
    }

    #[test]
    fn resolves_slug_name_and_id() {
        let list = models();
        assert_eq!(
            resolve(&list, Some("vendor-model-4-1-flash")).unwrap().id,
            "id-a"
        );
        assert_eq!(
            resolve(&list, Some("vendor model 3.8-flash")).unwrap().id,
            "id-b"
        );
        assert_eq!(
            resolve(&list, Some("id-a")).unwrap().name,
            "Vendor Model 4.1-Flash"
        );
        assert!(resolve(&list, Some("nope")).is_none());
        assert_eq!(resolve(&list, None).unwrap().id, "id-a");
    }

    #[test]
    fn parses_wrapped_and_bare_lists() {
        let wrapped = json!({"data": [{"id": "x", "name": "X"}]});
        assert_eq!(parse_model_list(&wrapped).len(), 1);
        let bare = json!([{"id": "y"}]);
        let parsed = parse_model_list(&bare);
        assert_eq!(parsed[0].id, "y");
        assert_eq!(parsed[0].name, "y");
    }
}
