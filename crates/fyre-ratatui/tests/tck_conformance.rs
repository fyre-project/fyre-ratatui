//! Fyre Technology Compatibility Kit (`fyre-tck`) conformance test suite for `fyre-ratatui`.
//!
//! Dynamically loads and executes 100% of the golden fixtures from `${FYRE_TCK_DIR}/fixtures/`:
//! 1. `wire/*.bin` (all 7 valid + 8 invalid golden `FYRE_WIRE_V1` frames + 2,000-depth render),
//! 2. `store/sequence_and_atomicity.json` against `fyre_ratatui::FyreStore` + `FyreTextDraftState`,
//! 3. `security/url_and_injection.json` (all 26 URL vectors + 14 font extensions + `SafeAttributes`),
//! 4. `capabilities/schemas.json` (all 7 canonical `fyre.*` capabilities + forbidden aliases/methods).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fyre_bridge::{
    CommitOutcome, DraftReconcileAction, FyreClientProfile, FyreControlState, FyreCssEnv,
    FyreFontDisplay, FyreFontStyle, FyreHost, FyreImePhase, FyreNodeId, FyreNodeKind,
    FyreSubtreeNode, FyreTabId, FyreTextDraftState, JsonValue, LocalVmlMockHost, RenderCommit,
    RenderOp, UrlContext, WIRE_MAGIC, WireControlState, WireError, WireInputEvent, WireReader,
    WireWriter, decode_css_env, decode_dialect_manifest, decode_font_face, decode_input_event,
    decode_render_commit, decode_wire_input_event, decode_wire_render_commit, encode_css_env,
    encode_dialect_manifest, encode_font_face, encode_input_event, is_allowed_font_extension,
    sanitize_url, sha256_hex,
};
use fyre_ratatui::{
    FYRE_DIALECT, FyreEngine, FyreStore, FyreTabSession, SafeAttributes, StoredNode,
    TuiFilePickerCapability, render_to_buffer,
};

fn find_tck_fixtures_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("FYRE_TCK_DIR") {
        let p = PathBuf::from(&explicit).join("fixtures");
        if p.is_dir() {
            return p;
        }
        let direct = PathBuf::from(explicit);
        if direct.join("wire").is_dir() {
            return direct;
        }
    }
    if let Ok(explicit) = std::env::var("FYRE_TCK_FIXTURES_DIR") {
        let p = PathBuf::from(explicit);
        if p.is_dir() {
            return p;
        }
    }
    // From `crates/fyre-ratatui` -> `../../../fyre-tck/fixtures`
    let workspace_sibling = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fyre-tck/fixtures");
    if workspace_sibling.is_dir() {
        return workspace_sibling;
    }
    let cwd_sibling = Path::new("../fyre-tck/fixtures");
    if cwd_sibling.is_dir() {
        return cwd_sibling.to_path_buf();
    }
    panic!(
        "Could not locate fyre-tck fixtures directory (set FYRE_TCK_DIR to the fyre-tck repo root)"
    );
}

fn wire_error_name(err: &WireError) -> &'static str {
    match err {
        WireError::UnexpectedEof => "UnexpectedEof",
        WireError::InvalidMagic => "InvalidMagic",
        WireError::InvalidTag => "InvalidTag",
        WireError::InvalidUtf8 => "InvalidUtf8",
        WireError::TrailingBytes => "TrailingBytes",
        WireError::LimitExceeded => "LimitExceeded",
        WireError::DuplicateNodeId(_) => "DuplicateNodeId",
    }
}

fn parse_u64_field(obj: &JsonValue, num_key: &str, str_key: &str) -> u64 {
    if let Some(s) = obj.get(str_key).and_then(JsonValue::as_str) {
        return s
            .parse::<u64>()
            .unwrap_or_else(|e| panic!("invalid u64 string '{s}' for {str_key}: {e}"));
    }
    obj.get(num_key)
        .and_then(JsonValue::as_u64)
        .unwrap_or_else(|| panic!("missing u64 field {num_key}/{str_key}"))
}

fn json_to_subtree(v: &JsonValue) -> FyreSubtreeNode {
    let id = FyreNodeId(v.get("id").and_then(JsonValue::as_u64).expect("node.id"));
    let kind_raw = v.get("kind").and_then(JsonValue::as_u64).unwrap_or(1);
    let mut node = match kind_raw {
        2 => FyreSubtreeNode::text(
            id,
            v.get("text_value")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
        ),
        _ => {
            let tag = v
                .get("tag_name")
                .and_then(JsonValue::as_str)
                .unwrap_or("VStack");
            FyreSubtreeNode::element(id, tag)
        }
    };
    if let Some(attrs) = v.get("attributes").and_then(JsonValue::as_array) {
        for kv in attrs {
            if let (Some(k), Some(val)) = (
                kv.get("key").and_then(JsonValue::as_str),
                kv.get("value").and_then(JsonValue::as_str),
            ) {
                node = node.with_attr(k, val);
            }
        }
    }
    if let Some(children) = v.get("children").and_then(JsonValue::as_array) {
        node = node.with_children(children.iter().map(json_to_subtree).collect());
    }
    node
}

fn json_to_render_op(v: &JsonValue) -> RenderOp {
    let op_name = v.get("op").and_then(JsonValue::as_str).expect("op name");
    match op_name {
        "reset_document" => RenderOp::ReplaceRoot {
            root: json_to_subtree(v.get("root").expect("reset_document.root")),
        },
        "insert_subtree" => RenderOp::InsertSubtree {
            parent_id: FyreNodeId(
                v.get("parent_id")
                    .and_then(JsonValue::as_u64)
                    .expect("parent_id"),
            ),
            previous_sibling_id: v
                .get("previous_sibling_id")
                .and_then(JsonValue::as_u64)
                .map(FyreNodeId),
            node: json_to_subtree(v.get("node").expect("insert_subtree.node")),
        },
        "set_attribute" => RenderOp::SetAttribute {
            node_id: FyreNodeId(v.get("node_id").and_then(JsonValue::as_u64).expect("node_id")),
            name: v
                .get("name")
                .and_then(JsonValue::as_str)
                .expect("name")
                .to_owned(),
            value: v
                .get("value")
                .and_then(JsonValue::as_str)
                .expect("value")
                .to_owned(),
        },
        "set_control_state" => {
            let node_id = FyreNodeId(v.get("node_id").and_then(JsonValue::as_u64).expect("node_id"));
            let state_obj = v.get("state").expect("state");
            let kind = state_obj
                .get("kind")
                .and_then(JsonValue::as_str)
                .expect("state.kind");
            let state = match kind {
                "text" => FyreControlState::text_with_selection(
                    state_obj
                        .get("value")
                        .and_then(JsonValue::as_str)
                        .unwrap_or(""),
                    state_obj
                        .get("selection_start")
                        .and_then(JsonValue::as_i64)
                        .and_then(|n| i32::try_from(n).ok()),
                    state_obj
                        .get("selection_end")
                        .and_then(JsonValue::as_i64)
                        .and_then(|n| i32::try_from(n).ok()),
                ),
                "checked" => FyreControlState::Checked(
                    state_obj
                        .get("value")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                ),
                other => panic!("unsupported TCK control state kind: {other}"),
            };
            let ack = v
                .get("acknowledged_edit_revision")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            RenderOp::SetControlState {
                node_id,
                state,
                acknowledged_edit_revision: ack,
            }
        }
        other => panic!("unhandled TCK store op: {other}"),
    }
}

fn json_to_commit(v: &JsonValue) -> RenderCommit {
    let seq = parse_u64_field(v, "sequence", "sequence_str");
    let ops = v
        .get("ops")
        .and_then(JsonValue::as_array)
        .expect("commit.ops")
        .iter()
        .map(json_to_render_op)
        .collect();
    RenderCommit {
        tab_id: FyreTabId(1),
        sequence: seq,
        timestamp_ns: seq,
        style_table: Vec::new(),
        ops,
        diagnostics: Vec::new(),
    }
}

// ============================================================================
// 1. Wire Fixtures (All 15 Golden Binary Fixtures + 2,000-Depth Render Safety)
// ============================================================================

#[test]
fn tck_wire_all_15_golden_fixtures_and_deep_tree_2000_render() {
    let wire_dir = find_tck_fixtures_dir().join("wire");
    let manifest_raw = fs::read_to_string(wire_dir.join("manifest.json")).expect("read manifest.json");
    let manifest = JsonValue::parse(&manifest_raw).expect("parse manifest.json");

    assert_eq!(
        manifest.get("magic_u32").and_then(JsonValue::as_u64),
        Some(u64::from(WIRE_MAGIC))
    );

    let valid_entries = manifest
        .get("valid")
        .and_then(JsonValue::as_array)
        .expect("manifest.valid");
    let invalid_entries = manifest
        .get("invalid")
        .and_then(JsonValue::as_array)
        .expect("manifest.invalid");
    assert_eq!(valid_entries.len(), 7);
    assert_eq!(invalid_entries.len(), 8);

    for entry in valid_entries {
        let name = entry.get("name").and_then(JsonValue::as_str).expect("name");
        let bin_name = entry.get("bin").and_then(JsonValue::as_str).expect("bin");
        let kind = entry
            .get("record_kind")
            .and_then(JsonValue::as_str)
            .expect("record_kind");
        let expected_len = entry
            .get("byte_length")
            .and_then(JsonValue::as_u64)
            .expect("byte_length") as usize;
        let expected_sha = entry.get("sha256").and_then(JsonValue::as_str).expect("sha256");

        let bytes = fs::read(wire_dir.join(bin_name)).expect("read valid fixture");
        assert_eq!(bytes.len(), expected_len, "byte_length mismatch for {name}");
        assert_eq!(sha256_hex(&bytes), expected_sha, "sha256 mismatch for {name}");

        match kind {
            "RenderCommit" => {
                let wire_commit = decode_wire_render_commit(&bytes).expect("decode wire commit");
                let mut w = WireWriter::new();
                w.write_render_commit(&wire_commit);
                assert_eq!(w.into_bytes(), bytes, "re-encode mismatch for {name}");

                let commit = decode_render_commit(&bytes).expect("decode RenderCommit");
                if name == "deep_tree_2000" {
                    // Prove 2,000-depth tree loads into FyreStore AND renders safely on a small 512 KiB stack!
                    let handle = std::thread::Builder::new()
                        .name("tck-ratatui-deep-2000".to_owned())
                        .stack_size(512 * 1024)
                        .spawn(move || {
                            let mut session = FyreTabSession::new(
                                FyreTabId(1),
                                FyreClientProfile::terminal(FYRE_DIALECT, 80, 24),
                            );
                            assert!(matches!(
                                session.store.apply_commit(&commit),
                                CommitOutcome::Applied(_)
                            ));
                            assert_eq!(session.store.node_count(), 2001);
                            assert_eq!(
                                session.store.node(FyreNodeId(2001)).map(|n| n.text.as_str()),
                                Some("deep-leaf-2000")
                            );
                            let _ = render_to_buffer(&session, 80, 24);
                            let dom_json = session.store.to_dom_json();
                            assert!(dom_json.contains("VStack"));
                        })
                        .expect("spawn small-stack thread");
                    handle
                        .join()
                        .expect("2,000-depth store + render must not overflow stack");
                } else if name == "render_commit_u64_max" {
                    assert_eq!(commit.tab_id, FyreTabId(u64::MAX));
                    assert_eq!(commit.sequence, u64::MAX);
                    let mut store = FyreStore::new();
                    assert!(matches!(
                        store.apply_commit(&commit),
                        CommitOutcome::Applied(_)
                    ));
                    assert_eq!(store.revision(), u64::MAX);
                } else if name == "render_commit_basic" {
                    assert_eq!(commit.tab_id, FyreTabId(1));
                    assert_eq!(commit.sequence, 1);
                    let mut store = FyreStore::new();
                    assert!(matches!(
                        store.apply_commit(&commit),
                        CommitOutcome::Applied(_)
                    ));
                    assert_eq!(
                        store.node(FyreNodeId(4)).map(|n| n.acknowledged_edit_revision),
                        Some(42)
                    );
                }
            }
            "InputEventBundle" => {
                let mut r = WireReader::new(&bytes);
                let events = r.read_input_event_bundle().expect("decode input bundle");
                assert_eq!(events.len(), 7);
                assert_eq!(events[0], WireInputEvent::Activate(42));
                assert_eq!(
                    events[1],
                    WireInputEvent::EditControl {
                        node_id: 4,
                        state: WireControlState::Text {
                            value: "hello".to_owned(),
                            selection_start: Some(5),
                            selection_end: Some(5),
                        },
                        edit_revision: 7,
                    }
                );
                assert_eq!(
                    events[3],
                    WireInputEvent::Ime {
                        node_id: 4,
                        phase: FyreImePhase::Update,
                        text: "にほん".to_owned(),
                    }
                );

                let mut bw = WireWriter::new();
                bw.write_u32(events.len() as u32);
                for ev in &events {
                    let frame = encode_input_event(&ev.to_fyre());
                    bw.write_u32(frame.len() as u32);
                    for b in frame {
                        bw.write_u8(b);
                    }
                }
                assert_eq!(bw.into_bytes(), bytes);
            }
            "FontFacePayload" => {
                let ff = decode_font_face(&bytes).expect("decode font_face_binary");
                assert_eq!(ff.node_id, FyreNodeId(77));
                assert_eq!(ff.family, "FyreSans");
                assert_eq!(ff.weight, 600);
                assert_eq!(ff.style, FyreFontStyle::Normal);
                assert_eq!(ff.display, FyreFontDisplay::Swap);
                assert!(
                    std::str::from_utf8(ff.font_bytes.as_deref().unwrap()).is_err(),
                    "font_bytes must preserve raw non-UTF-8 binary payload"
                );
                assert_eq!(encode_font_face(&ff), bytes);
            }
            "CSSEnv" => {
                let env = decode_css_env(&bytes).expect("decode css_env_physical");
                assert_eq!(
                    env,
                    FyreCssEnv {
                        safe_area_top: 59.0,
                        safe_area_right: 0.0,
                        safe_area_bottom: 34.0,
                        safe_area_left: 12.5,
                        keyboard_height: 336.25,
                    }
                );
                assert_eq!(encode_css_env(&env), bytes);
            }
            "DialectManifest" => {
                let dm = decode_dialect_manifest(&bytes).expect("decode dialect_manifest_basic");
                assert_eq!(dm.dialect, "swiftui");
                assert_eq!(dm.elements.len(), 4);
                assert_eq!(encode_dialect_manifest(&dm), bytes);
            }
            other => panic!("unexpected record_kind: {other}"),
        }
    }

    for entry in invalid_entries {
        let name = entry.get("name").and_then(JsonValue::as_str).expect("name");
        let bin_name = entry.get("bin").and_then(JsonValue::as_str).expect("bin");
        let kind = entry
            .get("record_kind")
            .and_then(JsonValue::as_str)
            .expect("record_kind");
        let expected_sha = entry.get("sha256").and_then(JsonValue::as_str).expect("sha256");
        let expected_errors: Vec<&str> = entry
            .get("expected_errors")
            .and_then(JsonValue::as_array)
            .expect("expected_errors")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();

        let bytes = fs::read(wire_dir.join(bin_name)).expect("read invalid fixture");
        assert_eq!(sha256_hex(&bytes), expected_sha, "sha256 mismatch for {name}");

        let err = match kind {
            "RenderCommit" => decode_render_commit(&bytes).expect_err("must reject invalid commit"),
            "InputEvent" => decode_input_event(&bytes).expect_err("must reject invalid input event"),
            "DialectManifest" => {
                decode_dialect_manifest(&bytes).expect_err("must reject invalid manifest")
            }
            other => panic!("unexpected invalid record_kind: {other}"),
        };
        let actual = wire_error_name(&err);
        assert!(
            expected_errors.contains(&actual),
            "invalid fixture {name} returned {actual:?}, expected one of {expected_errors:?}"
        );
    }

    // All input tags >= 7 must be strictly rejected with InvalidTag
    for tag in 7u8..=255u8 {
        let frame = [tag, 1, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_wire_input_event(&frame), Err(WireError::InvalidTag));
    }
}

// ============================================================================
// 2. Store Sequencing, Wraparound, Atomic Rollback & Unidirectional Drafts
// ============================================================================

#[test]
fn tck_store_sequence_and_atomicity_all_cases() {
    let path = find_tck_fixtures_dir().join("store/sequence_and_atomicity.json");
    let raw = fs::read_to_string(&path).expect("read sequence_and_atomicity.json");
    let doc = JsonValue::parse(&raw).expect("parse sequence_and_atomicity.json");
    let cases = doc
        .get("cases")
        .and_then(JsonValue::as_array)
        .expect("cases array");
    assert_eq!(cases.len(), 7);

    for case in cases {
        let id = case.get("id").and_then(JsonValue::as_str).expect("case id");
        match id {
            "seq_zero_rejected" => {
                let mut store = FyreStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                let outcome = store.apply_commit(&json_to_commit(&commits[0]));
                assert!(!outcome.is_applied());
                assert!(store.needs_resync());
                assert_eq!(store.revision(), 0);
                assert_eq!(store.root_id(), None);
                assert_eq!(store.node_count(), 0);
                assert!(
                    store
                        .diagnostics()
                        .iter()
                        .any(|d| d.code == "FYRE-BRIDGE-001")
                );
            }
            "seq_duplicate_ignored" => {
                let mut store = FyreStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                assert!(store.apply_commit(&json_to_commit(&commits[0])).is_applied());
                assert_eq!(
                    store.apply_commit(&json_to_commit(&commits[1])),
                    CommitOutcome::IgnoredDuplicate { sequence: 1 }
                );
                assert_eq!(store.revision(), 1);
                assert_eq!(
                    store.node(FyreNodeId(1)).and_then(|n| n.attr("title")),
                    Some("first")
                );
            }
            "seq_gap_rejected_no_mutation" => {
                let mut store = FyreStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                assert!(store.apply_commit(&json_to_commit(&commits[0])).is_applied());
                let gap = store.apply_commit(&json_to_commit(&commits[1]));
                assert!(!gap.is_applied());
                assert!(store.needs_resync());
                assert_eq!(store.revision(), 1);
                assert_eq!(
                    store.node(FyreNodeId(1)).and_then(|n| n.attr("state")),
                    Some("clean")
                );
                assert!(
                    store
                        .diagnostics()
                        .iter()
                        .any(|d| d.code == "FYRE-BRIDGE-001")
                );
            }
            "seq_u64_max_wraps_to_1" => {
                let mut store = FyreStore::new();
                let init_seq =
                    parse_u64_field(case, "initial_last_sequence", "initial_last_sequence_str");
                let init_tree = json_to_subtree(case.get("initial_tree").unwrap());
                assert!(
                    store
                        .apply_commit(&RenderCommit {
                            tab_id: FyreTabId(1),
                            sequence: init_seq,
                            timestamp_ns: 0,
                            style_table: Vec::new(),
                            ops: vec![RenderOp::ReplaceRoot { root: init_tree }],
                            diagnostics: Vec::new(),
                        })
                        .is_applied()
                );
                let steps = case.get("steps").and_then(JsonValue::as_array).unwrap();
                for step in steps {
                    let expected_accepted = step
                        .get("expected_accepted")
                        .and_then(JsonValue::as_bool)
                        .unwrap();
                    let expected_seq = parse_u64_field(
                        step,
                        "expected_last_sequence",
                        "expected_last_sequence_str",
                    );
                    let expected_step_attr =
                        step.get("expected_attr_step").and_then(JsonValue::as_str).unwrap();
                    let commit = json_to_commit(step.get("commit").unwrap());
                    let outcome = store.apply_commit(&commit);
                    assert_eq!(outcome.is_applied(), expected_accepted);
                    assert_eq!(store.revision(), expected_seq);
                    assert_eq!(
                        store.node(FyreNodeId(1)).and_then(|n| n.attr("step")),
                        Some(expected_step_attr)
                    );
                }
            }
            "atomic_batch_rollback_duplicate_id" => {
                let mut store = FyreStore::new();
                assert!(
                    store
                        .apply_commit(&json_to_commit(case.get("setup_commit").unwrap()))
                        .is_applied()
                );
                let fail = store.apply_commit(&json_to_commit(case.get("failing_commit").unwrap()));
                assert!(!fail.is_applied());
                assert!(store.needs_resync());
                assert_eq!(store.revision(), 1);
                assert_eq!(store.node(FyreNodeId(1)).and_then(|n| n.attr("k")), None);
                assert_eq!(
                    store.node(FyreNodeId(1)).map(|n| n.children.len()),
                    Some(0)
                );
            }
            "atomic_batch_rollback_cycle" => {
                let setup = json_to_commit(case.get("setup_commit").unwrap());
                let subcases = case.get("subcases").and_then(JsonValue::as_array).unwrap();
                for sub in subcases {
                    let mut store = FyreStore::new();
                    assert!(store.apply_commit(&setup).is_applied());
                    let fail =
                        store.apply_commit(&json_to_commit(sub.get("failing_commit").unwrap()));
                    assert!(!fail.is_applied());
                    assert_eq!(store.revision(), 1);
                    assert_eq!(
                        store.node(FyreNodeId(2)).and_then(|n| n.attr("mutated")),
                        None
                    );
                    assert!(store.node(FyreNodeId(3)).is_none());
                    assert!(store.node(FyreNodeId(10)).is_none());
                }
            }
            "unidirectional_no_local_attr_mutation" => {
                let mut store = FyreStore::new();
                let node_id = FyreNodeId(case.get("node_id").and_then(JsonValue::as_u64).unwrap());
                let root = FyreSubtreeNode::element(node_id, "TextInput")
                    .with_attr("value", "initial")
                    .with_attr("data-open", "false");
                assert!(
                    store
                        .apply_commit(&RenderCommit {
                            tab_id: FyreTabId(1),
                            sequence: 1,
                            timestamp_ns: 1,
                            style_table: Vec::new(),
                            ops: vec![RenderOp::ReplaceRoot { root }],
                            diagnostics: Vec::new(),
                        })
                        .is_applied()
                );

                let mut draft = FyreTextDraftState::new("initial");
                let local_edits = case.get("local_edits").and_then(JsonValue::as_array).unwrap();
                for edit in local_edits {
                    let exp_rev = edit.get("edit_revision").and_then(JsonValue::as_u64).unwrap();
                    let text = edit.get("text").and_then(JsonValue::as_str).unwrap();
                    let sel = edit
                        .get("selection_utf16")
                        .and_then(JsonValue::as_array)
                        .unwrap();
                    let s0 = i32::try_from(sel[0].as_i64().unwrap()).ok();
                    let s1 = i32::try_from(sel[1].as_i64().unwrap()).ok();
                    let rev = draft.record_local_edit(text, s0, s1);
                    assert_eq!(rev, exp_rev);
                    // DOM attributes MUST remain untouched locally
                    assert_eq!(store.node(node_id).unwrap().attr("value"), Some("initial"));
                    assert_eq!(store.node(node_id).unwrap().attr("data-open"), Some("false"));
                }

                let steps = case
                    .get("reconciliation_steps")
                    .and_then(JsonValue::as_array)
                    .unwrap();
                for (idx, step) in steps.iter().enumerate() {
                    let op = json_to_render_op(step.get("incoming_op").unwrap());
                    let expected_text = step
                        .get("expected_displayed_text")
                        .and_then(JsonValue::as_str)
                        .unwrap();
                    let RenderOp::SetControlState {
                        state,
                        acknowledged_edit_revision,
                        ..
                    } = &op
                    else {
                        panic!("expected SetControlState");
                    };
                    let action = draft.reconcile_server_state(state, *acknowledged_edit_revision);
                    match idx {
                        0 => assert_eq!(action, DraftReconcileAction::IgnoreStaleEcho),
                        1 => assert_eq!(action, DraftReconcileAction::PreserveCursorAndIme),
                        2 => assert_eq!(action, DraftReconcileAction::ApplyAuthoritative),
                        _ => {}
                    }
                    assert_eq!(draft.draft_text, expected_text);
                    assert!(
                        store
                            .apply_commit(&RenderCommit {
                                tab_id: FyreTabId(1),
                                sequence: (idx as u64) + 2,
                                timestamp_ns: 0,
                                style_table: Vec::new(),
                                ops: vec![op],
                                diagnostics: Vec::new(),
                            })
                            .is_applied()
                    );
                    // SetControlState MUST NOT mutate DOM attributes either!
                    assert_eq!(store.node(node_id).unwrap().attr("value"), Some("initial"));
                }
            }
            other => panic!("unhandled TCK store case: {other}"),
        }
    }
}

// ============================================================================
// 3. Security: All 26 URL Vectors + 14 Font Extensions + SafeAttributes
// ============================================================================

#[test]
fn tck_security_all_26_url_vectors_and_14_font_extensions() {
    let path = find_tck_fixtures_dir().join("security/url_and_injection.json");
    let raw = fs::read_to_string(&path).expect("read url_and_injection.json");
    let json = JsonValue::parse(&raw).expect("parse url_and_injection.json");

    let vectors = json
        .get("url_vectors")
        .and_then(JsonValue::as_array)
        .expect("url_vectors");
    assert_eq!(vectors.len(), 26);

    let mut checked = 0usize;
    for vector in vectors {
        let url = vector.get("url").and_then(JsonValue::as_str).expect("url");
        let category = vector
            .get("category")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        let allowed = vector
            .get("allowed_contexts")
            .and_then(JsonValue::as_array)
            .expect("allowed_contexts");
        let denied = vector
            .get("denied_contexts")
            .and_then(JsonValue::as_array)
            .expect("denied_contexts");

        let mut node = StoredNode {
            id: FyreNodeId(1),
            kind: FyreNodeKind::Element,
            tag: "Link".to_owned(),
            text: String::new(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
            parent: None,
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            acknowledged_edit_revision: 0,
            interaction_states: fyre_bridge::FyreInteractionStates::NONE,
        };
        node.attributes.insert("href".to_owned(), url.to_owned());

        for ctx_v in allowed {
            let ctx_name = ctx_v.as_str().expect("ctx");
            let ctx = UrlContext::from_name(ctx_name).expect("valid UrlContext");
            assert!(
                sanitize_url(url, ctx).is_ok(),
                "vector '{category}' ({ctx_name}, {url:?}) MUST be allowed"
            );
            let mut diags = Vec::new();
            assert!(
                SafeAttributes::safe_url_for_context(&node, "href", ctx, &mut diags).is_some(),
                "SafeAttributes must allow '{category}' in {ctx_name}"
            );
            checked += 1;
        }
        for ctx_v in denied {
            let ctx_name = ctx_v.as_str().expect("ctx");
            let ctx = UrlContext::from_name(ctx_name).expect("valid UrlContext");
            assert!(
                sanitize_url(url, ctx).is_err(),
                "vector '{category}' ({ctx_name}, {url:?}) MUST be denied"
            );
            let mut diags = Vec::new();
            assert!(
                SafeAttributes::safe_url_for_context(&node, "href", ctx, &mut diags).is_none(),
                "SafeAttributes must reject '{category}' in {ctx_name}"
            );
            checked += 1;
        }
    }
    assert!(checked >= 100);

    let font_obj = json
        .get("font_extension_allowlist")
        .and_then(JsonValue::as_object)
        .expect("font_extension_allowlist");
    let allowed_exts = font_obj
        .get("allowed")
        .and_then(JsonValue::as_array)
        .expect("allowed");
    let denied_exts = font_obj
        .get("denied")
        .and_then(JsonValue::as_array)
        .expect("denied");
    assert_eq!(allowed_exts.len() + denied_exts.len(), 14);
    for ext in allowed_exts {
        assert!(is_allowed_font_extension(ext.as_str().unwrap()));
    }
    for ext in denied_exts {
        assert!(!is_allowed_font_extension(ext.as_str().unwrap()));
    }
}

// ============================================================================
// 4. Capabilities: All 7 Canonical `fyre.*` Schemas & Forbidden Aliases/Methods
// ============================================================================

#[test]
fn tck_capabilities_all_7_canonical_schemas_and_forbidden_aliases() {
    let path = find_tck_fixtures_dir().join("capabilities/schemas.json");
    let raw = fs::read_to_string(&path).expect("read schemas.json");
    let schema = JsonValue::parse(&raw).expect("parse schemas.json");

    let canonical_ids: Vec<&str> = schema
        .get("canonical_ids")
        .and_then(JsonValue::as_array)
        .expect("canonical_ids")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    let forbidden_aliases: Vec<&str> = schema
        .get("forbidden_alias_ids")
        .and_then(JsonValue::as_array)
        .expect("forbidden_alias_ids")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(canonical_ids.len(), 7);

    let mut engine = FyreEngine::with_local_host(LocalVmlMockHost::default());
    // Install deterministic mock file picker so `fyre.filePicker.pick` returns a file without blocking.
    engine.register_capability(Arc::new(TuiFilePickerCapability::with_mock_picker(
        |_dir, _ext| Some(PathBuf::from("/tmp/tck-picked.vml")),
    )));

    let manifest = engine
        .host()
        .query_dialect_manifest()
        .expect("DialectManifest registered");
    for cid in &canonical_ids {
        assert!(
            manifest.capability_ids.contains(&(*cid).to_owned()),
            "missing canonical capability {cid} in DialectManifest"
        );
    }
    for alias in &forbidden_aliases {
        assert!(
            !manifest.capability_ids.contains(&(*alias).to_owned()),
            "forbidden alias {alias} present in DialectManifest"
        );
        assert!(
            engine.invoke_capability(alias, "read", "{}").is_err(),
            "forbidden alias {alias} must be rejected"
        );
    }

    let caps_obj = schema
        .get("capabilities")
        .and_then(JsonValue::as_object)
        .expect("capabilities object");

    // 1. fyre.clipboard
    let w_res = engine
        .invoke_capability("fyre.clipboard", "write", r#"{"text":"fyre-tck-clip"}"#)
        .expect("clipboard write");
    let w_json = JsonValue::parse(&w_res).expect("clipboard write json");
    assert_eq!(w_json.get("ok").and_then(JsonValue::as_bool), Some(true));
    let r_res = engine
        .invoke_capability("fyre.clipboard", "read", "{}")
        .expect("clipboard read");
    let r_json = JsonValue::parse(&r_res).expect("clipboard read json");
    assert_eq!(
        r_json.get("text").and_then(JsonValue::as_str),
        Some("fyre-tck-clip")
    );

    // 2. fyre.filePicker (pick returns files+cancelled; forbidden methods rejected)
    let pick_res = engine
        .invoke_capability("fyre.filePicker", "pick", "{}")
        .expect("filePicker pick");
    let pick_json = JsonValue::parse(&pick_res).expect("filePicker json");
    assert!(pick_json.get("files").and_then(JsonValue::as_array).is_some());
    assert_eq!(
        pick_json.get("cancelled").and_then(JsonValue::as_bool),
        Some(false)
    );
    let fp_forbidden = caps_obj
        .get("fyre.filePicker")
        .and_then(|c| c.get("forbidden_methods"))
        .and_then(JsonValue::as_array)
        .expect("filePicker forbidden_methods");
    for m in fp_forbidden {
        let method = m.as_str().unwrap();
        assert!(
            engine
                .invoke_capability("fyre.filePicker", method, r#"{"dir":"/etc"}"#)
                .is_err(),
            "fyre.filePicker.{method} MUST be rejected"
        );
    }

    // 3. fyre.share (allows http/https, rejects all url_forbidden_schemes)
    let share_res = engine
        .invoke_capability(
            "fyre.share",
            "share",
            r#"{"title":"TCK","url":"https://fyre.dev/tck"}"#,
        )
        .expect("fyre.share https");
    let share_json = JsonValue::parse(&share_res).expect("share json");
    assert_eq!(
        share_json.get("shared").and_then(JsonValue::as_bool),
        Some(true)
    );
    let forbidden_schemes = caps_obj
        .get("fyre.share")
        .and_then(|c| c.get("url_forbidden_schemes"))
        .and_then(JsonValue::as_array)
        .expect("share forbidden schemes");
    for sch in forbidden_schemes {
        let scheme = sch.as_str().unwrap();
        let payload = format!(r#"{{"url":"{scheme}://evil/path"}}"#);
        assert!(
            engine
                .invoke_capability("fyre.share", "share", &payload)
                .is_err(),
            "fyre.share must reject {scheme}://"
        );
    }

    // 4. fyre.haptics (all allowed_styles pass; invalid style rejected)
    let allowed_styles = caps_obj
        .get("fyre.haptics")
        .and_then(|c| c.get("methods"))
        .and_then(|m| m.get("trigger"))
        .and_then(|t| t.get("allowed_styles"))
        .and_then(JsonValue::as_array)
        .expect("haptics allowed_styles");
    for st in allowed_styles {
        let style = st.as_str().unwrap();
        let payload = format!(r#"{{"style":"{style}"}}"#);
        let h_res = engine
            .invoke_capability("fyre.haptics", "trigger", &payload)
            .unwrap_or_else(|e| panic!("haptics style '{style}' failed: {e}"));
        let h_json = JsonValue::parse(&h_res).expect("haptics json");
        assert_eq!(h_json.get("ok").and_then(JsonValue::as_bool), Some(true));
    }
    assert!(
        engine
            .invoke_capability("fyre.haptics", "trigger", r#"{"style":"invalid_style"}"#)
            .is_err()
    );

    // 5 & 6. fyre.geolocation and fyre.motion report honest `unavailable` (zero stub coords)
    let geo_err = engine
        .invoke_capability("fyre.geolocation", "getCurrentPosition", "{}")
        .unwrap_err();
    assert!(geo_err.contains("unavailable"), "got {geo_err}");
    let motion_err = engine
        .invoke_capability("fyre.motion", "requestCurrentMotion", "{}")
        .unwrap_err();
    assert!(motion_err.contains("unavailable"), "got {motion_err}");

    // 7. fyre.notifications (requestPermission + post)
    let perm_res = engine
        .invoke_capability("fyre.notifications", "requestPermission", "{}")
        .expect("notifications requestPermission");
    let perm_json = JsonValue::parse(&perm_res).expect("perm json");
    let status = perm_json
        .get("status")
        .and_then(JsonValue::as_str)
        .expect("status");
    assert!(matches!(status, "granted" | "denied" | "undetermined"));

    let post_res = engine
        .invoke_capability(
            "fyre.notifications",
            "post",
            r#"{"title":"TCK Notice","body":"All green"}"#,
        )
        .expect("notifications post");
    let post_json = JsonValue::parse(&post_res).expect("post json");
    assert_eq!(
        post_json.get("delivered").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        engine
            .invoke_capability("fyre.notifications", "post", r#"{"body":"No title"}"#)
            .is_err()
    );
}
