//! Strict case-preserving VML 2.0 (`text/ratatui+vml`) XML parser with XXE/DTD security guards.

use std::collections::BTreeMap;
use std::fmt;

use quick_xml::{Reader, XmlVersion};
use quick_xml::events::{BytesStart, Event};

use crate::types::{
    FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreLifecyclePresentation,
    FyreLifecycleTemplate, FyreLifecycleTemplateKind, FyreNodeId, FyreNodeKind, FyreSubtreeNode,
};

/// Maximum XML element nesting depth permitted by [`LocalVmlParser`].
pub const MAX_VML_NESTING_DEPTH: usize = 512;

/// Error returned when VML markup cannot be parsed securely or cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmlParseError {
    /// Input was empty or contained only whitespace.
    EmptyInput,
    /// Disallowed DTD, external entity, or markup declaration was detected.
    DisallowedDtd {
        /// 1-based line number where the declaration started.
        line: usize,
        /// 1-based column number where the declaration started.
        column: usize,
        /// Human-readable reason.
        detail: String,
    },
    /// Malformed XML or disallowed entity reference.
    XmlError {
        /// Human-readable description.
        detail: String,
        /// Byte offset within the input where the error occurred.
        position: u64,
    },
    /// Opening tag was never closed before EOF.
    UnclosedTag {
        /// Tag name that remained open.
        tag: String,
    },
    /// Closing tag did not match the currently open element.
    MismatchedTag {
        /// Expected closing tag name.
        expected: String,
        /// Actual closing tag name encountered.
        found: String,
    },
    /// Document contained no root element.
    MissingRootElement,
    /// Nesting depth exceeded [`MAX_VML_NESTING_DEPTH`].
    MaxDepthExceeded {
        /// Maximum permitted depth.
        limit: usize,
    },
}

impl fmt::Display for VmlParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "VML input is empty"),
            Self::DisallowedDtd {
                line,
                column,
                detail,
            } => write!(
                f,
                "Disallowed XML DTD or declaration at line {line}, column {column}: {detail}"
            ),
            Self::XmlError { detail, position } => {
                write!(f, "VML XML parse error at byte {position}: {detail}")
            }
            Self::UnclosedTag { tag } => write!(f, "Unclosed VML element <{tag}>"),
            Self::MismatchedTag { expected, found } => {
                write!(f, "Mismatched VML closing tag: expected </{expected}>, found </{found}>")
            }
            Self::MissingRootElement => write!(f, "VML document did not contain a root element"),
            Self::MaxDepthExceeded { limit } => {
                write!(f, "VML element nesting depth exceeded limit ({limit})")
            }
        }
    }
}

impl std::error::Error for VmlParseError {}

/// External stylesheet `<link>` declaration extracted from `<head>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmlStylesheetLink {
    /// `rel` attribute value (e.g., `"stylesheet"`).
    pub rel: String,
    /// `href` URL or route path.
    pub href: String,
    /// Optional `type` MIME type (e.g., `"text/ratatui+vss"`).
    pub content_type: Option<String>,
    /// Optional `media` attribute condition.
    pub media: Option<String>,
}

/// Inline `<style>` block extracted from `<head>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmlInlineStyleSheet {
    /// Optional `type` MIME type (e.g., `"text/ratatui+vss"`).
    pub content_type: Option<String>,
    /// Optional `media` attribute condition.
    pub media: Option<String>,
    /// Raw VSS/CSS source text inside `<style>...</style>`.
    pub css: String,
}

/// `<meta>` entry extracted from `<head>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmlMetaTag {
    /// Optional `name` attribute.
    pub name: Option<String>,
    /// Optional `content` attribute.
    pub content: Option<String>,
    /// All case-preserved attributes on `<meta>`.
    pub attributes: BTreeMap<String, String>,
}

/// Structured `<head>` metadata extracted from a `<vml>` document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VmlHeadMetadata {
    /// Document `<title>`, if present.
    pub title: Option<String>,
    /// External `<link rel="stylesheet" ...>` declarations in document order.
    pub stylesheet_links: Vec<VmlStylesheetLink>,
    /// Inline `<style>` blocks in document order.
    pub inline_styles: Vec<VmlInlineStyleSheet>,
    /// `<meta>` entries in document order.
    pub meta: Vec<VmlMetaTag>,
    /// Lifecycle `<template name="...">` definitions extracted from `<head>`.
    pub lifecycle_templates: Vec<FyreLifecycleTemplate>,
}

/// Result of parsing a VML 2.0 document or view fragment.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedVmlDocument {
    /// Normalized safe doctype identifier if present (`"ratatui+vml"` or `"vml"`).
    pub doctype: Option<String>,
    /// `true` when parsed in fragment mode (bare view tree without `<vml>` envelope).
    pub is_fragment: bool,
    /// Metadata extracted from `<head>` (empty for fragments).
    pub head: VmlHeadMetadata,
    /// Renderable body root (the `<body>` node for full `<vml>` docs, or the fragment root).
    pub root: FyreSubtreeNode,
    /// Complete parsed document root (the `<vml>` node for full docs, or same as `root` for fragments).
    pub document_root: FyreSubtreeNode,
    /// Next unused [`FyreNodeId`] after all allocated nodes in this parse.
    pub next_node_id: FyreNodeId,
    /// Non-fatal diagnostics emitted during parsing.
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Strict case-preserving XML parser for Fyre VML 2.0 (`text/ratatui+vml`).
pub struct LocalVmlParser;

impl LocalVmlParser {
    /// Parses a VML document or fragment with node IDs starting at `1`.
    pub fn parse(vml: &str) -> Result<ParsedVmlDocument, VmlParseError> {
        Self::parse_with_start_id(vml, FyreNodeId(1))
    }

    /// Parses a VML document or fragment allocating sequential node IDs from `start_id`.
    pub fn parse_with_start_id(
        vml: &str,
        start_id: FyreNodeId,
    ) -> Result<ParsedVmlDocument, VmlParseError> {
        if vml.trim().is_empty() {
            return Err(VmlParseError::EmptyInput);
        }

        let (sanitized, doctype) = sanitize_prolog_and_reject_disallowed_dtd(vml)?;

        let mut next_id = if start_id.0 == 0 { 1 } else { start_id.0 };
        let mut allocate_id = || -> FyreNodeId {
            let id = FyreNodeId(next_id);
            next_id = next_id.saturating_add(1);
            id
        };

        let mut reader = Reader::from_str(&sanitized);
        reader.config_mut().check_end_names = true;
        reader.config_mut().trim_text(false);

        let mut stack: Vec<ParseFrame> = Vec::new();
        let mut top_level: Vec<FyreSubtreeNode> = Vec::new();

        loop {
            match reader.read_event() {
                Ok(Event::Start(ref e)) => {
                    if stack.len() >= MAX_VML_NESTING_DEPTH {
                        return Err(VmlParseError::MaxDepthExceeded {
                            limit: MAX_VML_NESTING_DEPTH,
                        });
                    }
                    flush_text_into_parent(&mut stack, &mut allocate_id);
                    let frame = build_frame(e, &mut allocate_id, reader.buffer_position())?;
                    stack.push(frame);
                }
                Ok(Event::Empty(ref e)) => {
                    if stack.len() >= MAX_VML_NESTING_DEPTH {
                        return Err(VmlParseError::MaxDepthExceeded {
                            limit: MAX_VML_NESTING_DEPTH,
                        });
                    }
                    flush_text_into_parent(&mut stack, &mut allocate_id);
                    let frame = build_frame(e, &mut allocate_id, reader.buffer_position())?;
                    let node = frame.into_node();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        top_level.push(node);
                    }
                }
                Ok(Event::End(ref e)) => {
                    flush_text_into_parent(&mut stack, &mut allocate_id);
                    let end_name = e.name().as_ref().to_owned();
                    let Some(frame) = stack.pop() else {
                        return Err(VmlParseError::MismatchedTag {
                            expected: "<none>".to_owned(),
                            found: end_name,
                        });
                    };
                    if frame.tag != end_name {
                        return Err(VmlParseError::MismatchedTag {
                            expected: frame.tag,
                            found: end_name,
                        });
                    }
                    let node = frame.into_node();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        top_level.push(node);
                    }
                }
                Ok(Event::Text(ref e)) => {
                    if let Some(parent) = stack.last_mut() {
                        parent.text_buf.push_str(&e.xml10_content());
                    }
                }
                Ok(Event::GeneralRef(ref e)) => {
                    let resolved = resolve_safe_general_ref(e, reader.buffer_position())?;
                    if let Some(parent) = stack.last_mut() {
                        parent.text_buf.push_str(&resolved);
                    }
                }
                Ok(Event::CData(ref e)) => {
                    if let Some(parent) = stack.last_mut() {
                        parent.text_buf.push_str(&e.xml10_content());
                    }
                }
                Ok(Event::DocType(_)) => {
                    // Defense-in-depth: safe prolog doctypes were already stripped above.
                    return Err(VmlParseError::DisallowedDtd {
                        line: 1,
                        column: 1,
                        detail: "Disallowed DOCTYPE declaration encountered by XML reader."
                            .to_owned(),
                    });
                }
                Ok(Event::Comment(_) | Event::Decl(_) | Event::PI(_)) => {}
                Ok(Event::Eof) => break,
                Err(err) => {
                    return Err(VmlParseError::XmlError {
                        detail: err.to_string(),
                        position: reader.buffer_position(),
                    });
                }
            }
        }

        if let Some(open) = stack.pop() {
            return Err(VmlParseError::UnclosedTag { tag: open.tag });
        }

        let has_element = top_level.iter().any(|n| n.kind == FyreNodeKind::Element);
        if !has_element {
            return Err(VmlParseError::MissingRootElement);
        }

        let mut diagnostics = Vec::new();
        let is_vml_envelope =
            top_level.len() == 1 && top_level[0].kind == FyreNodeKind::Element && top_level[0].tag == "vml";

        if is_vml_envelope {
            let document_root = top_level.pop().expect("checked len == 1");
            let mut head = VmlHeadMetadata::default();
            let mut body_node: Option<FyreSubtreeNode> = None;
            let mut fallback_view_children: Vec<FyreSubtreeNode> = Vec::new();

            for child in &document_root.children {
                if child.kind == FyreNodeKind::Element && child.tag == "head" {
                    extract_head_metadata(child, &mut head, &mut diagnostics, &mut allocate_id);
                } else if child.kind == FyreNodeKind::Element && child.tag == "body" {
                    body_node = Some(child.clone());
                } else if child.kind == FyreNodeKind::Element {
                    fallback_view_children.push(child.clone());
                }
            }

            let root = if let Some(body) = body_node {
                body
            } else if fallback_view_children.len() == 1 {
                fallback_view_children.pop().expect("checked len == 1")
            } else if !fallback_view_children.is_empty() {
                FyreSubtreeNode::fragment(allocate_id(), fallback_view_children)
            } else {
                // `<vml>` with only `<head>` or empty content -> synthetic empty Fragment root.
                FyreSubtreeNode::fragment(allocate_id(), Vec::new())
            };

            Ok(ParsedVmlDocument {
                doctype,
                is_fragment: false,
                head,
                root,
                document_root,
                next_node_id: FyreNodeId(next_id),
                diagnostics,
            })
        } else {
            let root = if top_level.len() == 1 {
                top_level.pop().expect("checked len == 1")
            } else {
                FyreSubtreeNode::fragment(allocate_id(), top_level)
            };
            let document_root = root.clone();
            Ok(ParsedVmlDocument {
                doctype,
                is_fragment: true,
                head: VmlHeadMetadata::default(),
                root,
                document_root,
                next_node_id: FyreNodeId(next_id),
                diagnostics,
            })
        }
    }
}

struct ParseFrame {
    id: FyreNodeId,
    tag: String,
    attributes: BTreeMap<String, String>,
    inline_style: Option<String>,
    control_state: Option<FyreControlState>,
    interaction_states: FyreInteractionStates,
    children: Vec<FyreSubtreeNode>,
    text_buf: String,
}

impl ParseFrame {
    fn into_node(self) -> FyreSubtreeNode {
        FyreSubtreeNode {
            id: self.id,
            kind: FyreNodeKind::Element,
            tag: self.tag,
            text: String::new(),
            attributes: self.attributes,
            children: self.children,
            inline_style: self.inline_style,
            resolved_styles: Vec::new(),
            control_state: self.control_state,
            interaction_states: self.interaction_states,
        }
    }
}

fn build_frame(
    e: &BytesStart<'_>,
    allocate_id: &mut impl FnMut() -> FyreNodeId,
    position: u64,
) -> Result<ParseFrame, VmlParseError> {
    let tag = e.name().as_ref().to_owned();
    let mut attributes = BTreeMap::new();

    for attr_res in e.attributes() {
        let attr = attr_res.map_err(|err| VmlParseError::XmlError {
            detail: err.to_string(),
            position,
        })?;
        let key = attr.key.as_ref().to_owned();
        let value = attr
            .normalized_value(XmlVersion::default())
            .map_err(|err| VmlParseError::XmlError {
                detail: err.to_string(),
                position,
            })?
            .into_owned();
        attributes.insert(key, value);
    }

    let inline_style = attributes.get("style").cloned();
    let control_state = infer_control_state(&tag, &attributes);
    let interaction_states = infer_interaction_states(&attributes, control_state.as_ref());

    Ok(ParseFrame {
        id: allocate_id(),
        tag,
        attributes,
        inline_style,
        control_state,
        interaction_states,
        children: Vec::new(),
        text_buf: String::new(),
    })
}

fn flush_text_into_parent(
    stack: &mut [ParseFrame],
    allocate_id: &mut impl FnMut() -> FyreNodeId,
) {
    let Some(parent) = stack.last_mut() else {
        return;
    };
    if parent.text_buf.is_empty() {
        return;
    }
    let raw = std::mem::take(&mut parent.text_buf);
    let preserve_all_whitespace = matches!(
        parent.tag.as_str(),
        "Text"
            | "Paragraph"
            | "Span"
            | "Line"
            | "Code"
            | "Pre"
            | "Label"
            | "Button"
            | "Badge"
            | "Heading"
            | "ListItem"
            | "Cell"
            | "TextInput"
            | "TextArea"
            | "Input"
            | "SearchBar"
            | "style"
            | "title"
            | "script"
    );

    if !preserve_all_whitespace && raw.trim().is_empty() && raw.contains('\n') {
        return;
    }

    parent.children.push(FyreSubtreeNode::text(allocate_id(), raw));
}

fn resolve_safe_general_ref(
    r: &quick_xml::events::BytesRef<'_>,
    position: u64,
) -> Result<String, VmlParseError> {
    if let Some(ch) = r.resolve_char_ref().map_err(|err| VmlParseError::XmlError {
        detail: err.to_string(),
        position,
    })? {
        return Ok(ch.to_string());
    }

    match r.as_ref() {
        "amp" => Ok("&".to_owned()),
        "lt" => Ok("<".to_owned()),
        "gt" => Ok(">".to_owned()),
        "quot" => Ok("\"".to_owned()),
        "apos" => Ok("'".to_owned()),
        other => Err(VmlParseError::XmlError {
            detail: format!("Disallowed or unknown XML entity reference '&{other};'"),
            position,
        }),
    }
}

fn extract_head_metadata(
    head_node: &FyreSubtreeNode,
    head: &mut VmlHeadMetadata,
    diagnostics: &mut Vec<FyreDiagnostic>,
    allocate_id: &mut impl FnMut() -> FyreNodeId,
) {
    for child in &head_node.children {
        if child.kind != FyreNodeKind::Element {
            continue;
        }
        match child.tag.as_str() {
            "title" => {
                head.title = Some(child.text_content());
            }
            "link" => {
                let rel = child.attr("rel").unwrap_or_default().to_owned();
                let href = child.attr("href").unwrap_or_default().to_owned();
                let is_stylesheet = rel
                    .split_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case("stylesheet"));
                if is_stylesheet && !href.is_empty() {
                    head.stylesheet_links.push(VmlStylesheetLink {
                        rel,
                        href,
                        content_type: child.attr("type").map(str::to_owned),
                        media: child.attr("media").map(str::to_owned),
                    });
                }
            }
            "style" => {
                head.inline_styles.push(VmlInlineStyleSheet {
                    content_type: child.attr("type").map(str::to_owned),
                    media: child.attr("media").map(str::to_owned),
                    css: child.text_content(),
                });
            }
            "meta" => {
                head.meta.push(VmlMetaTag {
                    name: child.attr("name").map(str::to_owned),
                    content: child.attr("content").map(str::to_owned),
                    attributes: child.attributes.clone(),
                });
            }
            "template" => {
                let Some(raw_name) = child.attr("name") else {
                    diagnostics.push(
                        FyreDiagnostic::warning(
                            "vml.template-missing-name",
                            "Ignoring <template> in <head> without a 'name' attribute.",
                        )
                        .with_node(child.id),
                    );
                    continue;
                };
                let Some(kind) = FyreLifecycleTemplateKind::from_name(raw_name) else {
                    diagnostics.push(
                        FyreDiagnostic::info(
                            "vml.template-unknown-name",
                            format!("Ignoring unrecognized lifecycle <template name=\"{raw_name}\">."),
                        )
                        .with_node(child.id),
                    );
                    continue;
                };
                let presentation = child
                    .attr("presentation")
                    .and_then(FyreLifecyclePresentation::from_name)
                    .unwrap_or(FyreLifecyclePresentation::Automatic);
                let element_children: Vec<FyreSubtreeNode> = child
                    .children
                    .iter()
                    .filter(|c| c.kind == FyreNodeKind::Element)
                    .cloned()
                    .collect();
                let root = if element_children.len() == 1 {
                    element_children.into_iter().next().expect("len == 1")
                } else {
                    FyreSubtreeNode::fragment(allocate_id(), child.children.clone())
                };
                head.lifecycle_templates.push(FyreLifecycleTemplate {
                    kind,
                    presentation,
                    root,
                });
            }
            _ => {}
        }
    }
}

/// Scans the entire XML stream before handing off to `quick-xml`:
/// - Strips an optional UTF-8 BOM.
/// - Skips comments (`<!-- ... -->`), processing instructions (`<? ... ?>`), and CDATA sections.
/// - Accepts at most ONE safe leading `<!doctype ratatui+vml>` or `<!doctype vml>` (case-insensitive)
///   with no internal subset and no `SYSTEM`/`PUBLIC` external identifier.
/// - Strictly rejects ANY other `<!...` markup declaration (`<!DOCTYPE ... [...]>`, `SYSTEM`, `PUBLIC`,
///   `<!ENTITY>`, `<!ATTLIST>`, `<!ELEMENT>`, `<!NOTATION>`, wrong-dialect doctypes, or non-prolog doctypes).
fn sanitize_prolog_and_reject_disallowed_dtd(
    vml: &str,
) -> Result<(String, Option<String>), VmlParseError> {
    let without_bom = vml.strip_prefix('\u{FEFF}').unwrap_or(vml);
    let bytes = without_bom.as_bytes();
    let len = bytes.len();

    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut in_prolog = true;
    let mut safe_doctype: Option<(usize, usize, String)> = None;

    while i < len {
        if bytes[i] == b'<' {
            // Processing instruction: <? ... ?>
            if i + 1 < len && bytes[i + 1] == b'?' {
                let start_line = line;
                let start_col = col;
                i += 2;
                col += 2;
                let mut closed = false;
                while i < len {
                    if bytes[i] == b'?' && i + 1 < len && bytes[i + 1] == b'>' {
                        i += 2;
                        col += 2;
                        closed = true;
                        break;
                    }
                    advance_byte(bytes, &mut i, &mut line, &mut col);
                }
                if !closed {
                    return Err(VmlParseError::DisallowedDtd {
                        line: start_line,
                        column: start_col,
                        detail: "Unterminated XML processing instruction.".to_owned(),
                    });
                }
                continue;
            }

            // Comment: <!-- ... -->
            if without_bom[i..].starts_with("<!--") {
                let start_line = line;
                let start_col = col;
                i += 4;
                col += 4;
                let mut closed = false;
                while i < len {
                    if without_bom[i..].starts_with("-->") {
                        i += 3;
                        col += 3;
                        closed = true;
                        break;
                    }
                    advance_byte(bytes, &mut i, &mut line, &mut col);
                }
                if !closed {
                    return Err(VmlParseError::DisallowedDtd {
                        line: start_line,
                        column: start_col,
                        detail: "Unterminated XML comment.".to_owned(),
                    });
                }
                continue;
            }

            // CDATA: <![CDATA[ ... ]]>
            if without_bom[i..].starts_with("<![CDATA[") {
                let start_line = line;
                let start_col = col;
                i += 9;
                col += 9;
                let mut closed = false;
                while i < len {
                    if without_bom[i..].starts_with("]]>") {
                        i += 3;
                        col += 3;
                        closed = true;
                        break;
                    }
                    advance_byte(bytes, &mut i, &mut line, &mut col);
                }
                if !closed {
                    return Err(VmlParseError::DisallowedDtd {
                        line: start_line,
                        column: start_col,
                        detail: "Unterminated CDATA section.".to_owned(),
                    });
                }
                continue;
            }

            // Any markup declaration: <!DOCTYPE, <!ENTITY, <!ELEMENT, <!ATTLIST, <!NOTATION, etc.
            if i + 1 < len && bytes[i + 1] == b'!' {
                if in_prolog
                    && safe_doctype.is_none()
                    && let Some((end_idx, normalized_name)) =
                        match_safe_ratatui_doctype(&without_bom[i..])
                {
                    let abs_end = i + end_idx;
                    safe_doctype = Some((i, abs_end, normalized_name));
                    while i < abs_end {
                        advance_byte(bytes, &mut i, &mut line, &mut col);
                    }
                    continue;
                }
                return Err(VmlParseError::DisallowedDtd {
                    line,
                    column: col,
                    detail: "Only a single safe leading <!doctype ratatui+vml> or <!doctype vml> without internal or external DTD subsets is permitted.".to_owned(),
                });
            }

            // Opening element tag marks end of prolog.
            if i + 1 < len && bytes[i + 1] != b'/' {
                in_prolog = false;
            }
        }

        advance_byte(bytes, &mut i, &mut line, &mut col);
    }

    let Some((start, end, normalized_doctype)) = safe_doctype else {
        return Ok((without_bom.to_owned(), None));
    };

    let mut sanitized = String::with_capacity(without_bom.len());
    sanitized.push_str(&without_bom[..start]);
    for ch in without_bom[start..end].chars() {
        if ch == '\n' || ch == '\r' {
            sanitized.push(ch);
        } else {
            sanitized.push(' ');
        }
    }
    sanitized.push_str(&without_bom[end..]);

    Ok((sanitized, Some(normalized_doctype)))
}

fn advance_byte(bytes: &[u8], i: &mut usize, line: &mut usize, col: &mut usize) {
    if bytes[*i] == b'\n' {
        *line += 1;
        *col = 1;
    } else {
        *col += 1;
    }
    *i += 1;
}

/// Matches ONLY `<!doctype <ws> (ratatui+vml | vml) <opt-ws> >` (case-insensitive) at the start of `slice`.
/// Rejects internal subsets (`[...]`), `SYSTEM`, `PUBLIC`, comments, or any extra tokens.
fn match_safe_ratatui_doctype(slice: &str) -> Option<(usize, String)> {
    if slice.len() < 10 {
        return None;
    }
    if !slice.get(..9)?.eq_ignore_ascii_case("<!doctype") {
        return None;
    }
    let bytes = slice.as_bytes();
    let mut pos = 9usize;

    // Require at least one ASCII whitespace after `<!doctype`.
    let ws_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos == ws_start {
        return None;
    }

    // Read root target name up to whitespace or '>'.
    let name_start = pos;
    while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
        if bytes[pos] == b'[' || bytes[pos] == b'<' || bytes[pos] == b'"' || bytes[pos] == b'\'' {
            return None;
        }
        pos += 1;
    }
    let target_name = &slice[name_start..pos];
    let normalized = if target_name.eq_ignore_ascii_case("ratatui+vml") {
        "ratatui+vml".to_owned()
    } else if target_name.eq_ignore_ascii_case("vml") {
        "vml".to_owned()
    } else {
        return None;
    };

    // Allow only optional whitespace before closing '>'.
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos < bytes.len() && bytes[pos] == b'>' {
        Some((pos + 1, normalized))
    } else {
        None
    }
}

/// Parses a boolean VML attribute value (`""`, `"true"`, `"1"`, `"yes"`, `"on"` => `true`).
#[must_use]
pub fn parse_bool_attr(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// Infers initial [`FyreControlState`] for built-in Ratatui VML form controls.
#[must_use]
pub fn infer_control_state(
    tag: &str,
    attributes: &BTreeMap<String, String>,
) -> Option<FyreControlState> {
    match tag {
        "TextInput" | "Input" | "TextField" | "TextArea" | "SearchBar" => {
            let val = attributes
                .get("value")
                .or_else(|| attributes.get("text"))
                .cloned()
                .unwrap_or_default();
            Some(FyreControlState::Text(val))
        }
        "Checkbox" | "Switch" | "Toggle" | "RadioButton" => {
            let checked = attributes
                .get("checked")
                .or_else(|| attributes.get("selected"))
                .or_else(|| attributes.get("isOn"))
                .map(|v| parse_bool_attr(v))
                .unwrap_or(false);
            Some(FyreControlState::Bool(checked))
        }
        "Slider" | "Gauge" | "LineGauge" | "Stepper" | "ProgressBar" => {
            let value = attributes
                .get("value")
                .or_else(|| attributes.get("ratio"))
                .or_else(|| attributes.get("percent"))
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            Some(FyreControlState::Number(value))
        }
        "Tabs" | "Select" | "RadioGroup" => {
            let sel = attributes
                .get("selected")
                .or_else(|| attributes.get("selection"))
                .or_else(|| attributes.get("value"))
                .cloned()
                .unwrap_or_default();
            Some(FyreControlState::Selection(sel))
        }
        "List" | "Table" => attributes
            .get("selected")
            .or_else(|| attributes.get("selection"))
            .map(|s| FyreControlState::Selection(s.clone())),
        _ => None,
    }
}

/// Infers initial [`FyreInteractionStates`] from element attributes and inferred control state.
#[must_use]
pub fn infer_interaction_states(
    attributes: &BTreeMap<String, String>,
    control_state: Option<&FyreControlState>,
) -> FyreInteractionStates {
    let mut states = FyreInteractionStates::NONE;
    if let Some(disabled) = attributes.get("disabled")
        && parse_bool_attr(disabled)
    {
        states.insert(FyreInteractionStates::DISABLED);
    }
    if let Some(focused) = attributes.get("focused")
        && parse_bool_attr(focused)
    {
        states.insert(FyreInteractionStates::FOCUS);
    }
    if let Some(hover) = attributes.get("hover")
        && parse_bool_attr(hover)
    {
        states.insert(FyreInteractionStates::HOVER);
    }
    if let Some(active) = attributes.get("active")
        && parse_bool_attr(active)
    {
        states.insert(FyreInteractionStates::ACTIVE);
    }
    let is_checked = matches!(control_state, Some(FyreControlState::Bool(true)))
        || attributes
            .get("checked")
            .map(|v| parse_bool_attr(v))
            .unwrap_or(false);
    if is_checked {
        states.insert(FyreInteractionStates::CHECKED);
    }
    states
}
