use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Pure-Rust A2UI v1.0 Protocol Engine
/// Processes createSurface, updateComponents, updateDataModel, and deleteSurface messages.
#[derive(Debug, Clone, Default)]
pub struct A2uiEngine {
    pub surfaces: BTreeMap<String, A2uiSurfaceState>,
}

#[derive(Debug, Clone)]
pub struct A2uiSurfaceState {
    pub surface_id: String,
    #[allow(dead_code)]
    pub catalog_id: String,
    pub components: BTreeMap<String, A2uiComponent>,
    pub data_model: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2uiComponent {
    pub id: String,
    pub component: String,
    #[serde(flatten)]
    pub props: BTreeMap<String, Value>,
}

const MAX_A2UI_JSON_BYTES: usize = 256 * 1024;
const MAX_A2UI_MESSAGES: usize = 64;
const MAX_A2UI_SURFACES: usize = 16;
const MAX_A2UI_COMPONENTS: usize = 64;

impl A2uiEngine {
    pub fn process_json(&mut self, json: &str) -> Result<usize, String> {
        if json.len() > MAX_A2UI_JSON_BYTES {
            return Err("A2UI payload too large".to_string());
        }
        let val: Value = serde_json::from_str(json).map_err(|e| format!("Invalid JSON: {e}"))?;
        let list = match val {
            Value::Array(arr) => arr,
            other => vec![other],
        };
        if list.len() > MAX_A2UI_MESSAGES {
            return Err("Too many A2UI messages in batch".to_string());
        }
        let mut staged = self.surfaces.clone();
        let mut count = 0;
        for msg in list {
            Self::process_message_into(&mut staged, &msg)?;
            count += 1;
        }
        self.surfaces = staged;
        Ok(count)
    }

    #[allow(dead_code)]
    pub fn process_message(&mut self, msg: &Value) -> Result<(), String> {
        let mut staged = self.surfaces.clone();
        Self::process_message_into(&mut staged, msg)?;
        self.surfaces = staged;
        Ok(())
    }

    fn process_message_into(
        surfaces: &mut BTreeMap<String, A2uiSurfaceState>,
        msg: &Value,
    ) -> Result<(), String> {
        let verb_count = ["createSurface", "updateComponents", "updateDataModel", "deleteSurface"]
            .iter()
            .filter(|k| msg.get(**k).is_some())
            .count();
        if verb_count != 1 {
            return Err("A2UI message must contain exactly one verb".to_string());
        }
        if let Some(cs) = msg.get("createSurface") {
            let sid = cs
                .get("surfaceId")
                .and_then(|v| v.as_str())
                .ok_or("createSurface missing surfaceId")?;
            if sid == "tv_home" {
                return Err("Reserved surfaceId 'tv_home' cannot be modified".to_string());
            }
            if !surfaces.contains_key(sid) && surfaces.len() >= MAX_A2UI_SURFACES {
                return Err("Surface limit reached".to_string());
            }
            let cid = cs
                .get("catalogId")
                .and_then(|v| v.as_str())
                .unwrap_or("https://astryxtv.local/catalogs/tv-v1.json");
            surfaces.insert(
                sid.to_string(),
                A2uiSurfaceState {
                    surface_id: sid.to_string(),
                    catalog_id: cid.to_string(),
                    components: BTreeMap::new(),
                    data_model: Value::Object(serde_json::Map::new()),
                },
            );
        }
        if let Some(uc) = msg.get("updateComponents") {
            let sid = uc
                .get("surfaceId")
                .and_then(|v| v.as_str())
                .ok_or("updateComponents missing surfaceId")?;
            if sid == "tv_home" {
                return Err("Reserved surfaceId 'tv_home' cannot be modified".to_string());
            }
            let surface = surfaces
                .get_mut(sid)
                .ok_or_else(|| format!("Surface '{sid}' does not exist"))?;
            if let Some(comps) = uc.get("components").and_then(|v| v.as_array()) {
                if comps.len() > MAX_A2UI_COMPONENTS {
                    return Err("Component limit reached".to_string());
                }
                for c in comps {
                    let parsed: A2uiComponent = serde_json::from_value(c.clone())
                        .map_err(|e| format!("Invalid component: {e}"))?;
                    if !surface.components.contains_key(&parsed.id)
                        && surface.components.len() >= MAX_A2UI_COMPONENTS
                    {
                        return Err("Component limit reached".to_string());
                    }
                    surface.components.insert(parsed.id.clone(), parsed);
                }
            }
        }
        if let Some(ud) = msg.get("updateDataModel") {
            let sid = ud
                .get("surfaceId")
                .and_then(|v| v.as_str())
                .ok_or("updateDataModel missing surfaceId")?;
            if sid == "tv_home" {
                return Err("Reserved surfaceId 'tv_home' cannot be modified".to_string());
            }
            let surface = surfaces
                .get_mut(sid)
                .ok_or_else(|| format!("Surface '{sid}' does not exist"))?;
            if let Some(val) = ud.get("value") {
                surface.data_model = val.clone();
            }
        }
        if let Some(ds) = msg.get("deleteSurface") {
            if let Some(sid) = ds.get("surfaceId").and_then(|v| v.as_str()) {
                if sid == "tv_home" {
                    return Err("Reserved surfaceId 'tv_home' cannot be modified".to_string());
                }
                surfaces.remove(sid);
            }
        }
        Ok(())
    }

    pub fn clear_custom(&mut self) {
        self.surfaces.retain(|k, _| k == "tv_home");
    }
}

pub const SAMPLE_A2UI_PAYLOAD: &str = r#"[
  {
    "version": "1.0",
    "createSurface": {
      "surfaceId": "agent_tonight",
      "catalogId": "https://astryxtv.local/catalogs/tv-v1.json"
    }
  },
  {
    "version": "1.0",
    "updateComponents": {
      "surfaceId": "agent_tonight",
      "components": [
        {
          "id": "root",
          "component": "TvShelf",
          "title": "Agent Surface · Tonight on TV",
          "children": ["card_cinema", "card_network"]
        },
        {
          "id": "card_cinema",
          "component": "TvWidgetCard",
          "title": "4K Cinema Mode",
          "value": "2160p Ready",
          "subtitle": "Pure Native Rust OpenGL ES"
        },
        {
          "id": "card_network",
          "component": "TvWidgetCard",
          "title": "A2UI v1.0 Native",
          "value": "Zero WebView",
          "subtitle": "Streamed directly into Rust GPU UI"
        }
      ]
    }
  }
]"#;
