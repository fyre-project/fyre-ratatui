//! Public custom element registry (`FyreElementRegistry`), element metadata
//! (`FyreElementDescriptor`), native function registry, `DialectManifest` builder,
//! and centralized attribute sanitizer (`SafeAttributes` -> `FYRE-ATTR-001`).

use std::collections::BTreeMap;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, RwLock};

use fyre_bridge::{
    FYRE_DIALECT, FyreControlStateSchema, FyreDiagnostic, FyreDialectManifest,
    FyreElementDefinitionSpec, FyreNodeId, FyreTabId, VML_MEDIA_TYPE, VSS_MEDIA_TYPE, diag_codes,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::store::{FyreStore, StoredNode};
use crate::style::RatatuiResolvedStyle;

/// Metadata describing a built-in or custom VML element for [`FyreDialectManifest`] export.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FyreElementDescriptor {
    pub tag_name: String,
    pub observed_attributes: Vec<String>,
    pub form_associated: bool,
    pub control_state_schema: FyreControlStateSchema,
    pub default_aria_role: String,
    pub template_slots: Vec<String>,
    pub context_specific_modifiers: bool,
    pub js_properties: Vec<String>,
    pub js_methods: Vec<String>,
    pub dispatched_events: Vec<String>,
}

impl FyreElementDescriptor {
    /// Creates a minimal element descriptor for `tag_name`.
    #[must_use]
    pub fn new(tag_name: impl Into<String>) -> Self {
        Self { tag_name: tag_name.into(), ..Self::default() }
    }

    #[must_use]
    pub fn with_observed_attributes(mut self, attrs: &[&str]) -> Self {
        self.observed_attributes = attrs.iter().copied().map(str::to_owned).collect();
        self
    }

    #[must_use]
    pub fn with_form_control(
        mut self,
        schema: FyreControlStateSchema,
        aria_role: impl Into<String>,
    ) -> Self {
        self.form_associated = true;
        self.control_state_schema = schema;
        self.default_aria_role = aria_role.into();
        self
    }

    #[must_use]
    pub fn with_aria_role(mut self, role: impl Into<String>) -> Self {
        self.default_aria_role = role.into();
        self
    }

    #[must_use]
    pub fn with_slots(mut self, slots: &[&str]) -> Self {
        self.template_slots = slots.iter().copied().map(str::to_owned).collect();
        self
    }

    #[must_use]
    pub fn with_events(mut self, events: &[&str]) -> Self {
        self.dispatched_events = events.iter().copied().map(str::to_owned).collect();
        self
    }

    /// Converts this descriptor into a wire-ready [`FyreElementDefinitionSpec`].
    #[must_use]
    pub fn to_spec(&self) -> FyreElementDefinitionSpec {
        FyreElementDefinitionSpec {
            tag_name: self.tag_name.clone(),
            observed_attributes: self.observed_attributes.clone(),
            form_associated: self.form_associated,
            control_state_schema: self.control_state_schema,
            default_aria_role: self.default_aria_role.clone(),
            template_slots: self.template_slots.clone(),
            context_specific_modifiers: self.context_specific_modifiers,
            js_properties: self.js_properties.clone(),
            js_methods: self.js_methods.clone(),
            dispatched_events: self.dispatched_events.clone(),
        }
    }
}

/// Render callback for infallible custom widgets registered in [`FyreElementRegistry`].
pub type CustomWidgetRenderFn =
    Arc<dyn Fn(&StoredNode, &FyreStore, Rect, &mut Buffer, &RatatuiResolvedStyle) + Send + Sync>;

/// Render callback for fallible custom widgets registered via `register_throwing_widget`.
pub type ThrowingWidgetRenderFn = Arc<
    dyn Fn(&StoredNode, &FyreStore, Rect, &mut Buffer, &RatatuiResolvedStyle) -> Result<(), String>
        + Send
        + Sync,
>;

/// Native function callback invoked by JS/host via `crane_mock_host_invoke_native_function`.
pub type NativeFunctionCallback =
    Arc<dyn Fn(FyreTabId, FyreNodeId, &str) -> Result<String, String> + Send + Sync>;

#[derive(Clone)]
struct RegisteredWidget {
    descriptor: FyreElementDescriptor,
    render: ThrowingWidgetRenderFn,
}

/// Public registry for custom Ratatui VML widgets and native host functions, supporting
/// `std::panic::catch_unwind` + `Result` fault isolation (`FYRE-VIEW-001`) and
/// `DialectManifest` generation.
#[derive(Default, Clone)]
pub struct FyreElementRegistry {
    widgets: Arc<RwLock<BTreeMap<String, RegisteredWidget>>>,
    functions: Arc<RwLock<BTreeMap<String, NativeFunctionCallback>>>,
}

impl std::fmt::Debug for FyreElementRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreElementRegistry")
            .field("widgets", &self.custom_widget_tags())
            .field("functions", &self.function_names())
            .finish()
    }
}

impl FyreElementRegistry {
    /// Creates an empty [`FyreElementRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a custom Ratatui widget renderer for exact-case VML tag `tag`.
    pub fn register_widget<F>(
        &self,
        tag: impl Into<String>,
        mut descriptor: FyreElementDescriptor,
        render_fn: F,
    ) where
        F: Fn(&StoredNode, &FyreStore, Rect, &mut Buffer, &RatatuiResolvedStyle)
            + Send
            + Sync
            + 'static,
    {
        let tag_str = tag.into();
        if descriptor.tag_name.is_empty() {
            descriptor.tag_name.clone_from(&tag_str);
        }
        let wrapped: ThrowingWidgetRenderFn = Arc::new(move |node, store, area, buf, style| {
            render_fn(node, store, area, buf, style);
            Ok(())
        });
        if let Ok(mut guard) = self.widgets.write() {
            guard.insert(tag_str, RegisteredWidget { descriptor, render: wrapped });
        }
    }

    /// Registers a fallible or potentially panicking custom widget renderer isolated via
    /// `std::panic::catch_unwind` + `Result` fault handling -> `FYRE-VIEW-001`.
    pub fn register_throwing_widget<F>(
        &self,
        tag: impl Into<String>,
        mut descriptor: FyreElementDescriptor,
        render_fn: F,
    ) where
        F: Fn(
                &StoredNode,
                &FyreStore,
                Rect,
                &mut Buffer,
                &RatatuiResolvedStyle,
            ) -> Result<(), String>
            + Send
            + Sync
            + 'static,
    {
        let tag_str = tag.into();
        if descriptor.tag_name.is_empty() {
            descriptor.tag_name.clone_from(&tag_str);
        }
        if let Ok(mut guard) = self.widgets.write() {
            guard.insert(
                tag_str,
                RegisteredWidget { descriptor, render: Arc::new(render_fn) },
            );
        }
    }

    /// Unregisters a custom widget by tag name.
    pub fn unregister_widget(&self, tag: &str) -> bool {
        self.widgets
            .write()
            .map(|mut g| g.remove(tag).is_some())
            .unwrap_or(false)
    }

    /// Returns `true` if a custom widget is registered for `tag`.
    #[must_use]
    pub fn has_widget(&self, tag: &str) -> bool {
        self.widgets.read().is_ok_and(|g| g.contains_key(tag))
    }

    /// Lists all custom widget tag names registered.
    #[must_use]
    pub fn custom_widget_tags(&self) -> Vec<String> {
        self.widgets
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Attempts to render a custom widget for `node.tag` inside `std::panic::catch_unwind`.
    /// Returns `true` if a custom widget handled the tag (even if it faulted and was isolated).
    pub fn try_render_custom(
        &self,
        node: &StoredNode,
        store: &FyreStore,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> bool {
        let handler = self
            .widgets
            .read()
            .ok()
            .and_then(|g| g.get(&node.tag).map(|w| Arc::clone(&w.render)));
        let Some(render_fn) = handler else {
            return false;
        };

        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            render_fn(node, store, area, buf, style)
        }));
        match result {
            Ok(Ok(())) => {}
            Ok(Err(err_msg)) => {
                diagnostics.push(
                    FyreDiagnostic::error(
                        diag_codes::VIEW_FAULT,
                        format!("Custom widget <{}> returned error: {err_msg}", node.tag),
                    )
                    .with_node(node.id),
                );
                render_isolated_fault_box(&node.tag, &err_msg, area, buf);
            }
            Err(panic_payload) => {
                let panic_msg = panic_payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| panic_payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic inside custom widget".to_owned());
                diagnostics.push(
                    FyreDiagnostic::error(
                        diag_codes::VIEW_FAULT,
                        format!("Custom widget <{}> panicked (isolated): {panic_msg}", node.tag),
                    )
                    .with_node(node.id),
                );
                render_isolated_fault_box(&node.tag, &panic_msg, area, buf);
            }
        }
        true
    }

    /// Registers a native function callable from JS/host via `crane_mock_host_invoke_native_function`.
    pub fn register_function<F>(&self, name: impl Into<String>, handler: F)
    where
        F: Fn(FyreTabId, FyreNodeId, &str) -> Result<String, String> + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.functions.write() {
            guard.insert(name.into(), Arc::new(handler));
        }
    }

    /// Unregisters a native function by name.
    pub fn unregister_function(&self, name: &str) -> bool {
        self.functions
            .write()
            .map(|mut g| g.remove(name).is_some())
            .unwrap_or(false)
    }

    /// Invokes a registered native function with `(tab_id, node_id, arg_json)`.
    pub fn invoke_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        let func = self
            .functions
            .read()
            .ok()
            .and_then(|g| g.get(name).cloned())
            .ok_or_else(|| format!("Native function '{name}' is not registered"))?;
        func(tab_id, node_id, arg_json)
    }

    /// Lists all registered native function names.
    #[must_use]
    pub fn function_names(&self) -> Vec<String> {
        self.functions
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Builds a complete [`FyreDialectManifest`] combining built-in Ratatui elements, custom
    /// widgets, supported modifiers, native functions, and capability IDs.
    #[must_use]
    pub fn build_dialect_manifest(
        &self,
        modifiers: Vec<String>,
        capability_ids: Vec<String>,
    ) -> FyreDialectManifest {
        let mut elements = builtin_element_specs();
        if let Ok(guard) = self.widgets.read() {
            for w in guard.values() {
                elements.push(w.descriptor.to_spec());
            }
        }
        FyreDialectManifest {
            dialect: FYRE_DIALECT.to_owned(),
            content_type: VML_MEDIA_TYPE.to_owned(),
            vss_media_type: VSS_MEDIA_TYPE.to_owned(),
            elements,
            modifiers,
            native_functions: self.function_names(),
            capability_ids,
        }
    }
}

fn render_isolated_fault_box(tag: &str, reason: &str, area: Rect, buf: &mut Buffer) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let msg = format!("[! <{tag}> fault: {reason}]");
    Paragraph::new(Line::from(Span::styled(
        msg,
        Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD),
    )))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
}

/// Built-in Ratatui element specs advertised in the boot-time [`FyreDialectManifest`].
#[must_use]
pub fn builtin_element_specs() -> Vec<FyreElementDefinitionSpec> {
    vec![
        FyreElementDescriptor::new("VStack")
            .with_observed_attributes(&["gap", "padding", "align", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("HStack")
            .with_observed_attributes(&["gap", "padding", "align", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("ZStack")
            .with_observed_attributes(&["padding", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("Grid")
            .with_observed_attributes(&["columns", "gap", "style"])
            .with_aria_role("grid")
            .to_spec(),
        FyreElementDescriptor::new("Block")
            .with_observed_attributes(&["title", "border", "borderType", "padding", "style"])
            .with_aria_role("region")
            .to_spec(),
        FyreElementDescriptor::new("Text")
            .with_observed_attributes(&["context", "format", "currency", "decimals", "style"])
            .with_aria_role("text")
            .to_spec(),
        FyreElementDescriptor::new("Paragraph")
            .with_observed_attributes(&["wrap", "align", "style"])
            .with_aria_role("paragraph")
            .to_spec(),
        FyreElementDescriptor::new("Button")
            .with_observed_attributes(&["label", "variant", "disabled", "action", "style"])
            .with_aria_role("button")
            .with_events(&["activate", "click"])
            .to_spec(),
        FyreElementDescriptor::new("Link")
            .with_observed_attributes(&["href", "label", "disabled", "style"])
            .with_aria_role("link")
            .with_events(&["activate", "navigate"])
            .to_spec(),
        FyreElementDescriptor::new("TextInput")
            .with_observed_attributes(&[
                "value",
                "placeholder",
                "type",
                "secure",
                "disabled",
                "selectionStart",
                "selectionEnd",
            ])
            .with_form_control(FyreControlStateSchema::Text, "textbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("TextArea")
            .with_observed_attributes(&[
                "value",
                "placeholder",
                "rows",
                "disabled",
                "selectionStart",
                "selectionEnd",
            ])
            .with_form_control(FyreControlStateSchema::Text, "textbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("Select")
            .with_observed_attributes(&["selected", "value", "options", "label", "disabled"])
            .with_form_control(FyreControlStateSchema::Selection, "combobox")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Checkbox")
            .with_observed_attributes(&["checked", "label", "disabled"])
            .with_form_control(FyreControlStateSchema::Checked, "checkbox")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Toggle")
            .with_observed_attributes(&["checked", "isOn", "label", "disabled"])
            .with_form_control(FyreControlStateSchema::Checked, "switch")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Slider")
            .with_observed_attributes(&["value", "min", "max", "step", "label", "disabled"])
            .with_form_control(FyreControlStateSchema::Numeric, "slider")
            .with_events(&["input", "change"])
            .to_spec(),
        FyreElementDescriptor::new("Stepper")
            .with_observed_attributes(&["value", "min", "max", "step", "label", "disabled"])
            .with_form_control(FyreControlStateSchema::Numeric, "spinbutton")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Tabs")
            .with_observed_attributes(&["selected", "style"])
            .with_form_control(FyreControlStateSchema::Selection, "tablist")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("List")
            .with_observed_attributes(&["selected", "highlightSymbol", "style"])
            .with_aria_role("list")
            .to_spec(),
        FyreElementDescriptor::new("Table")
            .with_observed_attributes(&["headers", "selected", "style"])
            .with_aria_role("table")
            .to_spec(),
        FyreElementDescriptor::new("Gauge")
            .with_observed_attributes(&["ratio", "percent", "value", "label", "style"])
            .with_aria_role("progressbar")
            .to_spec(),
        FyreElementDescriptor::new("LineGauge")
            .with_observed_attributes(&["ratio", "percent", "value", "label", "style"])
            .with_aria_role("progressbar")
            .to_spec(),
        FyreElementDescriptor::new("ProgressBar")
            .with_observed_attributes(&["value", "ratio", "max", "indeterminate", "label", "style"])
            .with_aria_role("progressbar")
            .to_spec(),
        FyreElementDescriptor::new("StatusBadge")
            .with_observed_attributes(&["status", "label", "style"])
            .with_aria_role("status")
            .to_spec(),
        FyreElementDescriptor::new("AsyncImage")
            .with_observed_attributes(&["src", "alt", "width", "height", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("Image")
            .with_observed_attributes(&["systemName", "alt", "label", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("Sparkline")
            .with_observed_attributes(&["data", "max", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("BarChart")
            .with_observed_attributes(&["data", "barWidth", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("Canvas")
            .with_observed_attributes(&["xBounds", "yBounds", "marker", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("Modal")
            .with_observed_attributes(&["open", "title", "style"])
            .with_aria_role("dialog")
            .to_spec(),
        FyreElementDescriptor::new("Sheet")
            .with_observed_attributes(&["open", "title", "detent", "style"])
            .with_aria_role("dialog")
            .to_spec(),
        FyreElementDescriptor::new("FullScreenCover")
            .with_observed_attributes(&["open", "title", "style"])
            .with_aria_role("dialog")
            .to_spec(),
    ]
}

// ============================================================================
// Centralized Attribute Sanitizer (`SafeAttributes` -> `FYRE-ATTR-001`)
// ============================================================================

/// Centralized VML attribute sanitizer guarding against NaN, Infinity, negative dimensions,
/// out-of-range numbers, and unsafe URL schemes, emitting `FYRE-ATTR-001` diagnostics.
pub struct SafeAttributes;

impl SafeAttributes {
    /// Parses a finite `f64` attribute, rejecting `NaN` / `±Inf` / unparseable strings (`FYRE-ATTR-001`).
    #[must_use]
    pub fn finite_f64(
        node: &StoredNode,
        name: &str,
        default: f64,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let Some(raw) = node.attr(name) else {
            return default;
        };
        match raw.trim().parse::<f64>() {
            Ok(v) if v.is_finite() => v,
            _ => {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!(
                            "Sanitized non-finite or invalid numeric attribute {name}=\"{raw}\" on <{}> (using {default}).",
                            node.tag
                        ),
                    )
                    .with_node(node.id),
                );
                default
            }
        }
    }

    /// Parses a finite non-negative `f64` attribute, rejecting `< 0` / `NaN` / `Inf` (`FYRE-ATTR-001`).
    #[must_use]
    pub fn non_negative_f64(
        node: &StoredNode,
        name: &str,
        default: f64,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let Some(raw) = node.attr(name) else {
            return default;
        };
        match raw.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && v >= 0.0 => v,
            _ => {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!(
                            "Sanitized negative or non-finite attribute {name}=\"{raw}\" on <{}> (using {default}).",
                            node.tag
                        ),
                    )
                    .with_node(node.id),
                );
                default
            }
        }
    }

    /// Parses a finite `f64` attribute and validates `[min, max]`, clamping & warning (`FYRE-ATTR-001`).
    #[must_use]
    pub fn clamped_f64(
        node: &StoredNode,
        name: &str,
        min: f64,
        max: f64,
        default: f64,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let Some(raw) = node.attr(name) else {
            return default.clamp(min, max);
        };
        match raw.trim().parse::<f64>() {
            Ok(v) if v.is_finite() => {
                if v < min || v > max {
                    let clamped = v.clamp(min, max);
                    diagnostics.push(
                        FyreDiagnostic::warning(
                            diag_codes::ATTR_SANITIZED,
                            format!(
                                "Clamped out-of-range attribute {name}=\"{raw}\" on <{}> to {clamped} (valid range {min}..={max}).",
                                node.tag
                            ),
                        )
                        .with_node(node.id),
                    );
                    clamped
                } else {
                    v
                }
            }
            _ => {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!(
                            "Sanitized invalid attribute {name}=\"{raw}\" on <{}> (using {default}).",
                            node.tag
                        ),
                    )
                    .with_node(node.id),
                );
                default.clamp(min, max)
            }
        }
    }

    /// Parses a `u16` attribute within `min..=max`, emitting `FYRE-ATTR-001` on negative/overflow/out-of-range.
    #[must_use]
    pub fn u16_in_range(
        node: &StoredNode,
        name: &str,
        min: u16,
        max: u16,
        default: u16,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> u16 {
        let Some(raw) = node.attr(name) else {
            return default.clamp(min, max);
        };
        match raw.trim().parse::<i64>() {
            Ok(v) if v >= i64::from(min) && v <= i64::from(max) => {
                u16::try_from(v).unwrap_or(default)
            }
            Ok(v) => {
                let clamped = v.clamp(i64::from(min), i64::from(max));
                let out = u16::try_from(clamped).unwrap_or(default);
                diagnostics.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!(
                            "Clamped out-of-range integer attribute {name}=\"{raw}\" on <{}> to {out} ({min}..={max}).",
                            node.tag
                        ),
                    )
                    .with_node(node.id),
                );
                out
            }
            Err(_) => {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!(
                            "Sanitized invalid integer attribute {name}=\"{raw}\" on <{}> (using {default}).",
                            node.tag
                        ),
                    )
                    .with_node(node.id),
                );
                default.clamp(min, max)
            }
        }
    }

    /// Sanitizes a URL attribute, blocking `javascript:`, `vbscript:`, `file:`, and control characters (`FYRE-ATTR-001`).
    #[must_use]
    pub fn safe_url<'a>(
        node: &'a StoredNode,
        name: &str,
        allow_data_scheme: bool,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> Option<&'a str> {
        let raw = node.attr(name)?.trim();
        if raw.is_empty() {
            return None;
        }
        if raw.bytes().any(|b| b < 0x20 || b == 0x7F) {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected URL attribute {name} containing control characters on <{}>.", node.tag),
                )
                .with_node(node.id),
            );
            return None;
        }
        let lower = raw.to_ascii_lowercase();
        let blocked = lower.starts_with("javascript:")
            || lower.starts_with("vbscript:")
            || lower.starts_with("file:")
            || (!allow_data_scheme && lower.starts_with("data:"));
        if blocked {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Blocked unsafe URL scheme in {name}=\"{raw}\" on <{}>.", node.tag),
                )
                .with_node(node.id),
            );
            return None;
        }
        Some(raw)
    }
}
