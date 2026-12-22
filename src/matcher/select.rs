//! Where rules point (ADR 0008 items 5–6): provider-neutral selectors, raw-body paths,
//! and the regions a provider's request body maps onto ([`crate::provider`]).
//!
//! A selector names regions of the body. A region is a subtree, given by its path from
//! the root; a value is in a region when the region's path is a prefix of the value's.
//! Paths are lists of object keys and array indices as strings, as in a JSON Pointer.
//! Embedded JSON parsed in tool results (ADR 0008 item 11) adds no path segment, so a
//! path into it continues from the string that held it.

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
    /// Regions from (region, root path) pairs; each provider builds them from its own
    /// request body ([`crate::provider::ProviderSpec::regions`]).
    pub fn new(roots: Vec<(Region, Vec<String>)>) -> Regions {
        Regions(roots)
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

    #[test]
    fn unknown_selectors_are_rejected() {
        assert!(Selector::parse("users").is_err());
    }

    #[test]
    fn raw_path_escapes() {
        let r = RawPath::parse("/a~1b/~0c").unwrap();
        assert!(r.names(&["a/b".into(), "~c".into()]));
    }
}
