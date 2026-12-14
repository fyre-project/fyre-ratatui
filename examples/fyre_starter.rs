//! Minimal Fyre Ratatui starter demonstrating:
//! 1. RFC 9110 `Accept` content negotiation (`text/ratatui+vml`),
//! 2. 4-tier VML §5 lifecycle template cascade (including Tier 2 per-origin on-disk JSON cache),
//! 3. Offline PWA cache hit vs. miss fallback to disconnected lifecycle template, and
//! 4. Boot-time `DialectManifest` emission + deterministic Ratatui rendering.
//!
//! Run with: `cargo run --example fyre_starter`

use std::sync::Arc;

use fyre_ratatui::fyre_bridge::{
    FyreClientProfile, FyreHost, FyreLifecycleTemplateKind, FyreLifecycleTemplateStore,
    LocalVmlMockHost, parse_accept_header,
};
use fyre_ratatui::{
    FYRE_DIALECT, FyreEngine, Osc52ClipboardCapability, VML_MEDIA_TYPE, VSS_MEDIA_TYPE,
    render_to_string,
};

const HOME_VML: &str = r#"<!doctype ratatui+vml>
<vml>
  <head>
    <title>Fyre Ratatui Starter</title>
    <template name="disconnected" presentation="overlay">
      <Block title="Offline Mode (Tier 1 Live Head)" border="rounded" border_fg="yellow">
        <Text>You are currently offline. Cached routes remain readable.</Text>
        <Button action="retry" label="Retry Connection" variant="primary" />
      </Block>
    </template>
  </head>
  <body>
    <VStack gap="1">
      <Block title="Fyre Ratatui Starter" border="rounded" border_fg="cyan">
        <Heading>Welcome to Fyre VML 2.0 + VSS 1.0</Heading>
        <Text>Dialect: text/ratatui+vml · Stylesheet: text/ratatui+vss</Text>
        <HStack gap="2">
          <StatusBadge status="online" label="Connected" />
          <Image systemName="sparkles" label="Zero-dep Bridge" />
        </HStack>
        <ProgressBar label="Boot Health" value="100" />
      </Block>
    </VStack>
  </body>
</vml>"#;

const UNCAUGHT_ROUTE_VML: &str = r#"<!doctype ratatui+vml>
<vml>
  <head><title>Live Only Route</title></head>
  <body>
    <Block title="Live Only" border="rounded">
      <Text>This route is only reachable while online.</Text>
    </Block>
  </body>
</vml>"#;

fn main() {
    // 1. RFC 9110 Accept content negotiation
    let profile = FyreClientProfile::terminal(FYRE_DIALECT, 80, 24);
    let header = profile.accept_header();
    let negotiated =
        parse_accept_header(&header, FYRE_DIALECT).expect("parses text/ratatui+vml Accept header");
    println!("Accept header: {header}");
    println!(
        "Negotiated dialect: {} ({VML_MEDIA_TYPE} / {VSS_MEDIA_TYPE}, target={:?})",
        negotiated.dialect, negotiated.target
    );
    assert_eq!(negotiated.dialect, FYRE_DIALECT);

    // 2. Configure LocalVmlMockHost with Tier 2 per-origin on-disk lifecycle cache + offline route
    let cache_dir = std::env::temp_dir().join("fyre-ratatui-starter-lifecycle-cache");
    let _ = std::fs::remove_dir_all(&cache_dir);

    let mut host = LocalVmlMockHost::new(profile);
    host.lifecycle_templates_mut()
        .set_cache_dir(Some(cache_dir.clone()));
    host.register_static_route("https://starter.fyre.dev/", HOME_VML);
    host.mark_cached_route("https://starter.fyre.dev/", HOME_VML);
    host.register_static_route("https://starter.fyre.dev/live-only", UNCAUGHT_ROUTE_VML);

    // 3. Boot FyreEngine (automatically emits DialectManifest + binds capability hooks)
    let mut engine = FyreEngine::with_local_host(host);
    engine.register_capability(Arc::new(Osc52ClipboardCapability::new()));
    let tab = engine.create_tab(Some("https://starter.fyre.dev/"));

    if let Some(session) = engine.session(tab) {
        let rendered = render_to_string(session, 72, 11);
        println!("\n--- Rendered Starter Screen (72x11) ---\n{rendered}");
    }

    // 4. Verify Tier 2 per-origin disk cache reload into a fresh store instance
    let mut reloaded_store = FyreLifecycleTemplateStore::with_cache_dir(&cache_dir);
    reloaded_store.set_origin_from_url("https://starter.fyre.dev/");
    if let Some((disk_tpl, disk_tier)) =
        reloaded_store.resolve(FyreLifecycleTemplateKind::Disconnected)
    {
        println!(
            "Reloaded Tier 2 disk lifecycle template: tier={disk_tier:?}, presentation={:?}",
            disk_tpl.presentation
        );
    }

    // 5. Simulate Offline PWA mode: cached route succeeds; uncached route falls through to disconnected lifecycle
    engine.host_mut().set_simulated_offline(true);
    engine.navigate(tab, "https://starter.fyre.dev/");
    println!(
        "Offline cached route '/': connection_state={:?}",
        engine.session(tab).map(|s| &s.connection_state)
    );

    engine.navigate(tab, "https://starter.fyre.dev/live-only");
    if let Some(session) = engine.session(tab) {
        println!(
            "Offline uncached route '/live-only': connection_state={:?}, active_lifecycle={:?}",
            session.connection_state,
            session.active_lifecycle.as_ref().map(|(_, tier)| tier)
        );
        let offline_view = render_to_string(session, 72, 11);
        println!("\n--- Offline Fallback Screen (72x11) ---\n{offline_view}");
    }

    let _ = std::fs::remove_dir_all(&cache_dir);
}
