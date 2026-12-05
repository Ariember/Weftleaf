//! JSON Canvas v1.0 data model, parser, serializer, and geometry helpers.
//!
//! Conforms to the open JSON Canvas specification (<https://jsoncanvas.org/spec/1.0/>)
//! popularized by Obsidian Canvas, ensuring `.canvas` files created in Weftleaf are
//! 100% interoperable with Obsidian and other JSON Canvas tools while preserving
//! any unknown extension fields on round-trip.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use crate::error::{CoreError, ErrorCode};
use crate::file_preview::extension_lower;

/// Default root-level filename when creating a blank canvas in a vault.
pub const CANVAS_DEFAULT_FILENAME: &str = "未命名.canvas";

/// Hard upper bound on nodes/edges accepted from an external `.canvas` file to keep
/// rendering and memory predictable.
pub const MAX_CANVAS_NODES: usize = 4_000;
pub const MAX_CANVAS_EDGES: usize = 8_000;

/// Returns `true` when `path` refers to a JSON Canvas file (`.canvas`).
pub fn is_canvas_path(path: &str) -> bool {
    matches!(extension_lower(path).as_deref(), Some("canvas"))
}

/// Strips a `.canvas` suffix (case-insensitive) for clean tab and tree labels.
pub fn strip_canvas_ext(name: &str) -> &str {
    name.strip_suffix(".canvas")
        .or_else(|| name.strip_suffix(".CANVAS"))
        .or_else(|| {
            if name.len() > 7 && name[name.len() - 7..].eq_ignore_ascii_case(".canvas") {
                Some(&name[..name.len() - 7])
            } else {
                None
            }
        })
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name)
}

/// Generates an Obsidian-compatible 16-character lowercase hex identifier.
pub fn generate_canvas_id() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    raw[..16].to_string()
}

/// Standard JSON Canvas 1.0 preset color codes (`"1"` through `"6"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanvasColorPreset {
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
    Purple,
}

impl CanvasColorPreset {
    pub const ALL: &'static [Self] = &[
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Cyan,
        Self::Purple,
    ];

    pub const fn as_code(self) -> &'static str {
        match self {
            Self::Red => "1",
            Self::Orange => "2",
            Self::Yellow => "3",
            Self::Green => "4",
            Self::Cyan => "5",
            Self::Purple => "6",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim() {
            "1" => Some(Self::Red),
            "2" => Some(Self::Orange),
            "3" => Some(Self::Yellow),
            "4" => Some(Self::Green),
            "5" => Some(Self::Cyan),
            "6" => Some(Self::Purple),
            _ => None,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Red => "赤红",
            Self::Orange => "暖橙",
            Self::Yellow => "明黄",
            Self::Green => "青绿",
            Self::Cyan => "湖青",
            Self::Purple => "绛紫",
        }
    }
}

/// Side of a node where an edge attaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl EdgeSide {
    pub const ALL: [Self; 4] = [Self::Top, Self::Right, Self::Bottom, Self::Left];

    /// Outward unit normal vector `(nx, ny)` in canvas coordinates (+X right, +Y down).
    pub const fn normal(self) -> (f64, f64) {
        match self {
            Self::Top => (0.0, -1.0),
            Self::Right => (1.0, 0.0),
            Self::Bottom => (0.0, 1.0),
            Self::Left => (-1.0, 0.0),
        }
    }
}

/// Shape drawn at the start or end of a canvas edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeEnd {
    None,
    Arrow,
}

/// How an optional group background image is scaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupBackgroundStyle {
    Cover,
    Ratio,
    Repeat,
}

/// Discriminated node payload defined by JSON Canvas 1.0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum CanvasNodeKind {
    Text {
        #[serde(default)]
        text: String,
    },
    File {
        file: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subpath: Option<String>,
    },
    Link {
        url: String,
    },
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<String>,
        #[serde(
            default,
            rename = "backgroundStyle",
            skip_serializing_if = "Option::is_none"
        )]
        background_style: Option<GroupBackgroundStyle>,
    },
}

/// A single node (text card, vault file card, web link card, or group frame) on a canvas.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasNode {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub color: Option<String>,
    pub kind: CanvasNodeKind,
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn round_coord(val: f64) -> i64 {
    if val.is_finite() {
        val.round().clamp(-10_000_000.0, 10_000_000.0) as i64
    } else {
        0
    }
}

impl Serialize for CanvasNode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        match &self.kind {
            CanvasNodeKind::Text { .. } => map.serialize_entry("type", "text")?,
            CanvasNodeKind::File { .. } => map.serialize_entry("type", "file")?,
            CanvasNodeKind::Link { .. } => map.serialize_entry("type", "link")?,
            CanvasNodeKind::Group { .. } => map.serialize_entry("type", "group")?,
        }
        map.serialize_entry("x", &round_coord(self.x))?;
        map.serialize_entry("y", &round_coord(self.y))?;
        map.serialize_entry("width", &round_coord(self.width))?;
        map.serialize_entry("height", &round_coord(self.height))?;
        if let Some(color) = &self.color {
            map.serialize_entry("color", color)?;
        }
        match &self.kind {
            CanvasNodeKind::Text { text } => {
                map.serialize_entry("text", text)?;
            }
            CanvasNodeKind::File { file, subpath } => {
                map.serialize_entry("file", file)?;
                if let Some(subpath) = subpath {
                    map.serialize_entry("subpath", subpath)?;
                }
            }
            CanvasNodeKind::Link { url } => {
                map.serialize_entry("url", url)?;
            }
            CanvasNodeKind::Group {
                label,
                background,
                background_style,
            } => {
                if let Some(label) = label {
                    map.serialize_entry("label", label)?;
                }
                if let Some(background) = background {
                    map.serialize_entry("background", background)?;
                }
                if let Some(style) = background_style {
                    map.serialize_entry("backgroundStyle", style)?;
                }
            }
        }
        for (k, v) in &self.extra {
            if !matches!(
                k.as_str(),
                "id" | "type"
                    | "x"
                    | "y"
                    | "width"
                    | "height"
                    | "color"
                    | "text"
                    | "file"
                    | "subpath"
                    | "url"
                    | "label"
                    | "background"
                    | "backgroundStyle"
            ) {
                map.serialize_entry(k, v)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for CanvasNode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        let mut obj = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;

        let take_str = |map: &mut serde_json::Map<String, serde_json::Value>, key: &str| {
            map.remove(key).and_then(|v| v.as_str().map(str::to_string))
        };
        let take_num = |map: &mut serde_json::Map<String, serde_json::Value>, key: &str| {
            map.remove(key)
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
        };

        let id = take_str(&mut obj, "id").ok_or_else(|| D::Error::missing_field("id"))?;
        let node_type =
            take_str(&mut obj, "type").ok_or_else(|| D::Error::missing_field("type"))?;
        let x = take_num(&mut obj, "x").ok_or_else(|| D::Error::missing_field("x"))?;
        let y = take_num(&mut obj, "y").ok_or_else(|| D::Error::missing_field("y"))?;
        let width = take_num(&mut obj, "width").ok_or_else(|| D::Error::missing_field("width"))?;
        let height =
            take_num(&mut obj, "height").ok_or_else(|| D::Error::missing_field("height"))?;
        let color = take_str(&mut obj, "color");

        let kind = match node_type.as_str() {
            "text" => CanvasNodeKind::Text {
                text: take_str(&mut obj, "text").unwrap_or_default(),
            },
            "file" => CanvasNodeKind::File {
                file: take_str(&mut obj, "file").ok_or_else(|| D::Error::missing_field("file"))?,
                subpath: take_str(&mut obj, "subpath"),
            },
            "link" => CanvasNodeKind::Link {
                url: take_str(&mut obj, "url").ok_or_else(|| D::Error::missing_field("url"))?,
            },
            "group" => {
                let label = take_str(&mut obj, "label");
                let background = take_str(&mut obj, "background");
                let background_style = match obj.remove("backgroundStyle") {
                    Some(v) => Some(serde_json::from_value(v).map_err(D::Error::custom)?),
                    None => None,
                };
                CanvasNodeKind::Group {
                    label,
                    background,
                    background_style,
                }
            }
            other => {
                return Err(D::Error::unknown_variant(
                    other,
                    &["text", "file", "link", "group"],
                ));
            }
        };

        let extra: BTreeMap<String, serde_json::Value> = obj.into_iter().collect();

        Ok(Self {
            id,
            x,
            y,
            width,
            height,
            color,
            kind,
            extra,
        })
    }
}

impl CanvasNode {
    pub fn new_text(x: f64, y: f64, width: f64, height: f64, text: impl Into<String>) -> Self {
        Self {
            id: generate_canvas_id(),
            x: x.round(),
            y: y.round(),
            width: width.round().max(120.0),
            height: height.round().max(60.0),
            color: None,
            kind: CanvasNodeKind::Text { text: text.into() },
            extra: BTreeMap::new(),
        }
    }

    pub fn new_file(
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        file: impl Into<String>,
        subpath: Option<String>,
    ) -> Self {
        Self {
            id: generate_canvas_id(),
            x: x.round(),
            y: y.round(),
            width: width.round().max(160.0),
            height: height.round().max(90.0),
            color: None,
            kind: CanvasNodeKind::File {
                file: file.into(),
                subpath,
            },
            extra: BTreeMap::new(),
        }
    }

    pub fn new_link(x: f64, y: f64, width: f64, height: f64, url: impl Into<String>) -> Self {
        Self {
            id: generate_canvas_id(),
            x: x.round(),
            y: y.round(),
            width: width.round().max(180.0),
            height: height.round().max(80.0),
            color: None,
            kind: CanvasNodeKind::Link { url: url.into() },
            extra: BTreeMap::new(),
        }
    }

    pub fn new_group(x: f64, y: f64, width: f64, height: f64, label: impl Into<String>) -> Self {
        Self {
            id: generate_canvas_id(),
            x: x.round(),
            y: y.round(),
            width: width.round().max(200.0),
            height: height.round().max(120.0),
            color: None,
            kind: CanvasNodeKind::Group {
                label: Some(label.into()),
                background: None,
                background_style: None,
            },
            extra: BTreeMap::new(),
        }
    }

    pub fn is_group(&self) -> bool {
        matches!(self.kind, CanvasNodeKind::Group { .. })
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    pub fn anchor_point(&self, side: EdgeSide) -> (f64, f64) {
        match side {
            EdgeSide::Top => (self.x + self.width * 0.5, self.y),
            EdgeSide::Right => (self.x + self.width, self.y + self.height * 0.5),
            EdgeSide::Bottom => (self.x + self.width * 0.5, self.y + self.height),
            EdgeSide::Left => (self.x, self.y + self.height * 0.5),
        }
    }

    pub fn contains_point(&self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    /// Returns `true` if `other`'s center lies within `self`'s bounds (Obsidian group drag rule).
    pub fn visually_contains(&self, other: &CanvasNode) -> bool {
        if self.id == other.id {
            return false;
        }
        let (cx, cy) = other.center();
        self.contains_point(cx, cy)
            && other.width <= self.width + 24.0
            && other.height <= self.height + 24.0
    }

    pub fn intersects_rect(&self, rx: f64, ry: f64, rw: f64, rh: f64) -> bool {
        self.x < rx + rw
            && self.x + self.width > rx
            && self.y < ry + rh
            && self.y + self.height > ry
    }

    /// Minimum allowed dimensions when resizing this node.
    pub fn min_size(&self) -> (f64, f64) {
        match self.kind {
            CanvasNodeKind::Group { .. } => (180.0, 120.0),
            CanvasNodeKind::Text { .. } => (120.0, 56.0),
            CanvasNodeKind::File { .. } => (160.0, 88.0),
            CanvasNodeKind::Link { .. } => (160.0, 72.0),
        }
    }
}

/// Directed (or undirected) connection between two nodes on a canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasEdge {
    pub id: String,
    #[serde(rename = "fromNode")]
    pub from_node: String,
    #[serde(default, rename = "fromSide", skip_serializing_if = "Option::is_none")]
    pub from_side: Option<EdgeSide>,
    #[serde(default, rename = "fromEnd", skip_serializing_if = "Option::is_none")]
    pub from_end: Option<EdgeEnd>,
    #[serde(rename = "toNode")]
    pub to_node: String,
    #[serde(default, rename = "toSide", skip_serializing_if = "Option::is_none")]
    pub to_side: Option<EdgeSide>,
    #[serde(default, rename = "toEnd", skip_serializing_if = "Option::is_none")]
    pub to_end: Option<EdgeEnd>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl CanvasEdge {
    pub fn new(
        from_node: impl Into<String>,
        from_side: EdgeSide,
        to_node: impl Into<String>,
        to_side: EdgeSide,
    ) -> Self {
        Self {
            id: generate_canvas_id(),
            from_node: from_node.into(),
            from_side: Some(from_side),
            from_end: None,
            to_node: to_node.into(),
            to_side: Some(to_side),
            to_end: Some(EdgeEnd::Arrow),
            color: None,
            label: None,
            extra: BTreeMap::new(),
        }
    }

    /// Effective start marker per JSON Canvas 1.0 (defaults to `None`).
    pub fn effective_from_end(&self) -> EdgeEnd {
        self.from_end.unwrap_or(EdgeEnd::None)
    }

    /// Effective end marker per JSON Canvas 1.0 (defaults to `Arrow`).
    pub fn effective_to_end(&self) -> EdgeEnd {
        self.to_end.unwrap_or(EdgeEnd::Arrow)
    }
}

/// Root JSON Canvas 1.0 document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CanvasDocument {
    #[serde(default)]
    pub nodes: Vec<CanvasNode>,
    #[serde(default)]
    pub edges: Vec<CanvasEdge>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl CanvasDocument {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Canonical empty JSON Canvas payload for newly created blank `.canvas` files.
    pub fn empty_json() -> String {
        "{\n  \"nodes\": [],\n  \"edges\": []\n}\n".to_string()
    }

    /// Parses a JSON Canvas 1.0 document from UTF-8 text.
    /// Empty or whitespace-only files are treated as an empty blank canvas.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::empty());
        }
        let mut doc: Self = serde_json::from_str(trimmed).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法解析 .canvas JSON 文件: {err}"),
            )
        })?;
        if doc.nodes.len() > MAX_CANVAS_NODES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "白板节点数量 ({}) 超过安全上限 ({MAX_CANVAS_NODES})",
                    doc.nodes.len()
                ),
            ));
        }
        if doc.edges.len() > MAX_CANVAS_EDGES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "白板连线数量 ({}) 超过安全上限 ({MAX_CANVAS_EDGES})",
                    doc.edges.len()
                ),
            ));
        }
        // Normalize malformed non-positive dimensions so rendering stays safe.
        for node in &mut doc.nodes {
            let (min_w, min_h) = node.min_size();
            if node.width < min_w {
                node.width = min_w;
            }
            if node.height < min_h {
                node.height = min_h;
            }
        }
        Ok(doc)
    }

    /// Serializes this canvas as cleanly indented JSON Canvas 1.0 with a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String, CoreError> {
        let mut out = serde_json::to_string_pretty(self).map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("序列化 .canvas 文档失败: {err}"),
            )
        })?;
        out.push('\n');
        Ok(out)
    }

    pub fn node(&self, id: &str) -> Option<&CanvasNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: &str) -> Option<&mut CanvasNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn edge(&self, id: &str) -> Option<&CanvasEdge> {
        self.edges.iter().find(|e| e.id == id)
    }

    pub fn edge_mut(&mut self, id: &str) -> Option<&mut CanvasEdge> {
        self.edges.iter_mut().find(|e| e.id == id)
    }

    /// Resolves `(from_side, to_side)` for an edge, automatically choosing the closest
    /// facing sides if either side was omitted in the `.canvas` file.
    pub fn resolve_edge_sides(&self, edge: &CanvasEdge) -> Option<(EdgeSide, EdgeSide)> {
        let from = self.node(&edge.from_node)?;
        let to = self.node(&edge.to_node)?;
        let (fx, fy) = from.center();
        let (tx, ty) = to.center();
        let dx = tx - fx;
        let dy = ty - fy;
        let (auto_from, auto_to) = if dx.abs() >= dy.abs() {
            if dx >= 0.0 {
                (EdgeSide::Right, EdgeSide::Left)
            } else {
                (EdgeSide::Left, EdgeSide::Right)
            }
        } else if dy >= 0.0 {
            (EdgeSide::Bottom, EdgeSide::Top)
        } else {
            (EdgeSide::Top, EdgeSide::Bottom)
        };
        Some((
            edge.from_side.unwrap_or(auto_from),
            edge.to_side.unwrap_or(auto_to),
        ))
    }

    /// Computes bounding box `(min_x, min_y, max_x, max_y)` of all nodes.
    pub fn content_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let first = self.nodes.first()?;
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x + first.width;
        let mut max_y = first.y + first.height;
        for n in &self.nodes[1..] {
            min_x = min_x.min(n.x);
            min_y = min_y.min(n.y);
            max_x = max_x.max(n.x + n.width);
            max_y = max_y.max(n.y + n.height);
        }
        Some((min_x, min_y, max_x, max_y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_whitespace_parse_as_blank_canvas() {
        assert_eq!(CanvasDocument::parse("").unwrap(), CanvasDocument::empty());
        assert_eq!(
            CanvasDocument::parse("   \n\t ").unwrap(),
            CanvasDocument::empty()
        );
        let empty = CanvasDocument::parse(&CanvasDocument::empty_json()).unwrap();
        assert!(empty.nodes.is_empty());
        assert!(empty.edges.is_empty());
    }

    #[test]
    fn round_trips_obsidian_json_canvas_v1_with_unknown_fields() {
        let raw = r##"{
  "nodes": [
    {
      "id": "a1b2c3d4e5f60708",
      "type": "group",
      "x": -320,
      "y": -180,
      "width": 640,
      "height": 400,
      "color": "4",
      "label": "架构草图",
      "background": "assets/bg.png",
      "backgroundStyle": "cover"
    },
    {
      "id": "1111222233334444",
      "type": "text",
      "x": -260,
      "y": -100,
      "width": 250,
      "height": 140,
      "color": "#3b82f6",
      "text": "# 想法\n支持 **Markdown** 与中文",
      "customPluginFlag": true
    },
    {
      "id": "5555666677778888",
      "type": "file",
      "x": 40,
      "y": -90,
      "width": 240,
      "height": 180,
      "file": "notes/架构.md",
      "subpath": "#核心设计"
    },
    {
      "id": "9999aaaabbbbcccc",
      "type": "link",
      "x": 40,
      "y": 110,
      "width": 240,
      "height": 84,
      "url": "https://jsoncanvas.org/spec/1.0/"
    }
  ],
  "edges": [
    {
      "id": "eeeeffff00001111",
      "fromNode": "1111222233334444",
      "fromSide": "right",
      "toNode": "5555666677778888",
      "toSide": "left",
      "color": "5",
      "label": "引用"
    }
  ],
  "x-custom": 42
}"##;

        let parsed = CanvasDocument::parse(raw).expect("valid json canvas");
        assert_eq!(parsed.nodes.len(), 4);
        assert_eq!(parsed.edges.len(), 1);
        assert_eq!(parsed.extra.get("x-custom"), Some(&serde_json::json!(42)));
        assert_eq!(
            parsed.nodes[1].extra.get("customPluginFlag"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(parsed.edges[0].effective_from_end(), EdgeEnd::None);
        assert_eq!(parsed.edges[0].effective_to_end(), EdgeEnd::Arrow);

        let serialized = parsed.to_json_pretty().expect("serialize");
        let reparsed = CanvasDocument::parse(&serialized).expect("reparse");
        assert_eq!(parsed, reparsed);
        // Verify integer coordinates in output JSON (spec compliance).
        assert!(serialized.contains("\"x\": -320"));
        assert!(!serialized.contains("-320.0"));
    }

    #[test]
    fn path_helpers_handle_canvas_extension() {
        assert!(is_canvas_path("未命名.canvas"));
        assert!(is_canvas_path("notes/Board.CANVAS"));
        assert!(!is_canvas_path("notes/readme.md"));
        assert!(!is_canvas_path(".canvas"));
        assert_eq!(strip_canvas_ext("未命名.canvas"), "未命名");
        assert_eq!(strip_canvas_ext("Board.Canvas"), "Board");
        assert_eq!(strip_canvas_ext(".canvas"), ".canvas");
    }

    #[test]
    fn resolves_omitted_edge_sides_automatically() {
        let mut doc = CanvasDocument::empty();
        let mut a = CanvasNode::new_text(0.0, 0.0, 200.0, 100.0, "A");
        a.id = "a".into();
        let mut b = CanvasNode::new_text(300.0, 20.0, 200.0, 100.0, "B");
        b.id = "b".into();
        doc.nodes.push(a);
        doc.nodes.push(b);
        let edge = CanvasEdge {
            id: "e1".into(),
            from_node: "a".into(),
            from_side: None,
            from_end: None,
            to_node: "b".into(),
            to_side: None,
            to_end: None,
            color: None,
            label: None,
            extra: BTreeMap::new(),
        };
        assert_eq!(
            doc.resolve_edge_sides(&edge),
            Some((EdgeSide::Right, EdgeSide::Left))
        );
    }

    #[test]
    fn malformed_json_returns_source_unreadable_error() {
        let err = CanvasDocument::parse("{ not valid json").unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceUnreadable);
    }
}
