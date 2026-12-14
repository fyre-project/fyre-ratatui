//! Public custom element registry (`FyreElementRegistry`), element metadata
//! (`FyreElementDescriptor`), native function registry, 1:1 `DialectManifest` builder,
//! and centralized attribute sanitizer (`SafeAttributes` -> `FYRE-ATTR-001`).

use std::collections::BTreeMap;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, RwLock};

use fyre_bridge::{
    FyreControlStateSchema, FyreDiagnostic, FyreDialectManifest, FyreElementDefinitionSpec,
    FyreNodeId, FyreTabId, UrlContext, diag_codes, sanitize_url,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::capabilities::sanitize_terminal_text;
use crate::store::{FyreStore, StoredNode};
use crate::style::RatatuiResolvedStyle;
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE, VSS_MEDIA_TYPE};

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

    #[must_use]
    pub const fn with_context_modifiers(mut self) -> Self {
        self.context_specific_modifiers = true;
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

    /// Builds a complete [`FyreDialectManifest`] combining all built-in Ratatui elements (1:1
    /// with the renderer), custom widgets, supported modifiers, native functions, and capabilities.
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
    let safe_tag = sanitize_terminal_text(tag);
    let safe_reason = sanitize_terminal_text(reason);
    let msg = format!("[! <{safe_tag}> fault: {safe_reason}]");
    Paragraph::new(Line::from(Span::styled(
        msg,
        Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD),
    )))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
}

/// Complete 1:1 list of built-in non-envelope Ratatui element specs advertised in the boot-time
/// [`FyreDialectManifest`], matching EVERY UI element rendered by [`crate::renderer`] with
/// ZERO ghost tags and ZERO reserved lowercase envelope tags (`SPEC.md` §10.2).
#[must_use]
pub fn builtin_element_specs() -> Vec<FyreElementDefinitionSpec> {
    vec![
        // ---- Layouts & containers (16) ----
        FyreElementDescriptor::new("VStack")
            .with_observed_attributes(&["gap", "padding", "align", "border", "title", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("Column")
            .with_observed_attributes(&["gap", "padding", "align", "border", "title", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("LazyVStack")
            .with_observed_attributes(&["gap", "itemHeight", "item-height", "padding", "border", "title", "style"])
            .with_aria_role("list")
            .to_spec(),
        FyreElementDescriptor::new("HStack")
            .with_observed_attributes(&["gap", "padding", "align", "border", "title", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("Row")
            .with_observed_attributes(&["gap", "padding", "header", "selected", "value", "style"])
            .with_aria_role("row")
            .to_spec(),
        FyreElementDescriptor::new("ZStack")
            .with_observed_attributes(&["padding", "border", "title", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("Overlay")
            .with_observed_attributes(&["padding", "border", "title", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("Grid")
            .with_observed_attributes(&["columns", "gap", "padding", "border", "title", "style"])
            .with_aria_role("grid")
            .to_spec(),
        FyreElementDescriptor::new("Spacer")
            .with_observed_attributes(&["width", "height", "style"])
            .with_aria_role("presentation")
            .to_spec(),
        FyreElementDescriptor::new("Divider")
            .with_observed_attributes(&["label", "title", "fg", "borderFg", "style"])
            .with_aria_role("separator")
            .to_spec(),
        FyreElementDescriptor::new("Rule")
            .with_observed_attributes(&["label", "title", "fg", "borderFg", "style"])
            .with_aria_role("separator")
            .to_spec(),
        FyreElementDescriptor::new("ScrollView")
            .with_observed_attributes(&["gap", "padding", "border", "title", "style"])
            .with_aria_role("region")
            .to_spec(),
        FyreElementDescriptor::new("Center")
            .with_observed_attributes(&["padding", "border", "title", "style"])
            .with_aria_role("group")
            .to_spec(),
        FyreElementDescriptor::new("Block")
            .with_observed_attributes(&["title", "titleAlignment", "border", "borderType", "borderFg", "padding", "gap", "style"])
            .with_aria_role("region")
            .to_spec(),
        FyreElementDescriptor::new("Card")
            .with_observed_attributes(&["title", "titleAlignment", "border", "borderType", "borderFg", "padding", "gap", "style"])
            .with_aria_role("region")
            .to_spec(),
        FyreElementDescriptor::new("Panel")
            .with_observed_attributes(&["title", "titleAlignment", "border", "borderType", "borderFg", "padding", "gap", "style"])
            .with_aria_role("region")
            .to_spec(),
        // ---- Typography & Media (13) ----
        FyreElementDescriptor::new("Text")
            .with_observed_attributes(&["context", "format", "currency", "decimals", "wrap", "align", "style"])
            .with_aria_role("text")
            .to_spec(),
        FyreElementDescriptor::new("Paragraph")
            .with_observed_attributes(&["wrap", "align", "style"])
            .with_aria_role("paragraph")
            .to_spec(),
        FyreElementDescriptor::new("Span")
            .with_observed_attributes(&["context", "format", "currency", "decimals", "style"])
            .with_aria_role("text")
            .to_spec(),
        FyreElementDescriptor::new("Line")
            .with_observed_attributes(&["align", "style"])
            .with_aria_role("text")
            .to_spec(),
        FyreElementDescriptor::new("Markdown")
            .with_observed_attributes(&["border", "padding", "style"])
            .with_aria_role("document")
            .to_spec(),
        FyreElementDescriptor::new("Badge")
            .with_observed_attributes(&["variant", "style"])
            .with_aria_role("status")
            .to_spec(),
        FyreElementDescriptor::new("Tag")
            .with_observed_attributes(&["variant", "style"])
            .with_aria_role("status")
            .to_spec(),
        FyreElementDescriptor::new("StatusBadge")
            .with_observed_attributes(&["status", "variant", "label", "style"])
            .with_aria_role("status")
            .to_spec(),
        FyreElementDescriptor::new("Code")
            .with_observed_attributes(&["border", "padding", "style"])
            .with_aria_role("code")
            .to_spec(),
        FyreElementDescriptor::new("Heading")
            .with_observed_attributes(&["align", "style"])
            .with_aria_role("heading")
            .to_spec(),
        FyreElementDescriptor::new("Label")
            .with_observed_attributes(&["align", "style"])
            .with_aria_role("text")
            .to_spec(),
        FyreElementDescriptor::new("AsyncImage")
            .with_observed_attributes(&["src", "alt", "title", "width", "height", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("Image")
            .with_observed_attributes(&["systemName", "system-name", "name", "alt", "label", "style"])
            .with_aria_role("img")
            .to_spec(),
        // ---- Interactive controls (19) ----
        FyreElementDescriptor::new("Button")
            .with_observed_attributes(&["label", "variant", "disabled", "action", "style"])
            .with_aria_role("button")
            .with_events(&["activate", "click"])
            .to_spec(),
        FyreElementDescriptor::new("TextInput")
            .with_observed_attributes(&[
                "value",
                "placeholder",
                "label",
                "type",
                "secure",
                "disabled",
                "selectionStart",
                "selectionEnd",
                "style",
            ])
            .with_form_control(FyreControlStateSchema::Text, "textbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("Input")
            .with_observed_attributes(&[
                "value",
                "placeholder",
                "label",
                "type",
                "secure",
                "disabled",
                "style",
            ])
            .with_form_control(FyreControlStateSchema::Text, "textbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("TextField")
            .with_observed_attributes(&[
                "value",
                "placeholder",
                "label",
                "type",
                "secure",
                "disabled",
                "style",
            ])
            .with_form_control(FyreControlStateSchema::Text, "textbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("TextArea")
            .with_observed_attributes(&[
                "value",
                "placeholder",
                "label",
                "rows",
                "disabled",
                "selectionStart",
                "selectionEnd",
                "style",
            ])
            .with_form_control(FyreControlStateSchema::Text, "textbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("SearchBar")
            .with_observed_attributes(&["value", "placeholder", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Text, "searchbox")
            .with_events(&["input", "change", "ime"])
            .to_spec(),
        FyreElementDescriptor::new("Select")
            .with_observed_attributes(&["selected", "value", "options", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Selection, "combobox")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Option")
            .with_observed_attributes(&["value", "selected", "disabled"])
            .with_aria_role("option")
            .to_spec(),
        FyreElementDescriptor::new("Checkbox")
            .with_observed_attributes(&["checked", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Checked, "checkbox")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Toggle")
            .with_observed_attributes(&["checked", "isOn", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Checked, "switch")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Switch")
            .with_observed_attributes(&["checked", "isOn", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Checked, "switch")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("RadioGroup")
            .with_observed_attributes(&["gap", "padding", "style"])
            .with_aria_role("radiogroup")
            .to_spec(),
        FyreElementDescriptor::new("RadioItem")
            .with_observed_attributes(&["selected", "checked", "value", "label", "disabled", "style"])
            .with_aria_role("radio")
            .with_events(&["activate", "change"])
            .to_spec(),
        FyreElementDescriptor::new("Slider")
            .with_observed_attributes(&["value", "min", "max", "step", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Numeric, "slider")
            .with_events(&["input", "change"])
            .to_spec(),
        FyreElementDescriptor::new("Stepper")
            .with_observed_attributes(&["value", "min", "max", "step", "label", "disabled", "style"])
            .with_form_control(FyreControlStateSchema::Numeric, "spinbutton")
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Tabs")
            .with_observed_attributes(&["selected", "style"])
            .with_form_control(FyreControlStateSchema::Selection, "tablist")
            .with_context_modifiers()
            .with_events(&["change"])
            .to_spec(),
        FyreElementDescriptor::new("Tab")
            .with_observed_attributes(&["value", "label", "active", "style"])
            .with_aria_role("tab")
            .with_events(&["activate"])
            .to_spec(),
        FyreElementDescriptor::new("Link")
            .with_observed_attributes(&["href", "label", "disabled", "style"])
            .with_aria_role("link")
            .with_events(&["activate", "navigate"])
            .to_spec(),
        // ---- Data visualization, indicators & motion (19) ----
        FyreElementDescriptor::new("List")
            .with_observed_attributes(&["selected", "highlightSymbol", "title", "border", "style"])
            .with_aria_role("list")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("ListItem")
            .with_observed_attributes(&["value", "selected", "style"])
            .with_aria_role("listitem")
            .with_events(&["activate"])
            .to_spec(),
        FyreElementDescriptor::new("Table")
            .with_observed_attributes(&["headers", "widths", "selected", "highlightSymbol", "title", "border", "style"])
            .with_aria_role("table")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("Cell")
            .with_observed_attributes(&["style"])
            .with_aria_role("cell")
            .to_spec(),
        FyreElementDescriptor::new("Gauge")
            .with_observed_attributes(&["ratio", "percent", "value", "max", "label", "style"])
            .with_aria_role("progressbar")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("LineGauge")
            .with_observed_attributes(&["ratio", "percent", "value", "max", "label", "style"])
            .with_aria_role("progressbar")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("ProgressBar")
            .with_observed_attributes(&["value", "ratio", "percent", "max", "indeterminate", "label", "style"])
            .with_aria_role("progressbar")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("ProgressView")
            .with_observed_attributes(&["value", "ratio", "percent", "max", "indeterminate", "label", "style"])
            .with_aria_role("progressbar")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("Sparkline")
            .with_observed_attributes(&["data", "max", "title", "style"])
            .with_aria_role("img")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("BarChart")
            .with_observed_attributes(&["data", "barWidth", "barGap", "title", "style"])
            .with_aria_role("img")
            .with_context_modifiers()
            .to_spec(),
        FyreElementDescriptor::new("Bar")
            .with_observed_attributes(&["label", "value", "color"])
            .with_aria_role("graphics-symbol")
            .to_spec(),
        FyreElementDescriptor::new("Canvas")
            .with_observed_attributes(&["xBounds", "yBounds", "marker", "title", "style"])
            .with_aria_role("img")
            .to_spec(),
        FyreElementDescriptor::new("CanvasLine")
            .with_observed_attributes(&["x1", "y1", "x2", "y2", "color"])
            .with_aria_role("graphics-symbol")
            .to_spec(),
        FyreElementDescriptor::new("CanvasRect")
            .with_observed_attributes(&["x", "y", "width", "height", "color"])
            .with_aria_role("graphics-symbol")
            .to_spec(),
        FyreElementDescriptor::new("CanvasCircle")
            .with_observed_attributes(&["x", "y", "radius", "color"])
            .with_aria_role("graphics-symbol")
            .to_spec(),
        FyreElementDescriptor::new("CanvasWave")
            .with_observed_attributes(&["amplitude", "frequency", "phase", "animate", "color"])
            .with_aria_role("graphics-symbol")
            .to_spec(),
        FyreElementDescriptor::new("CanvasOrbit")
            .with_observed_attributes(&["cx", "cy", "rx", "ry", "animate", "color"])
            .with_aria_role("graphics-symbol")
            .to_spec(),
        FyreElementDescriptor::new("Spinner")
            .with_observed_attributes(&["label", "style"])
            .with_aria_role("status")
            .to_spec(),
        FyreElementDescriptor::new("PhaseAnimator")
            .with_observed_attributes(&["phases", "speed", "label", "style"])
            .with_aria_role("status")
            .to_spec(),
        FyreElementDescriptor::new("AnimatedCounter")
            .with_observed_attributes(&["value", "rate", "prefix", "suffix", "style"])
            .with_aria_role("status")
            .to_spec(),
        // ---- Overlays & presentations (5) ----
        FyreElementDescriptor::new("Modal")
            .with_observed_attributes(&["open", "title", "gap", "style"])
            .with_aria_role("dialog")
            .with_events(&["dismiss"])
            .to_spec(),
        FyreElementDescriptor::new("Popup")
            .with_observed_attributes(&["open", "title", "gap", "style"])
            .with_aria_role("dialog")
            .with_events(&["dismiss"])
            .to_spec(),
        FyreElementDescriptor::new("Sheet")
            .with_observed_attributes(&["open", "title", "detent", "gap", "style"])
            .with_aria_role("dialog")
            .with_events(&["dismiss"])
            .to_spec(),
        FyreElementDescriptor::new("FullScreenCover")
            .with_observed_attributes(&["open", "title", "gap", "style"])
            .with_aria_role("dialog")
            .with_events(&["dismiss"])
            .to_spec(),
        FyreElementDescriptor::new("Clear")
            .with_observed_attributes(&["style"])
            .with_aria_role("presentation")
            .to_spec(),
    ]
}

// ============================================================================
// Centralized Attribute Sanitizer (`SafeAttributes` -> `FYRE-ATTR-001`)
// ============================================================================

/// Centralized VML attribute sanitizer guarding against NaN, Infinity, negative dimensions,
/// out-of-range numbers, and unsafe URL schemes via [`fyre_bridge::sanitize_url`], emitting
/// `FYRE-ATTR-001` diagnostics.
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

    /// Validates a URL attribute for an explicit [`UrlContext`] via [`fyre_bridge::sanitize_url`],
    /// emitting `FYRE-ATTR-001` on any rejected scheme, control char, CRLF, traversal, or userinfo.
    #[must_use]
    pub fn safe_url_for_context<'a>(
        node: &'a StoredNode,
        name: &str,
        context: UrlContext,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> Option<&'a str> {
        let raw = node.attr(name)?.trim();
        if raw.is_empty() {
            return None;
        }
        // Reject raw C0/DEL/C1 control characters unconditionally.
        if raw.chars().any(|c| {
            let cp = c as u32;
            cp < 0x20 || cp == 0x7F || (0x80..=0x9F).contains(&cp)
        }) {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!(
                        "Rejected URL attribute {name} containing control characters on <{}>.",
                        node.tag
                    ),
                )
                .with_node(node.id),
            );
            return None;
        }

        // Explicitly permit internal procedural sample images (`fyre://sample/<alnum>`) and
        // `data:image/fyre+rgba` in Image context without loosening general `sanitize_url`.
        if context == UrlContext::Image && is_allowed_internal_image_uri(raw) {
            return Some(raw);
        }

        match sanitize_url(raw, context) {
            Ok(_) => Some(raw),
            Err(err) => {
                diagnostics.push(err.to_diagnostic(raw).with_node(node.id));
                None
            }
        }
    }

    /// Sanitizes a URL attribute via [`fyre_bridge::sanitize_url`] (`UrlContext::Image` when
    /// `allow_data_scheme` is `true`, else `UrlContext::Link`), emitting `FYRE-ATTR-001` on rejection.
    #[must_use]
    pub fn safe_url<'a>(
        node: &'a StoredNode,
        name: &str,
        allow_data_scheme: bool,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> Option<&'a str> {
        let ctx = if allow_data_scheme {
            UrlContext::Image
        } else {
            UrlContext::Link
        };
        Self::safe_url_for_context(node, name, ctx, diagnostics)
    }
}

/// Returns `true` for safe internal procedural Ratatui image URIs (`fyre://sample/<name>` or
/// `data:image/fyre+rgba;base64,...`) with zero control characters or path traversal.
pub(crate) fn is_allowed_internal_image_uri(raw: &str) -> bool {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7F) || raw.contains('\\') {
        return false;
    }
    if let Some(sample) = raw.strip_prefix("fyre://sample/") {
        return !sample.is_empty()
            && sample
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    }
    if let Some(rest) = raw.strip_prefix("data:")
        && let Some((meta, _)) = rest.split_once(',')
    {
        let mime = meta.split(';').next().unwrap_or("").trim();
        return mime.eq_ignore_ascii_case("image/fyre+rgba");
    }
    false
}
