//! Where rules point (ADR 0008 items 5–6): provider-neutral selectors, raw-body paths,
//! and the one place that maps selectors onto a provider's request body.
//!
//! A selector names regions of the body. A region is a subtree, given by its path from
//! the root; a value is in a region when the region's path is a prefix of the value's.
//! Paths are lists of object keys and array indices as strings, as in a JSON Pointer.
//! Embedded JSON parsed in tool results (ADR 0008 item 11) adds no path segment, so a
//! path into it continues from the string that held it.

use serde_json::Value;

/// A location in Retake's normalized model (ADR 0008 item 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    System,
    UserMessages,
    AssistantMessages,
    ToolResults,
    ToolCallArgs,
    ToolDefinitions,
}

impl Region {
    pub const ALL: [Region; 6] = [
        Region::System,
        Region::UserMessages,
        Region::AssistantMessages,
        Region::ToolResults,
        Region::ToolCallArgs,
        Region::ToolDefinitions,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Region::System => "system",
            Region::UserMessages => "user_messages",
            Region::AssistantMessages => "assistant_messages",
            Region::ToolResults => "tool_results",
            Region::ToolCallArgs => "tool_call_args",
            Region::ToolDefinitions => "tool_definitions",
        }
    }
}

/// One segment of a raw path: a key or index, or `*` for any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seg {
    Any,
    Exact(String),
}

/// A raw-body path (ADR 0008 item 6): a JSON Pointer (RFC 6901) where a segment `*`
/// stands for any key or index, e.g. `/metadata/user_id` or `/messages/*/content`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPath {
    pub text: String,
    pub segs: Vec<Seg>,
}

impl RawPath {
    pub fn parse(text: &str) -> anyhow::Result<RawPath> {
        anyhow::ensure!(
            text.starts_with('/'),
            "{text:?} is not a selector ({}, all) or a raw path starting with `/`",
            Region::ALL.map(Region::name).join(", ")
        );
        let segs = text[1..]
            .split('/')
            .map(|s| match s {
                "*" => Seg::Any,
                s => Seg::Exact(s.replace("~1", "/").replace("~0", "~")),
            })
            .collect();
        Ok(RawPath {
            text: text.to_owned(),
            segs,
        })
    }

    /// Whether this path names `path` itself.
    pub fn names(&self, path: &[String]) -> bool {
        self.segs.len() == path.len() && self.is_prefix_of(path)
    }

    /// Whether `path` is this path or inside it.
    pub fn is_prefix_of(&self, path: &[String]) -> bool {
        self.segs.len() <= path.len()
            && self.segs.iter().zip(path).all(|(s, p)| match s {
                Seg::Any => true,
                Seg::Exact(e) => e == p,
            })
    }
}

/// What a rule selects (ADR 0008 items 5–6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// The whole body: `all`.
    All,
    Region(Region),
    Raw(RawPath),
}

impl Selector {
    pub fn parse(text: &str) -> anyhow::Result<Selector> {
        if text == "all" {
            return Ok(Selector::All);
        }
        if let Some(r) = Region::ALL.into_iter().find(|r| r.name() == text) {
            return Ok(Selector::Region(r));
        }
        RawPath::parse(text).map(Selector::Raw)
    }

    pub fn text(&self) -> &str {
        match self {
            Selector::All => "all",
            Selector::Region(r) => r.name(),
            Selector::Raw(p) => &p.text,
        }
    }

    /// Whether the value at `path` is selected, given the body's `regions`.
    pub fn covers(&self, path: &[String], regions: &Regions) -> bool {
        match self {
            Selector::All => true,
            Selector::Region(r) => regions.contains(*r, path),
            Selector::Raw(p) => p.is_prefix_of(path),
        }
    }
}

/// The regions of one request body: (region, root path) pairs.
#[derive(Debug, Clone, Default)]
pub struct Regions(Vec<(Region, Vec<String>)>);

impl Regions {
    /// Regions of an Anthropic Messages API body. Other providers add their own mapping
    /// here.
    ///
    /// - `system`: the `system` field (a string or text blocks).
    /// - `user_messages` / `assistant_messages`: `content` of messages with that role,
    ///   when it is a string, else each content block except `tool_result` (user) and
    ///   `tool_use` (assistant).
    /// - `tool_results`: the `content` of `tool_result` blocks.
    /// - `tool_call_args`: the `input` of `tool_use` blocks.
    /// - `tool_definitions`: the `tools` array.
    pub fn anthropic(body: &Value) -> Regions {
        let mut out = Vec::new();
        let at = |segs: &[&str]| segs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        if body.get("system").is_some() {
            out.push((Region::System, at(&["system"])));
        }
        if body.get("tools").is_some() {
            out.push((Region::ToolDefinitions, at(&["tools"])));
        }
        let messages = body.get("messages").and_then(Value::as_array);
        for (i, m) in messages.into_iter().flatten().enumerate() {
            let i = i.to_string();
            let (text_region, special, special_field, special_region) =
                match m.get("role").and_then(Value::as_str) {
                    Some("user") => (
                        Region::UserMessages,
                        "tool_result",
                        "content",
                        Region::ToolResults,
                    ),
                    Some("assistant") => (
                        Region::AssistantMessages,
                        "tool_use",
                        "input",
                        Region::ToolCallArgs,
                    ),
                    _ => continue,
                };
            match m.get("content") {
                Some(Value::Array(blocks)) => {
                    for (j, b) in blocks.iter().enumerate() {
                        let j = j.to_string();
                        if b.get("type").and_then(Value::as_str) == Some(special) {
                            out.push((
                                special_region,
                                at(&["messages", &i, "content", &j, special_field]),
                            ));
                        } else {
                            out.push((text_region, at(&["messages", &i, "content", &j])));
                        }
                    }
                }
                Some(_) => out.push((text_region, at(&["messages", &i, "content"]))),
                None => {}
            }
        }
        Regions(out)
    }

    /// Whether `path` is inside a region of kind `region`.
    pub fn contains(&self, region: Region, path: &[String]) -> bool {
        self.0
            .iter()
            .any(|(r, root)| *r == region && path.starts_with(root))
    }

    /// Whether `path` is exactly the root of a region of kind `region`.
    pub fn is_root(&self, region: Region, path: &[String]) -> bool {
        self.0.iter().any(|(r, root)| *r == region && path == root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(s: &str) -> Vec<String> {
        s.split('/').skip(1).map(str::to_owned).collect()
    }

    #[test]
    fn anthropic_regions() {
        let body = json!({
            "system": [{"type": "text", "text": "s"}],
            "tools": [{"name": "t"}],
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "a"},
                    {"type": "tool_use", "id": "x", "name": "t", "input": {"q": 1}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "x", "content": "r"},
                    {"type": "text", "text": "u"}
                ]}
            ]
        });
        let r = Regions::anthropic(&body);
        let sel = |s: &str, path: &str| Selector::parse(s).unwrap().covers(&p(path), &r);
        assert!(sel("system", "/system/0/text"));
        assert!(sel("user_messages", "/messages/0/content"));
        assert!(sel("user_messages", "/messages/2/content/1/text"));
        assert!(!sel("user_messages", "/messages/2/content/0/content"));
        assert!(sel("tool_results", "/messages/2/content/0/content"));
        assert!(!sel("tool_results", "/messages/2/content/0/tool_use_id"));
        assert!(sel("assistant_messages", "/messages/1/content/0/text"));
        assert!(sel("tool_call_args", "/messages/1/content/1/input/q"));
        assert!(!sel("assistant_messages", "/messages/1/content/1/input/q"));
        assert!(sel("tool_definitions", "/tools/0/name"));
        assert!(sel("all", "/model"));
        assert!(sel("/messages/*/content", "/messages/2/content/1/text"));
        assert!(!sel("/messages/*/role", "/messages/2/content"));
        assert!(Selector::parse("users").is_err());
    }

    #[test]
    fn raw_path_escapes() {
        let r = RawPath::parse("/a~1b/~0c").unwrap();
        assert!(r.names(&["a/b".into(), "~c".into()]));
    }
}
